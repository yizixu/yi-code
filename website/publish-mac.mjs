import { createHash, createPublicKey, sign, verify } from 'node:crypto';
import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { basename, join, resolve } from 'node:path';

const source = process.argv[2];
const file = basename(source ?? '');
const match = /^yi-code-(\d+\.\d+\.\d+)-macos-intel\.dmg$/.exec(file);
if (!match) throw new Error('用法：node website/publish-mac.mjs <yi-code-版本-macos-intel.dmg>');
const version = match[1];
const folder = resolve(import.meta.dirname, '../.local/website');
const key = readFileSync(join(process.env.LOCALAPPDATA, 'yi-code', 'publisher', 'ed25519.pem'));
const publicKey = createPublicKey(key);
const manifest = join(folder, 'mac.json');
const previous = JSON.parse(readFileSync(existsSync(manifest) ? manifest : join(folder, 'update.json')));
if (!verify(null, Buffer.from(previous.payload), publicKey, Buffer.from(previous.signature, 'base64'))) {
  throw new Error('发布密钥与官网签名不符');
}
if (existsSync(manifest) && version.localeCompare(JSON.parse(previous.payload).version, 'en', { numeric: true }) <= 0) {
  throw new Error('请提高 macOS 版本号');
}
const bytes = readFileSync(source);
if (bytes.subarray(-512, -508).toString() !== 'koly') throw new Error('DMG 格式无效');
const sha256 = createHash('sha256').update(bytes).digest('hex');
const notes = process.argv[3]?.trim() || '';
const payload = JSON.stringify({ version, file, size: bytes.length, sha256, notes, published_at: new Date().toISOString() });
const signature = sign(null, Buffer.from(payload), key).toString('base64');
const temp = join(folder, `mac-${process.pid}`);
writeFileSync(`${temp}.dmg`, bytes);
renameSync(`${temp}.dmg`, join(folder, file));
writeFileSync(`${temp}.json`, JSON.stringify({ payload, signature }));
renameSync(`${temp}.json`, manifest);
console.log(file, sha256);
