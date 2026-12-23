import { afterEach, expect, setDefaultTimeout, test } from 'bun:test';
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, join } from 'node:path';

// As port/tools/linux/deb.test.ts: on Windows bash, jq and the fake tools start slowly, and a run can take over bun's 5 s default.
setDefaultTimeout(30_000);

const dirs: string[] = [];
afterEach(() => {
	for (const dir of dirs.splice(0)) rmSync(dir, { recursive: true, force: true });
});

function script(path: string, body: string) {
	writeFileSync(path, `#!/bin/sh\n${body}\n`);
	chmodSync(path, 0o755);
}

const manifest = JSON.stringify({ name: 'js-debug', version: '1.151.0', main: './src/extension.js' });

// Runs fetch-builtin-extensions on a product.json naming js-debug, with a fake VSIX: the folder `vsix`, which the fake
// curl hands out for every extension. The fake unzip extracts as Git for Windows' UnZip 6.00 does: given a pattern,
// its `*` matches no `/`, so `extension/*` yields only the top-level files (rscode#1187).
function run({ withMain = true, installed = undefined as string | undefined } = {}) {
	const dir = mkdtempSync(join(tmpdir(), 'fetch-builtin-'));
	dirs.push(dir);
	const vsix = join(dir, 'vsix');
	mkdirSync(join(vsix, 'extension/src'), { recursive: true });
	writeFileSync(join(vsix, 'extension/package.json'), manifest);
	if (withMain) writeFileSync(join(vsix, 'extension/src/extension.js'), 'exports.activate = () => {};\n');
	const src = join(dir, 'upstream');
	mkdirSync(src);
	writeFileSync(join(src, 'product.json'), JSON.stringify({ builtInExtensions: [{ name: 'ms-vscode.js-debug', version: '1.151.0' }] }));
	const folder = join(dir, 'builtInExtensions');
	if (installed) {
		mkdirSync(join(folder, 'ms-vscode.js-debug'), { recursive: true });
		writeFileSync(join(folder, 'ms-vscode.js-debug/package.json'), installed);
	}
	const bin = join(dir, 'bin');
	mkdirSync(bin);
	script(join(bin, 'curl'), `if [ "$2" = -o ]; then printf '%s' "$4" > "$3"; else printf '{"downloads":{"universal":"%s"}}' '${vsix.replaceAll('\\', '/')}'; fi`);
	script(join(bin, 'unzip'), [
		'src=$(cat "$2"); dest=$(eval echo "\\${$#}")',
		'if [ $# -eq 5 ]; then mkdir -p "$dest/extension"; find "$src/extension" -maxdepth 1 -type f -exec cp {} "$dest/extension" \\;',
		'else cp -R "$src/." "$dest"; fi',
	].join('\n'));
	const env = { ...process.env, VSCODE_SRC: src, PATH: `${bin}${delimiter}${process.env.PATH}` };
	const result = Bun.spawnSync(['bash', join(import.meta.dir, 'fetch-builtin-extensions'), folder, 'linux-x64'], { env });
	return { code: result.exitCode, stderr: result.stderr.toString(), extension: join(folder, 'ms-vscode.js-debug') };
}

test('the whole VSIX is extracted, subfolders included', () => {
	const { code, extension } = run();
	expect(code).toBe(0);
	expect(existsSync(join(extension, 'src/extension.js'))).toBe(true);
});

test('an installed extension of the same version without its main file is fetched again', () => {
	const { code, extension } = run({ installed: manifest });
	expect(code).toBe(0);
	expect(existsSync(join(extension, 'src/extension.js'))).toBe(true);
});

test('a VSIX without the main file its package.json names fails, naming the file', () => {
	const { code, stderr } = run({ withMain: false });
	expect(code).not.toBe(0);
	expect(stderr).toContain('ms-vscode.js-debug 1.151.0: package.json names ./src/extension.js, which the VSIX does not hold');
});
