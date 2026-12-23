//! alacritty_terminal 0.25, as the terminal screen the integrated terminal draws, in the shape the port used from
//! libghostty-vt (lines relative to the active area's top, negative into the scrollback).
//!
//! The Catalina port swapped libghostty-vt (its screen forces macOS 13) for alacritty_terminal 0.25. The public surface
//! is the one libghostty-vt served. Two sequences alacritty_terminal ignores are implemented here on the same byte
//! stream: XTVERSION (`CSI > q`, the reply xterm.js gives) and DEC 2026 synchronized output (holding the painted
//! frame, cursor, cursor style and color overrides between `?2026h` and `?2026l`), so the VS Code-terminal answers
//! and render holds stay the same. The scrollback is exact lines, so the page pruning the old facade's `hidden_rows`
//! hid is gone.

#![forbid(unsafe_code)]

mod selection;

use std::borrow::Cow;
use std::ops::{Add, AddAssign, Index, Sub, SubAssign};
use std::sync::{Arc, Mutex, MutexGuard};

use alacritty_terminal::event::{Event, EventListener, WindowSize};
use alacritty_terminal::grid::{Dimensions, Scroll as GridScroll};
use alacritty_terminal::index::{Column as GridColumn, Line as GridLine};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags as GridFlags};
use alacritty_terminal::term::color::Colors as GridColors;
use alacritty_terminal::term::{Config as GridConfig, Osc52, Term as GridTerm, TermMode as GridTermMode};
use alacritty_terminal::vte::ansi::{Color as GridColor, CursorShape as GridCursorShape, CursorStyle as GridCursorStyle, NamedColor, Processor, Rgb as GridRgb, Timeout};

pub use selection::{SelectionRange, SelectionType};

/// A true color, as SGR 38/48 and OSC 4, 10, 11 and 12 carry it.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl From<GridRgb> for Rgb {
    fn from(color: GridRgb) -> Rgb {
        Rgb { r: color.r, g: color.g, b: color.b }
    }
}

impl From<Rgb> for GridRgb {
    fn from(color: Rgb) -> GridRgb {
        GridRgb { r: color.r, g: color.g, b: color.b }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Line(pub i32);

#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Column(pub usize);

/// A cell: `line` 0 is the active area's first line, negative lines are in the scrollback.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Point {
    pub line: Line,
    pub column: Column,
}

impl Point {
    pub fn new(line: Line, column: Column) -> Point {
        Point { line, column }
    }
}

impl Add<i32> for Line {
    type Output = Line;
    fn add(self, rhs: i32) -> Line {
        Line(self.0 + rhs)
    }
}

impl Sub<i32> for Line {
    type Output = Line;
    fn sub(self, rhs: i32) -> Line {
        Line(self.0 - rhs)
    }
}

impl AddAssign<i32> for Line {
    fn add_assign(&mut self, rhs: i32) {
        self.0 += rhs;
    }
}

impl SubAssign<i32> for Line {
    fn sub_assign(&mut self, rhs: i32) {
        self.0 -= rhs;
    }
}

impl Add<usize> for Column {
    type Output = Column;
    fn add(self, rhs: usize) -> Column {
        Column(self.0 + rhs)
    }
}

impl Sub<usize> for Column {
    type Output = Column;
    fn sub(self, rhs: usize) -> Column {
        Column(self.0 - rhs)
    }
}

impl AddAssign<usize> for Column {
    fn add_assign(&mut self, rhs: usize) {
        self.0 += rhs;
    }
}

impl SubAssign<usize> for Column {
    fn sub_assign(&mut self, rhs: usize) {
        self.0 -= rhs;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Left,
    Right,
}

/// A cell's color as SGR set it: the default foreground or background, a palette index or a true color.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Color {
    Foreground,
    Background,
    Indexed(u8),
    Spec(Rgb),
}

/// A cell's attributes and its place in a wide character or a wrapped line.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct Flags(u16);

impl Flags {
    pub const BOLD: Flags = Flags(1);
    pub const ITALIC: Flags = Flags(1 << 1);
    pub const DIM: Flags = Flags(1 << 2);
    pub const INVERSE: Flags = Flags(1 << 3);
    pub const HIDDEN: Flags = Flags(1 << 4);
    pub const STRIKEOUT: Flags = Flags(1 << 5);
    pub const UNDERLINE: Flags = Flags(1 << 6);
    pub const DOUBLE_UNDERLINE: Flags = Flags(1 << 7);
    pub const UNDERCURL: Flags = Flags(1 << 8);
    pub const DOTTED_UNDERLINE: Flags = Flags(1 << 9);
    pub const DASHED_UNDERLINE: Flags = Flags(1 << 10);
    pub const ALL_UNDERLINES: Flags = Flags(Self::UNDERLINE.0 | Self::DOUBLE_UNDERLINE.0 | Self::UNDERCURL.0 | Self::DOTTED_UNDERLINE.0 | Self::DASHED_UNDERLINE.0);
    /// The first cell of a double width character.
    pub const WIDE_CHAR: Flags = Flags(1 << 11);
    /// The second cell of a double width character.
    pub const WIDE_CHAR_SPACER: Flags = Flags(1 << 12);
    /// The last cell of a line whose double width character went to the next line.
    pub const LEADING_WIDE_CHAR_SPACER: Flags = Flags(1 << 13);
    /// The last cell of a line that continues on the next (a soft wrap).
    pub const WRAPLINE: Flags = Flags(1 << 14);

