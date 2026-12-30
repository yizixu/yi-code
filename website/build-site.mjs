import { copyFile, mkdir } from 'node:fs/promises';
import { join, resolve } from 'node:path';

const outputArg = process.argv[2];
if (!outputArg) {
  console.error('用法：node website/build-site.mjs <出站目录>');
  process.exit(1);
}

const site = import.meta.dirname;
const assets = resolve(site, '../assets');
const output = resolve(outputArg);
await mkdir(output, { recursive: true });

for (const file of [
  'index.html',
  'site.css',
  'site.js',
  'workbench-review.webp',
  'workbench-group.webp',
  'workbench-collab.webp',
  'workbench-files.webp',
]) {
  await copyFile(join(site, file), join(output, file));
}
await copyFile(join(assets, 'yi-code-logo.svg'), join(output, 'logo.svg'));
for (const file of [
  'codex.svg',
  'opencode.svg',
  'antigravity.svg',
  'codebuddy.svg',
  'pi.svg',
  'vscode.svg',
  'cursor.svg',
  'zed.svg',
  'windsurf.svg',
  'intellij.svg',
  'pycharm.svg',
]) {
  await copyFile(join(assets, 'icons', file), join(output, file));
}
