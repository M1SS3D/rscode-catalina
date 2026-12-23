import { chmodSync, cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

const version = '7.1.0';
// npm dist.integrity for each native @tsrs package. No install scripts or runtime downloads.
const hashes: Record<string, string> = {
	'darwin-arm64': 'n+Wyajwi6dKXjlyUS7Qh3LVUbJTgUEi1y6C+/s0hMt+zzq/E5F0gtqC8WhUHbxhJeYFR7XFD3TzZVO/hC6n3Qg==',
	'darwin-x64': 'wN2Rc18yxrbfIg6GEultdmr7pGNlQYFUElk/5vpqJ0lhfjgb0oUhKHlucjLkDlhP85KoNuU6ZhSBTAyi5qQB4g==',
	'linux-x64-gnu': 'V7kG7ZCcySzxBL5pGMbUhJjCkKvWqWLsnLijMHaaXMxTRl233RS2uezDWQEQPfn+fBtPSXDMCDmifLVh9G0Tvg==',
	'linux-arm64-gnu': '/Ej76GLto1RIHJsQIKnkCqis0aIVi6BK0Y5WE+ZOAXCTlHiOOZFoQJP4BelIF5hM3wcO430xw/SkemjiuILPJw==',
	'win32-x64': 't8CVwCVu05ytGwcYdUv488VlPK/bOIiyO/6M/HCXVrW6vB/g8Yu2V82tpiqDzrOwb3C3BcCkEHTcIUFJfvgnKQ==',
	'win32-arm64': 'FNWE/8OiAMT/319tn12G2hPGETL9oVcJcK7E6KZg2JcQIntRaqrlhWgcSB3TRlYNN2WVqcTZPzKT3LCF/qfYPg==',
};

export async function copyTsrs(extension: string, platform: string, arch: string) {
	const target = platform + '-' + arch + (platform === 'linux' ? '-gnu' : '');
	if (!hashes[target]) throw new Error('Unsupported tsrs target ' + target);
	const name = target + '-' + version + '.tgz';
	const cache = join(import.meta.dir, '../../../native/target/tsrs');
	mkdirSync(cache, { recursive: true });
	const archive = join(cache, name);
	const valid = (bytes: Buffer) => new Bun.CryptoHasher('sha512').update(bytes).digest('base64') === hashes[target];
	if (!existsSync(archive) || !valid(readFileSync(archive))) {
		const response = await fetch('https://registry.npmjs.org/@tsrs/' + target + '/-/' + name);
		if (!response.ok) throw new Error(name + ': HTTP ' + response.status);
		const bytes = Buffer.from(await response.arrayBuffer());
		if (!valid(bytes)) throw new Error(name + ': SHA-512 mismatch');
		writeFileSync(archive, bytes);
	}
	const sdk = join(extension, 'tsrs');
	mkdirSync(sdk, { recursive: true });
	// Git Bash's tar interprets a drive letter in the archive name as a remote host.
	await Bun.$`tar -xzf - --strip-components=1 < ${Bun.file(archive)}`.cwd(sdk);
	rmSync(join(sdk, 'tsgo.exe'), { force: true });
	if (platform !== 'win32') chmodSync(join(sdk, 'tsrs'), 0o755);
	cpSync(join(import.meta.dir, 'tsrs.js'), join(extension, 'out', 'tsrs.js'));
	return sdk;
}