    pub fn empty() -> Flags {
        Flags(0)
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, other: Flags) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn intersects(self, other: Flags) -> bool {
        self.0 & other.0 != 0
    }

    pub fn insert(&mut self, other: Flags) {
        self.0 |= other.0;
    }
}

impl std::ops::BitOr for Flags {
    type Output = Flags;
    fn bitor(self, rhs: Flags) -> Flags {
        Flags(self.0 | rhs.0)
    }
}

impl std::ops::BitAnd for Flags {
    type Output = Flags;
    fn bitand(self, rhs: Flags) -> Flags {
        Flags(self.0 & rhs.0)
    }
}

impl std::ops::BitXor for Flags {
    type Output = Flags;
    fn bitxor(self, rhs: Flags) -> Flags {
        Flags(self.0 ^ rhs.0)
    }
}

impl std::ops::Not for Flags {
    type Output = Flags;
    fn not(self) -> Flags {
        Flags(!self.0)
    }
}

/// One cell's content and style. An empty cell reads as a space.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Cell {
    pub c: char,
    /// The combining characters after `c`.
    pub zerowidth: Vec<char>,
    pub fg: Color,
    pub bg: Color,
    pub underline_color: Option<Color>,
    pub flags: Flags,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell { c: ' ', zerowidth: Vec::new(), fg: Color::Foreground, bg: Color::Background, underline_color: None, flags: Flags::empty() }
    }
}

impl Cell {
    pub fn zerowidth(&self) -> Option<&[char]> {
        (!self.zerowidth.is_empty()).then_some(self.zerowidth.as_slice())
    }

    pub fn underline_color(&self) -> Option<Color> {
        self.underline_color
    }
}

/// A line's cells, read from the terminal at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Row(Vec<Cell>);

impl Row {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, Cell> {
        self.0.iter()
    }

    /// The columns up to the last one with text; the whole row when it wraps.
    pub fn line_length(&self) -> Column {
        if self.0.last().is_some_and(|cell| cell.flags.contains(Flags::WRAPLINE)) {
            return Column(self.0.len());
        }
        Column(self.0.iter().rposition(|cell| cell.c != ' ' || !cell.zerowidth.is_empty()).map_or(0, |index| index + 1))
    }
}

impl Index<Column> for Row {
    type Output = Cell;
    fn index(&self, column: Column) -> &Cell {
        &self.0[column.0]
    }
}

/// The terminal modes the port reads, as xterm.js names them in `modes` and `buffer.active.type`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TermMode(u16);

impl TermMode {
    /// DECCKM (`?1`): cursor keys send application sequences.
    pub const APP_CURSOR: TermMode = TermMode(1);
    pub const BRACKETED_PASTE: TermMode = TermMode(1 << 1);
    /// The alternate screen is active.
    pub const ALT_SCREEN: TermMode = TermMode(1 << 2);
    /// `?1007`: the wheel sends arrow keys on the alternate screen.
    pub const ALTERNATE_SCROLL: TermMode = TermMode(1 << 3);
    /// `?1000`
    pub const MOUSE_REPORT_CLICK: TermMode = TermMode(1 << 4);
    /// `?1002`
    pub const MOUSE_DRAG: TermMode = TermMode(1 << 5);
    /// `?1003`
    pub const MOUSE_MOTION: TermMode = TermMode(1 << 6);
    pub const MOUSE_MODE: TermMode = TermMode(Self::MOUSE_REPORT_CLICK.0 | Self::MOUSE_DRAG.0 | Self::MOUSE_MOTION.0);
    /// `?1006`
    pub const SGR_MOUSE: TermMode = TermMode(1 << 7);
    /// `?1005`
    pub const UTF8_MOUSE: TermMode = TermMode(1 << 8);
    /// `?1004`
    pub const FOCUS_IN_OUT: TermMode = TermMode(1 << 9);
    /// DECTCEM (`?25`)
    pub const SHOW_CURSOR: TermMode = TermMode(1 << 10);
    /// Synchronized output (`?2026`): set while the terminal holds the painted frame between `?2026h` and `?2026l`.
    pub const SYNCHRONIZED_OUTPUT: TermMode = TermMode(1 << 11);

    pub fn contains(self, other: TermMode) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn intersects(self, other: TermMode) -> bool {
        self.0 & other.0 != 0
    }
}

