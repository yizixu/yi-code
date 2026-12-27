import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, renameSync, rmSync } from 'node:fs';
import { release } from 'node:os';
import { dirname, join, resolve } from 'node:path';

const [directory, ...extra] = process.argv.slice(2);
if (!directory || extra.length) {
  throw new Error('用法：node website/package.mjs <输出目录>');
}

const macos = process.platform === 'darwin';
if (process.arch !== 'x64' || (process.platform !== 'win32' && !macos)) {
  throw new Error('请在 Windows x64 或 macOS Intel 14+ 上运行');
}

const { YI_CODE_SITE_URL: siteInput, YI_CODE_SITE_KEY: siteKey, ...env } = process.env;
if (macos) {
  // macOS 14 对应 Darwin 23，Rosetta 下 Node 也会报告 x64。
  const arm64 = execFileSync('/usr/sbin/sysctl', ['-in', 'hw.optional.arm64'], { encoding: 'utf8', env });
  if (Number.parseInt(release(), 10) < 23 || arm64.trim() === '1') {
    throw new Error('请在 macOS Intel 14+ 上运行');
  }
}

const url = URL.parse(siteInput ?? '');
const site = url?.href.replace(/\/+$/, '');
if (!site || !/^https:\/\/[^/?#@\\]+(?:\/[^?#\\]*)?$/i.test(siteInput) ||
    /[\s\p{Cc}]/u.test(siteInput) || site.endsWith('/index.html')) {
  throw new Error('YI_CODE_SITE_URL 必须是 HTTPS 发布根 URL，不能含凭证、查询、片段或末尾的 /index.html');
}

const keyBytes = Buffer.from(siteKey ?? '', 'base64');
if (keyBytes.length !== 32 || keyBytes.toString('base64') !== siteKey) {
  throw new Error('YI_CODE_SITE_KEY 必须是 32 字节公钥的标准 Base64 编码');
}

const root = resolve(import.meta.dirname, '..');
const output = resolve(directory);
const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--no-deps', '--locked', '--format-version', '1'], {
  cwd: root,
  encoding: 'utf8',
  env,
}));
const version = metadata.packages.find(pkg => pkg.name === 'yi-code')?.version;
if (!version || !/^\d+\.\d+\.\d+(?:-beta\.\d+)?$/.test(version)) {
  throw new Error('yi-code 版本必须是 x.y.z 或 x.y.z-beta.N');
}
if (env.GITHUB_REF_TYPE === 'tag' && env.GITHUB_REF_NAME !== `v${version}`) {
  throw new Error(`Git 标签必须与 Cargo 版本一致，预期为 v${version}`);
}

function findIscc() {
  const locations = [join(process.env.LOCALAPPDATA, 'Programs'), process.env.ProgramFiles];
  const iscc = env.ISCC_PATH ? resolve(env.ISCC_PATH) : locations
    .map(root => join(root, 'Inno Setup 7', 'ISCC.exe'))
    .find(path => existsSync(path));
  if (!iscc) throw new Error('请安装 Inno Setup 7 或设置 ISCC_PATH');
  const compiler = spawnSync(iscc, ['--version'], { encoding: 'utf8', env });
  if (compiler.status !== 0 || !/^7\./.test(compiler.stdout.trim())) {
    throw new Error('找不到可用的 Inno Setup 7 编译器，请检查安装目录或设置 ISCC_PATH');
  }
  if (!existsSync(join(dirname(iscc), 'Languages', 'ChineseSimplified.isl'))) {
    throw new Error('Inno Setup 7 缺少 Languages\\ChineseSimplified.isl');
  }
  return iscc;
}

const iscc = macos ? null : findIscc();
const bin = join(metadata.target_directory, 'release');
const buildEnv = { ...env, YI_CODE_SITE_URL: site, YI_CODE_SITE_KEY: siteKey };
if (macos) buildEnv.MACOSX_DEPLOYMENT_TARGET = '14.0';
execFileSync('cargo', ['build', '--release', '--locked', '--bins'], { cwd: root, env: buildEnv, stdio: 'inherit' });

mkdirSync(output, { recursive: true });
const stage = mkdtempSync(join(output, '.yi-code-'));
const options = { cwd: root, env, stdio: 'inherit' };
try {
  const files = [];
  if (macos) {
    execFileSync('bash', [join(root, 'macos', 'package.sh'), version, bin, stage], options);
    files.push(`yi-code-${version}-macos-intel.dmg`);
  } else {
    const zip = `yi-code-${version}-windows-x64.zip`;
    execFileSync(iscc, [
      '--quiet',
      `--define=AppVersion=${version}`,
      `--define=BinDir=${bin}`,
      `--define=SiteUrl=${site}`,
      `--output-dir=${stage}`,
      join(import.meta.dirname, 'yi-code.iss'),
    ], options);
    const tar = join(process.env.SystemRoot, 'System32', 'tar.exe');
    execFileSync(tar, ['-acf', join(stage, zip), 'yi-code.exe', 'yi.exe'], { ...options, cwd: bin });
    files.push(`yi-code-Setup-${version}.exe`, zip);
  }
  for (const file of files) {
    const destination = join(output, file);
    renameSync(join(stage, file), destination);
    console.log(destination);
  }
} finally {
  rmSync(stage, { recursive: true, force: true });
}
