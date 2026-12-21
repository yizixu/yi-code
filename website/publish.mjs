import { execFileSync } from 'node:child_process';
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify } from 'node:crypto';
import { existsSync, mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { isIPv4 } from 'node:net';
import { join, resolve } from 'node:path';

const [address, notes] = process.argv.slice(2);
if (!isIPv4(address) || !notes?.trim()) {
  throw new Error('用法：node website/publish.mjs <局域网 IPv4> "更新说明"');
}

function findIscc() {
  if (process.env.ISCC_PATH && existsSync(process.env.ISCC_PATH)) {
    return process.env.ISCC_PATH;
  }
  try {
    const found = execFileSync('where.exe', ['ISCC.exe'], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'] })
      .split(/\r?\n/)
      .map(line => line.trim())
      .find(line => line && existsSync(line));
    if (found) return found;
  } catch {}
  const bases = [
    process.env.LOCALAPPDATA && join(process.env.LOCALAPPDATA, 'Programs'),
    process.env['ProgramFiles(x86)'],
    process.env.ProgramFiles,
  ].filter(Boolean);
  for (const base of bases) {
    for (const dir of ['Inno Setup 7', 'Inno Setup 6']) {
      const candidate = join(base, dir, 'ISCC.exe');
      if (existsSync(candidate)) return candidate;
    }
  }
  throw new Error('未找到 Inno Setup 编译器 ISCC.exe，请先安装 Inno Setup 7（winget install JRSoftware.InnoSetup.7）');
}

const iscc = findIscc();
const root = resolve(import.meta.dirname, '..');
const releases = join(root, '.local', 'website');
const manifest = join(releases, 'update.json');
const issFile = join(import.meta.dirname, 'yi-code.iss');
const keyDir = join(process.env.LOCALAPPDATA, 'yi-code', 'publisher');
const keyFile = join(keyDir, 'ed25519.pem');
mkdirSync(releases, { recursive: true });
mkdirSync(keyDir, { recursive: true });
if (!existsSync(keyFile) && !existsSync(manifest)) {
  const { privateKey } = generateKeyPairSync('ed25519');
  writeFileSync(keyFile, privateKey.export({ format: 'pem', type: 'pkcs8' }), { flag: 'wx' });
}
const key = createPrivateKey(readFileSync(keyFile));
const publicKey = createPublicKey(key);
const { x } = publicKey.export({ format: 'jwk' });
const metadata = execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: root });
const { version } = JSON.parse(metadata).packages.find(pkg => pkg.name === 'yi-code');
if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error('官网只发布正式版');

function previousVersion() {
  if (!existsSync(manifest)) return;
  const { payload, signature } = JSON.parse(readFileSync(manifest));
  if (!verify(null, Buffer.from(payload), publicKey, Buffer.from(signature, 'base64'))) {
    throw new Error('已有清单与发布密钥不匹配');
  }
  return JSON.parse(payload).version;
}

const previous = previousVersion();
if (previous && version.localeCompare(previous, 'en', { numeric: true }) <= 0) {
  throw new Error(`请将 Cargo.toml 的版本提高到 ${previous} 以上`);
}
const site = `http://${address}:8080`;
execFileSync('cargo', ['build', '--release', '--target-dir', 'target', '--bin', 'yi-code', '--bin', 'yi'], {
  cwd: root,
  stdio: 'inherit',
  env: {
    ...process.env,
    YI_CODE_SITE_URL: site,
    YI_CODE_SITE_KEY: Buffer.from(x, 'base64url').toString('base64'),
  },
});

// 先落地安装包和按内容寻址的更新包，最后替换签名清单，已开始的下载继续使用原包。
const archive = join(releases, `${process.pid}.zip`);
const setupBase = `${process.pid}-setup`;
const setupTemp = join(releases, `${setupBase}.exe`);
const next = join(releases, `${process.pid}.json`);
const installerFile = `yi-code-Setup-${version}.exe`;
try {
  execFileSync('tar.exe', ['-acf', archive, 'yi-code.exe', 'yi.exe'], { cwd: join(root, 'target', 'release') });
  execFileSync(
    iscc,
    [
      '--quiet',
      `--define=AppVersion=${version}`,
      `--define=RepoRoot=${root}`,
      `--define=SiteUrl=${site}`,
      `--output-dir=${releases}`,
      `--output-filename=${setupBase}`,
      issFile,
    ],
    { cwd: root, stdio: 'inherit' },
  );
  const zipBytes = readFileSync(archive);
  const sha256 = createHash('sha256').update(zipBytes).digest('hex');
  const installerBytes = readFileSync(setupTemp);
  const installerSha256 = createHash('sha256').update(installerBytes).digest('hex');
  const payload = JSON.stringify({
    version,
    notes: notes.trim(),
    sha256,
    size: zipBytes.length,
    installer: {
      file: installerFile,
      sha256: installerSha256,
      size: installerBytes.length,
    },
    published_at: new Date().toISOString(),
  });
  const signature = sign(null, Buffer.from(payload), key).toString('base64');
  const signed = JSON.stringify({ payload, signature });
  if (Buffer.byteLength(signed) > 65536) throw new Error('清单超过 64 KiB，请缩短更新说明');
  writeFileSync(next, signed);
  if (previous !== previousVersion()) throw new Error('构建期间已有新版本发布');
  renameSync(archive, join(releases, `yi-code-${sha256}.zip`));
  renameSync(setupTemp, join(releases, installerFile));
  renameSync(next, manifest);
  console.log(`${site}  v${version}`);
  console.log(`  installer: ${installerFile}  ${installerBytes.length} bytes  SHA256 ${installerSha256}`);
  console.log(`  updater:   yi-code-${sha256}.zip  ${zipBytes.length} bytes  SHA256 ${sha256}`);
} finally {
  for (const temp of [archive, setupTemp, next]) {
    if (existsSync(temp)) rmSync(temp, { force: true });
  }
}