impl std::ops::BitOr for TermMode {
    type Output = TermMode;
    fn bitor(self, rhs: TermMode) -> TermMode {
        TermMode(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CursorShape {
    #[default]
    Block,
    Underline,
    Beam,
    HollowBlock,
    Hidden,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CursorStyle {
    pub shape: CursorShape,
    pub blinking: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Cursor {
    pub point: Point,
    /// The cursor sits past the last column, so the next character wraps first.
    pub input_needs_wrap: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scroll {
    /// Lines up into the scrollback (positive) or down (negative).
    Delta(i32),
    PageUp,
    PageDown,
    Top,
    Bottom,
}

/// What xterm.js reads from its options: `scrollback`, `wordSeparators`, `cursorStyle` and `cursorBlink`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Config {
    pub scrolling_history: usize,
    pub semantic_escape_chars: String,
    pub default_cursor_style: CursorStyle,
}

impl Default for Config {
    fn default() -> Config {
        Config { scrolling_history: 10_000, semantic_escape_chars: ",│`|:\"' ()[]{}<>\t".into(), default_cursor_style: CursorStyle::default() }
    }
}

/// The colors a program set with OSC 4, 10, 11 and 12 over the defaults the terminal was given; index 256 is the
/// foreground, 257 the background, 258 the cursor.
#[derive(Clone)]
pub struct ColorOverrides(Vec<Option<Rgb>>);

impl Index<usize> for ColorOverrides {
    type Output = Option<Rgb>;
    fn index(&self, index: usize) -> &Option<Rgb> {
        &self.0[index]
    }
}

/// The colors the terminal answers OSC 4, 10, 11 and 12 queries with: the theme's.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DefaultColors {
    pub palette: [Rgb; 256],
    pub foreground: Rgb,
    pub background: Rgb,
    pub cursor: Rgb,
}

/// What the terminal reported while it parsed, taken with `Term::take_effects`.
#[derive(Default)]
pub struct Effects {
    /// Replies for the program: device attributes, cursor and mode reports, color and size queries.
    pub pty_write: Vec<u8>,
    pub bell: bool,
    /// The title changed: `Some(title)`, `Some("")` after a reset.
    pub title: Option<String>,
    /// A DEC 2026 synchronized output hold ended during the parsed bytes (`?2026l`).
    pub render_hold_released: bool,
}

/// The state the parser's event proxy shares with the screen, behind a mutex because the terminal owns the proxy.
#[derive(Default)]
struct Shared {
    effects: Effects,
    title: String,
    default_colors: Option<DefaultColors>,
    columns: usize,
    screen_lines: usize,
    cell_size: (u16, u16),
    /// Whether DEC 2026 synchronized output holds updates; the proxy rewrites alacritty's `?2026$p` answer with it.
    held: bool,
    /// The replies in the order the parser produced them; color queries resolve against the live colors at the end
    /// of the parse, when the terminal can be read.
    outgoing: Vec<Outgoing>,
}

/// A reply the parser queued: bytes for the program, or a color query the terminal resolves after the parse.
enum Outgoing {
    Bytes(Vec<u8>),
    ColorQuery { index: usize, format: Arc<dyn Fn(GridRgb) -> String + Send + Sync> },
}

/// The event proxy the terminal reports through: replies, the bell, the title, color and size queries.
#[derive(Clone)]
struct Proxy(Arc<Mutex<Shared>>);

impl EventListener for Proxy {
    fn send_event(&self, event: Event) {
        let mut shared = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match event {
            Event::PtyWrite(reply) => {
                let held = shared.held;
                shared.outgoing.push(Outgoing::Bytes(rewrite_reply(&reply, held).into_owned().into_bytes()));
            }
            Event::Bell => shared.effects.bell = true,
            Event::Title(title) => {
                shared.title = title.clone();
                shared.effects.title = Some(title);
            }
            Event::ResetTitle => {
                shared.title.clear();
                shared.effects.title = Some(String::new());
            }
            Event::ColorRequest(index, format) => shared.outgoing.push(Outgoing::ColorQuery { index, format }),
            Event::TextAreaSizeRequest(format) => {
                let size = WindowSize {
                    num_lines: shared.screen_lines as u16,
                    num_cols: shared.columns as u16,
                    cell_width: shared.cell_size.0,
                    cell_height: shared.cell_size.1,
                };
                shared.outgoing.push(Outgoing::Bytes(format(size).into_bytes()));
            }
            Event::MouseCursorDirty | Event::CursorBlinkingChange | Event::Wakeup | Event::ClipboardStore(_, _) | Event::ClipboardLoad(_, _) | Event::Exit | Event::ChildExit(_) => {}
        }
    }
}

/// xterm.js's answers: `CSI c` (`?1;2c`), `CSI > c` (`>0;276;0c`), and `?2026$p` (`?2026;1$y` while synchronized
/// output holds). alacritty_terminal reports itself or always answers `Reset`; every other reply passes through.
fn rewrite_reply(reply: &str, held: bool) -> Cow<'_, str> {
    if reply == "\x1b[?6c" {
        Cow::Owned("\x1b[?1;2c".into())
    } else if reply.starts_with("\x1b[>0;") && reply.ends_with(";1c") {
        Cow::Owned("\x1b[>0;276;0c".into())
    } else if held && reply == "\x1b[?2026;2$y" {
        Cow::Owned("\x1b[?2026;1$y".into())
    } else {
        Cow::Borrowed(reply)
    }
}

/// The reply xterm.js gives `CSI > q` (XTVERSION); VS Code's terminal reports itself as xterm.js, which programs
/// (Neovim's terminfo probing among them) match on.
const XTVERSION_REPLY: &[u8] = b"\x1bP>|xterm.js(6.1.0-beta.337)\x1b\\";

/// The sequences alacritty_terminal 0.25 ignores or implements differently that the screen handles itself while
/// streaming the program's bytes through the parser:
/// - XTVERSION (`CSI > q`), answered as xterm.js does;
/// - DEC 2026 synchronized output (`?2026h` holds the painted frame, `?2026l` releases it; queries pass through);
/// - erase display (`CSI 2 J`), which clears the viewport in place instead of alacritty_terminal's scrolling the
///   content into the scrollback.
/// Every other byte reaches the parser unchanged and in order; only bytes that may still complete a handled
/// sequence wait in `pending` across slice boundaries.
#[derive(Clone, Copy, Default)]
enum FilterState {
    #[default]
    Ground,
    Escape,
    CsiOpen,
    Greater,
    Private { has_2026: bool, value: u16 },
    Plain { first: u16, frozen: bool },
}

enum ScanAction {
    XtVersion,
    SyncSet,
    SyncReset,
    ClearScreen,
}

/// Longer than any handled sequence; a parameter list this long passes through as ordinary bytes.
const MAX_PENDING: usize = 256;

/// The painted frame latched while DEC 2026 synchronized output holds updates.
struct HeldFrame {
    rows: Vec<Row>,
    cursor: Cursor,
    cursor_style: CursorStyle,
    color_overrides: Vec<Option<Rgb>>,
}

/// A timeout that never pends: vte would buffer the bytes between `?2026h` and `?2026l` in its synchronized-update
/// state, which delays color and cursor queries sent inside a hold. The screen parses those bytes live and keeps the
/// painted frame (`HeldFrame`) for the renderer instead, as the original libghostty-vt facade did.
#[derive(Default)]
struct Immediate;

impl Timeout for Immediate {
    fn set_timeout(&mut self, _duration: std::time::Duration) {}

    fn clear_timeout(&mut self) {}

    fn pending_timeout(&self) -> bool {
        false
    }
}

/// The dimensions the terminal is built and resized with.
struct Dims {
    columns: usize,
    screen_lines: usize,
    total_lines: usize,
}

impl Dimensions for Dims {
    fn columns(&self) -> usize {
        self.columns
    }

    fn screen_lines(&self) -> usize {
        self.screen_lines
    }

    fn total_lines(&self) -> usize {
        self.total_lines
    }
}

/// A ref that follows a cell as output scrolls it up; `tracked_point` resolves to `None` once the scrollback drops
/// the cell. The line is kept as `total_lines + line` at track time, which stays put while the buffer scrolls.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TrackedPoint {
    abs_line: u64,
    column: Column,
}

pub struct Term {
    selection: Option<selection::Selection>,
    raw: GridTerm<Proxy>,
    processor: Processor<Immediate>,
    config: Config,
    shared: Arc<Mutex<Shared>>,
    filter: FilterState,
    pending: Vec<u8>,
    held: Option<HeldFrame>,
}

impl Term {
    pub fn new(cols: u16, rows: u16, config: Config) -> Term {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let dims = Dims { columns: cols.max(1) as usize, screen_lines: rows.max(1) as usize, total_lines: rows.max(1) as usize + config.scrolling_history };
        let raw = GridTerm::new(grid_config(&config), &dims, Proxy(Arc::clone(&shared)));
        let mut term = Term { selection: None, raw, processor: Processor::new(), config, shared, filter: FilterState::default(), pending: Vec::new(), held: None };
        term.sync_dimensions();
        term
    }

    /// Applies changed options: the scrollback limit, the word separators and the default cursor.
    pub fn set_options(&mut self, config: Config) {
        if config != self.config {
            self.raw.set_options(grid_config(&config));
            self.config = config;
            self.sync_dimensions();
        }
    }

    pub fn semantic_escape_chars(&self) -> &str {
        &self.config.semantic_escape_chars
    }

    /// The theme's colors, as the terminal's defaults: OSC queries answer with them and OSC sets override them.
    pub fn set_default_colors(&mut self, colors: DefaultColors) {
        self.shared().default_colors = Some(colors);
    }

    /// The OSC 4, 10, 11 and 12 overrides for the painted frame; the latched frame's while DEC 2026 holds updates.
    pub fn color_overrides(&self) -> Cow<'_, ColorOverrides> {
        if let Some(held) = &self.held {
            return Cow::Owned(ColorOverrides(held.color_overrides.clone()));
        }
        Cow::Owned(ColorOverrides(self.live_color_overrides()))
    }

    /// Parses the program's output.
    pub fn advance(&mut self, bytes: &[u8]) {
        let alt_screen = self.raw.mode().contains(GridTermMode::ALT_SCREEN);
        let mut position = 0;
        while position < bytes.len() {
            let byte = bytes[position];
            match self.filter {
                FilterState::Ground => {
                    let start = position;
                    while position < bytes.len() && bytes[position] != 0x1b {
                        position += 1;
                    }
                    if position > start {
                        self.processor.advance(&mut self.raw, &bytes[start..position]);
                    } else {
                        self.pending.clear();
                        self.pending.push(byte);
                        self.filter = FilterState::Escape;
                        position += 1;
                    }
                }
                FilterState::Escape => {
                    position += 1;
                    match byte {
                        b'[' => {
                            self.pending.push(byte);
                            self.filter = FilterState::CsiOpen;
                        }
                        0x1b => {
                            self.pending.clear();
                            self.pending.push(byte);
                        }
                        _ => {
                            self.pending.push(byte);
                            self.flush_pending();
                        }
                    }
                }
                FilterState::CsiOpen => {
                    position += 1;
                    match byte {
                        b'>' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Greater;
                        }
                        b'?' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Private { has_2026: false, value: 0 };
                        }
                        b'0'..=b'9' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Plain { first: (byte - b'0') as u16, frozen: false };
                        }
                        b';' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Plain { first: 0, frozen: true };
                        }
                        0x1b => {
                            self.flush_pending();
                            self.pending.push(byte);
                            self.filter = FilterState::Escape;
                        }
                        _ => {
                            self.pending.push(byte);
                            self.flush_pending();
                        }
                    }
                }
                FilterState::Greater => {
                    position += 1;
                    match byte {
                        b'0'..=b'9' => self.pending.push(byte),
                        b'q' => {
                            self.pending.clear();
                            self.filter = FilterState::Ground;
                            self.apply_scan_action(ScanAction::XtVersion);
                        }
                        0x1b => {
                            self.flush_pending();
                            self.pending.push(byte);
                            self.filter = FilterState::Escape;
                        }
                        _ => {
                            self.pending.push(byte);
                            self.flush_pending();
                        }
                    }
                }
                FilterState::Private { has_2026, value } => {
                    position += 1;
                    match byte {
                        b'0'..=b'9' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Private { has_2026, value: value.saturating_mul(10).saturating_add((byte - b'0') as u16) };
                        }
                        b';' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Private { has_2026: has_2026 || value == 2026, value: 0 };
                        }
                        b'h' | b'l' if has_2026 || value == 2026 => {
                            self.pending.clear();
                            self.filter = FilterState::Ground;
                            self.apply_scan_action(if byte == b'h' { ScanAction::SyncSet } else { ScanAction::SyncReset });
                        }
                        0x1b => {
                            self.flush_pending();
                            self.pending.push(byte);
                            self.filter = FilterState::Escape;
                        }
                        _ => {
                            self.pending.push(byte);
                            self.flush_pending();
                        }
                    }
                }
                FilterState::Plain { first, frozen } => {
                    position += 1;
                    match byte {
                        b'0'..=b'9' => {
                            self.pending.push(byte);
                            if !frozen {
                                self.filter = FilterState::Plain { first: first.saturating_mul(10).saturating_add((byte - b'0') as u16), frozen };
                            }
                        }
                        b';' => {
                            self.pending.push(byte);
                            self.filter = FilterState::Plain { first, frozen: true };
                        }
                        b'J' if first == 2 => {
                            self.pending.clear();
                            self.filter = FilterState::Ground;
                            self.apply_scan_action(ScanAction::ClearScreen);
                        }
                        0x1b => {
                            self.flush_pending();
                            self.pending.push(byte);
                            self.filter = FilterState::Escape;
                        }
                        _ => {
                            self.pending.push(byte);
                            self.flush_pending();
                        }
                    }
                }
            }
            if self.pending.len() > MAX_PENDING {
                self.flush_pending();
            }
        }
        // xterm.js clears the selection when the other buffer activates.
        if self.raw.mode().contains(GridTermMode::ALT_SCREEN) != alt_screen {
            self.selection = None;
        }
        self.flush_outgoing();
    }

    /// Feeds the bytes waiting for a sequence decision to the parser, in order.
    fn flush_pending(&mut self) {
        if !self.pending.is_empty() {
            self.processor.advance(&mut self.raw, &self.pending);
            self.pending.clear();
        }
        self.filter = FilterState::Ground;
    }

    pub fn take_effects(&mut self) -> Effects {
        self.flush_outgoing();
        std::mem::take(&mut self.shared().effects)
    }

    /// RIS: the screens, modes and colors back to their defaults. Parsed as the program would send it, so the
    /// effects (the title reset among them) report like any other parse.
    pub fn reset(&mut self) {
        self.selection = None;
        self.held = None;
        self.shared().held = false;
        self.pending.clear();
        self.filter = FilterState::Ground;
        self.advance(b"\x1bc");
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.selection = None;
        self.held = None;
        self.shared().held = false;
        let dims = Dims {
            columns: cols.max(1) as usize,
            screen_lines: rows.max(1) as usize,
            total_lines: rows.max(1) as usize + self.config.scrolling_history,
        };
        self.raw.resize(dims);
        self.sync_dimensions();
    }

    /// The cell size in pixels, for `CSI 14 t` and `CSI 16 t`.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        let mut shared = self.shared();
        shared.cell_size = (width.min(u16::MAX as u32) as u16, height.min(u16::MAX as u32) as u16);
    }

    /// Whether the program currently holds screen updates via DEC mode 2026 synchronized output.
    pub fn is_render_held(&self) -> bool {
        self.held.is_some()
    }

    /// Ends an active DEC 2026 render hold: the painted frame returns to the live viewport. `false` when not held.
    pub fn release_render_hold(&mut self) -> bool {
        if self.held.take().is_some() {
            self.shared().held = false;
            true
        } else {
            false
        }
    }

    pub fn columns(&self) -> usize {
        self.raw.columns()
    }

    pub fn screen_lines(&self) -> usize {
        self.raw.screen_lines()
    }

    /// The scrollback's lines, which alacritty_terminal keeps exactly at the configured limit.
    pub fn history_size(&self) -> usize {
        self.raw.grid().total_lines() - self.screen_lines()
    }

    pub fn topmost_line(&self) -> Line {
        Line(-(self.history_size() as i32))
    }

    pub fn bottommost_line(&self) -> Line {
        Line(self.screen_lines() as i32 - 1)
    }

    pub fn last_column(&self) -> Column {
        Column(self.columns() - 1)
    }

    pub fn mode(&self) -> TermMode {
        let mode = self.raw.mode();
        let mut result = TermMode::default();
        for (from, to) in [
            (GridTermMode::APP_CURSOR, TermMode::APP_CURSOR),
            (GridTermMode::BRACKETED_PASTE, TermMode::BRACKETED_PASTE),
            (GridTermMode::ALTERNATE_SCROLL, TermMode::ALTERNATE_SCROLL),
            (GridTermMode::MOUSE_REPORT_CLICK, TermMode::MOUSE_REPORT_CLICK),
            (GridTermMode::MOUSE_DRAG, TermMode::MOUSE_DRAG),
            (GridTermMode::MOUSE_MOTION, TermMode::MOUSE_MOTION),
            (GridTermMode::SGR_MOUSE, TermMode::SGR_MOUSE),
            (GridTermMode::UTF8_MOUSE, TermMode::UTF8_MOUSE),
            (GridTermMode::FOCUS_IN_OUT, TermMode::FOCUS_IN_OUT),
            (GridTermMode::SHOW_CURSOR, TermMode::SHOW_CURSOR),
        ] {
            if mode.contains(from) {
                result = result | to;
            }
        }
        if mode.contains(GridTermMode::ALT_SCREEN) {
            result = result | TermMode::ALT_SCREEN;
        }
        if self.held.is_some() {
            result = result | TermMode::SYNCHRONIZED_OUTPUT;
        }
        result
    }

    pub fn cursor(&self) -> Cursor {
        let cursor = &self.raw.grid().cursor;
        Cursor { point: Point::new(Line(cursor.point.line.0), Column(cursor.point.column.0)), input_needs_wrap: cursor.input_needs_wrap }
    }

    /// The cursor to draw: the latched frame's while DEC 2026 holds updates, the live one otherwise.
    pub fn render_cursor(&self) -> Cursor {
        self.held.as_ref().map_or_else(|| self.cursor(), |held| held.cursor)
    }

    /// The pen the next printed character takes (SGR state), as a blank cell. The live pen, as no mode 2026
    /// sequence changes it without the grid's cursor template following.
    pub fn cursor_template(&self) -> Cell {
        convert_cell(&self.raw.grid().cursor.template)
    }

    /// The cursor's shape and blinking as DECSCUSR and the defaults set it; `Hidden` while DECTCEM hides it. The
    /// latched frame's while DEC 2026 holds updates.
    pub fn cursor_style(&self) -> CursorStyle {
        if let Some(held) = &self.held {
            return held.cursor_style;
        }
        self.live_cursor_style()
    }

    /// The viewport's distance from the bottom, in lines.
    pub fn display_offset(&self) -> usize {
        self.raw.grid().display_offset()
    }

    pub fn scroll_display(&mut self, scroll: Scroll) {
        let scroll = match scroll {
            Scroll::Delta(lines) => GridScroll::Delta(lines),
            Scroll::PageUp => GridScroll::PageUp,
            Scroll::PageDown => GridScroll::PageDown,
            Scroll::Top => GridScroll::Top,
            Scroll::Bottom => GridScroll::Bottom,
        };
        self.raw.scroll_display(scroll);
    }

    /// Scrolls so `point` is in the viewport, as little as needed.
    pub fn scroll_to_point(&mut self, point: Point) {
        let offset = self.display_offset() as i32;
        let rows = self.screen_lines() as i32;
        if point.line.0 < -offset {
            self.scroll_display(Scroll::Delta(-offset - point.line.0));
        } else if point.line.0 >= rows - offset {
            self.scroll_display(Scroll::Delta(rows - offset - 1 - point.line.0));
        }
    }

    /// Whether `line` continues on the next one; alacritty_terminal marks the wrapped line's last cell.
    pub fn wraps(&self, line: Line) -> bool {
        assert!(line >= self.topmost_line() && line <= self.bottommost_line(), "line {} is outside the terminal", line.0);
        self.raw.grid()[GridLine(line.0)][GridColumn(self.columns() - 1)].flags.contains(GridFlags::WRAPLINE)
    }

    pub fn cell(&self, point: Point) -> Cell {
        self.assert_line(point.line);
        convert_cell(&self.raw.grid()[GridLine(point.line.0)][GridColumn(point.column.0)])
    }

    /// Any line's cells, one conversion per cell; `viewport_rows` reads the visible lines in one pass.
    pub fn row(&self, line: Line) -> Row {
        self.assert_line(line);
        Row(self.build_row(line))
    }

    /// The viewport's rows, top to bottom, one conversion per cell. While DEC 2026 synchronized output holds updates
    /// this is the latched frame (scrolling into the scrollback reads the live buffer).
    pub fn viewport_rows(&self) -> Cow<'_, [Row]> {
        if let Some(held) = &self.held {
            if self.display_offset() == 0 {
                return Cow::Borrowed(held.rows.as_slice());
            }
        }
        Cow::Owned(self.live_viewport_rows())
    }

    fn live_viewport_rows(&self) -> Vec<Row> {
        let offset = self.display_offset() as i32;
        (0..self.screen_lines()).map(|index| Row(self.build_row(Line(index as i32 - offset)))).collect()
    }

    fn track(&self, point: Point) -> TrackedPoint {
        self.assert_line(point.line);
        let total = self.raw.grid().total_lines() as i64;
        TrackedPoint { abs_line: (total + point.line.0 as i64) as u64, column: point.column }
    }

    fn tracked_point(&self, tracked: &TrackedPoint) -> Option<Point> {
        let line = tracked.abs_line as i64 - self.raw.grid().total_lines() as i64;
        if line > self.bottommost_line().0 as i64 || line < -(self.history_size() as i64) {
            return None;
        }
        Some(Point::new(Line(line as i32), tracked.column))
    }

    pub fn title(&self) -> String {
        self.shared().title.clone()
    }

    fn build_row(&self, line: Line) -> Vec<Cell> {
        let row = &self.raw.grid()[GridLine(line.0)];
        (0..self.columns()).map(|column| convert_cell(&row[GridColumn(column)])).collect()
    }

    fn assert_line(&self, line: Line) {
        assert!(line >= self.topmost_line() && line <= self.bottommost_line(), "line {} is outside the terminal", line.0);
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Copies the terminal's dimensions into the shared state, for the size replies the proxy formats mid-parse.
    fn sync_dimensions(&mut self) {
        let mut shared = self.shared();
        shared.columns = self.columns();
        shared.screen_lines = self.screen_lines();
    }

    fn live_cursor_style(&self) -> CursorStyle {
        let style = self.raw.cursor_style();
        let shape = if self.raw.mode().contains(GridTermMode::SHOW_CURSOR) {
            cursor_shape(style.shape)
        } else {
            CursorShape::Hidden
        };
        CursorStyle { shape, blinking: style.blinking }
    }

    fn live_color_overrides(&self) -> Vec<Option<Rgb>> {
        let colors = self.raw.colors();
        let mut overrides = vec![None; 259];
        for index in 0..256 {
            overrides[index] = colors[index].map(Into::into);
        }
        overrides[256] = colors[NamedColor::Foreground].map(Into::into);
        overrides[257] = colors[NamedColor::Background].map(Into::into);
        overrides[258] = colors[NamedColor::Cursor].map(Into::into);
        overrides
    }

    fn capture_frame(&self) -> HeldFrame {
        HeldFrame { rows: self.live_viewport_rows(), cursor: self.cursor(), cursor_style: self.live_cursor_style(), color_overrides: self.live_color_overrides() }
    }

    fn apply_scan_action(&mut self, action: ScanAction) {
        match action {
            ScanAction::XtVersion => self.shared().outgoing.push(Outgoing::Bytes(XTVERSION_REPLY.to_vec())),
            ScanAction::SyncSet => {
                if self.held.is_none() {
                    let frame = self.capture_frame();
                    self.held = Some(frame);
                    self.shared().held = true;
                }
            }
            ScanAction::SyncReset => {
                if self.held.take().is_some() {
                    let mut shared = self.shared();
                    shared.held = false;
                    shared.effects.render_hold_released = true;
                }
            }
            ScanAction::ClearScreen => {
                // xterm.js and libghostty-vt erase display 2 in place; alacritty_terminal's `clear_viewport` moves
                // the erased lines into the scrollback instead.
                self.raw.grid_mut().reset_region(..);
                self.selection = None;
            }
        }
    }

    /// Resolves the queued replies in order against the live colors, which the parser could not read while it ran.
    fn flush_outgoing(&mut self) {
        let mut shared = self.shared();
        if shared.outgoing.is_empty() {
            return;
        }
        let outgoing = std::mem::take(&mut shared.outgoing);
        let colors = self.raw.colors();
        for item in outgoing {
            match item {
                Outgoing::Bytes(bytes) => shared.effects.pty_write.extend_from_slice(&bytes),
                Outgoing::ColorQuery { index, format } => {
                    if let Some(color) = resolve_color(colors, shared.default_colors.as_ref(), index) {
                        shared.effects.pty_write.extend_from_slice(format(color.into()).as_bytes());
                    }
                }
            }
        }
    }
}

