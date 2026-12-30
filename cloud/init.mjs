import { createHash, randomBytes } from 'node:crypto';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

// 本机生成令牌。服务器只需要输出的摘要，配置文件保留在电脑上。
const [address, directory, ...extra] = process.argv.slice(2);
const match = address && /^https:\/\/(\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::[0-9]{1,5})?\/?$/i.exec(address);
const url = match && URL.parse(address);
if (!directory || extra.length || !url || url.port === '0' || (!match[1].startsWith('[') &&
    (match[1].toLowerCase() !== url.hostname || /^\.|\.\.|\.$/.test(url.hostname)))) {
  console.error('用法  node init.mjs https://relay.example.com 工作台数据目录');
  process.exit(1);
}

const path = join(directory, 'relay.json');
if (existsSync(path)) {
  console.error('此目录已有 relay.json，请选择新目录生成独立配置。');
  process.exit(1);
}
mkdirSync(directory, { recursive: true, mode: 0o700 });
const token = randomBytes(32).toString('base64url');
writeFileSync(path, JSON.stringify({ url: url.origin, token }, null, 2), {
  flag: 'wx', mode: 0o600, flush: true,
});
console.log('YI_RELAY_TOKEN_SHA256=' + createHash('sha256').update(token).digest('hex'));
