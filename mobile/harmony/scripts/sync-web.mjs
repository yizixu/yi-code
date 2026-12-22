import {
  copyFileSync, existsSync, mkdirSync, readdirSync, realpathSync, renameSync, rmSync, statSync
} from 'node:fs';
import { dirname, isAbsolute, join, relative, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const project = realpathSync(fileURLToPath(new URL('..', import.meta.url)));
const destination = join(project, 'entry', 'src', 'main', 'resources', 'rawfile', 'nsh-web');
const icon = join(project, 'AppScope', 'resources', 'base', 'media', 'app_icon.png');
const transaction = join(project, '.nsh-sync');

function contains(parent, child) {
  const path = relative(parent, child);
  return !isAbsolute(path) && path !== '..' && !path.startsWith(`..${sep}`);
}

function copySite(source, target) {
  mkdirSync(target);
  const entries = readdirSync(source, { withFileTypes: true });
  const files = new Set(entries.filter((entry) => entry.isFile()).map((entry) => entry.name));
  let count = 0;
  for (const entry of entries) {
    const input = join(source, entry.name);
    const output = join(target, entry.name);
    if (entry.isDirectory()) {
      count += copySite(input, output);
    } else if (entry.isFile()) {
      // ArkWeb receives the original bytes, so only skip an encoded copy with an original next to it.
      if (/\.(br|gz)$/.test(entry.name) && files.has(entry.name.slice(0, -3))) {
        continue;
      }
      copyFileSync(input, output);
      count++;
    } else {
      throw new Error(`产物包含链接或特殊文件：${input}`);
    }
  }
  return count;
}

function sync(input) {
  const source = realpathSync(input);
  if (!statSync(source).isDirectory()) {
    throw new Error('请传入包含 index.html 的 NSH Web 产物目录。');
  }
  if ([destination, transaction].some((path) => contains(path, source) || contains(source, path))) {
    throw new Error('产物目录不能和同步目标或临时目录重叠。');
  }
  const rootFiles = readdirSync(source, { withFileTypes: true })
    .filter((entry) => entry.isFile()).map((entry) => entry.name);
  if (!rootFiles.includes('index.html') || !rootFiles.some((name) => /^nsh\.[a-f\d]+\.js$/.test(name)) ||
      !rootFiles.some((name) => /^nsh\.[a-f\d]+\.wasm$/.test(name))) {
    throw new Error('目录缺少 index.html、NSH 浏览器运行时或 NSH Wasm，请使用 nsh package --target web 的完整输出。');
  }

  const parent = dirname(destination);
  mkdirSync(parent, { recursive: true });
  const iconParent = dirname(icon);
  mkdirSync(iconParent, { recursive: true });
  for (const directory of [parent, iconParent]) {
    if (realpathSync(directory) !== directory) {
      throw new Error(`同步目标的上级目录指向其他位置：${directory}`);
    }
  }
  mkdirSync(transaction);
  const next = join(transaction, 'next');
  const previous = join(transaction, 'previous');
  const nextIcon = join(transaction, 'app_icon.png');
  let keepPrevious = false;
  try {
    copyFileSync(join(project, '..', 'icon.png'), nextIcon);
    const count = copySite(source, next);
    if (existsSync(destination)) {
      renameSync(destination, previous);
    }
    try {
      renameSync(nextIcon, icon);
      renameSync(next, destination);
    } catch (error) {
      if (existsSync(previous)) {
        keepPrevious = true;
        renameSync(previous, destination);
        keepPrevious = false;
      }
      throw error;
    }
    console.log(`已同步 ${count} 个 NSH Web 文件到 ${destination}`);
  } finally {
    if (keepPrevious) {
      console.error(`上次的资源仍保存在 ${previous}`);
    } else {
      rmSync(transaction, { recursive: true });
    }
  }
}

try {
  if (process.argv.length !== 3) {
    throw new Error('用法：node harmony/scripts/sync-web.mjs <NSH Web 产物目录>');
  }
  sync(process.argv[2]);
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