fn grid_config(config: &Config) -> GridConfig {
    GridConfig {
        scrolling_history: config.scrolling_history,
        default_cursor_style: GridCursorStyle { shape: grid_cursor_shape(config.default_cursor_style.shape), blinking: config.default_cursor_style.blinking },
        vi_mode_cursor_style: None,
        semantic_escape_chars: config.semantic_escape_chars.clone(),
        kitty_keyboard: false,
        osc52: Osc52::default(),
    }
}

fn grid_cursor_shape(shape: CursorShape) -> GridCursorShape {
    match shape {
        CursorShape::Block => GridCursorShape::Block,
        CursorShape::Underline => GridCursorShape::Underline,
        CursorShape::Beam => GridCursorShape::Beam,
        CursorShape::HollowBlock => GridCursorShape::HollowBlock,
        CursorShape::Hidden => GridCursorShape::Hidden,
    }
}

fn cursor_shape(shape: GridCursorShape) -> CursorShape {
    match shape {
        GridCursorShape::Block => CursorShape::Block,
        GridCursorShape::Underline => CursorShape::Underline,
        GridCursorShape::Beam => CursorShape::Beam,
        GridCursorShape::HollowBlock => CursorShape::HollowBlock,
        GridCursorShape::Hidden => CursorShape::Hidden,
    }
}

fn convert_cell(raw: &GridCell) -> Cell {
    let mut cell = Cell {
        c: raw.c,
        zerowidth: raw.zerowidth().map(<[char]>::to_vec).unwrap_or_default(),
        fg: convert_color(raw.fg),
        bg: convert_color(raw.bg),
        underline_color: raw.underline_color().map(convert_color),
        flags: Flags::empty(),
    };
    for (from, to) in [
        (GridFlags::BOLD, Flags::BOLD),
        (GridFlags::ITALIC, Flags::ITALIC),
        (GridFlags::DIM, Flags::DIM),
        (GridFlags::INVERSE, Flags::INVERSE),
        (GridFlags::HIDDEN, Flags::HIDDEN),
        (GridFlags::STRIKEOUT, Flags::STRIKEOUT),
        (GridFlags::UNDERLINE, Flags::UNDERLINE),
        (GridFlags::DOUBLE_UNDERLINE, Flags::DOUBLE_UNDERLINE),
        (GridFlags::UNDERCURL, Flags::UNDERCURL),
        (GridFlags::DOTTED_UNDERLINE, Flags::DOTTED_UNDERLINE),
        (GridFlags::DASHED_UNDERLINE, Flags::DASHED_UNDERLINE),
        (GridFlags::WIDE_CHAR, Flags::WIDE_CHAR),
        (GridFlags::WIDE_CHAR_SPACER, Flags::WIDE_CHAR_SPACER),
        (GridFlags::LEADING_WIDE_CHAR_SPACER, Flags::LEADING_WIDE_CHAR_SPACER),
        (GridFlags::WRAPLINE, Flags::WRAPLINE),
    ] {
        if raw.flags.contains(from) {
            cell.flags.insert(to);
        }
    }
    cell
}

fn convert_color(color: GridColor) -> Color {
    match color {
        GridColor::Spec(rgb) => Color::Spec(rgb.into()),
        GridColor::Indexed(index) => Color::Indexed(index),
        GridColor::Named(named) => match named {
            NamedColor::Foreground | NamedColor::BrightForeground | NamedColor::DimForeground => Color::Foreground,
            NamedColor::Background => Color::Background,
            NamedColor::Cursor => Color::Foreground,
            NamedColor::Black | NamedColor::DimBlack => Color::Indexed(0),
            NamedColor::Red | NamedColor::DimRed => Color::Indexed(1),
            NamedColor::Green | NamedColor::DimGreen => Color::Indexed(2),
            NamedColor::Yellow | NamedColor::DimYellow => Color::Indexed(3),
            NamedColor::Blue | NamedColor::DimBlue => Color::Indexed(4),
            NamedColor::Magenta | NamedColor::DimMagenta => Color::Indexed(5),
            NamedColor::Cyan | NamedColor::DimCyan => Color::Indexed(6),
            NamedColor::White | NamedColor::DimWhite => Color::Indexed(7),
            NamedColor::BrightBlack => Color::Indexed(8),
            NamedColor::BrightRed => Color::Indexed(9),
            NamedColor::BrightGreen => Color::Indexed(10),
            NamedColor::BrightYellow => Color::Indexed(11),
            NamedColor::BrightBlue => Color::Indexed(12),
            NamedColor::BrightMagenta => Color::Indexed(13),
            NamedColor::BrightCyan => Color::Indexed(14),
            NamedColor::BrightWhite => Color::Indexed(15),
        },
    }
}

/// The effective color for an OSC 4, 10, 11 or 12 query: the program's override, else the terminal's defaults.
fn resolve_color(colors: &GridColors, defaults: Option<&DefaultColors>, index: usize) -> Option<Rgb> {
    if index >= 259 {
        return None;
    }
    if let Some(color) = colors[index] {
        return Some(color.into());
    }
    let defaults = defaults?;
    match index {
        0..=255 => defaults.palette.get(index).copied(),
        256 => Some(defaults.foreground),
        257 => Some(defaults.background),
        258 => Some(defaults.cursor),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
