import { open } from 'node:fs/promises';
import { createServer } from 'node:http';
import { BlockList, isIPv4 } from 'node:net';
import { extname, join, resolve } from 'node:path';
import { pipeline } from 'node:stream/promises';

const site = import.meta.dirname;
const assets = resolve(site, '../assets');
const releases = resolve(site, '../.local/website');
const files = new Map([
  ['/', join(site, 'index.html')],
  ['/site.css', join(site, 'site.css')],
  ['/site.js', join(site, 'site.js')],
  ['/dusk.webp', join(site, 'dusk.webp')],
  ['/search.webp', join(site, 'search.webp')],
  ['/tests.webp', join(site, 'tests.webp')],
  ['/review.webp', join(site, 'review.webp')],
  ['/logo.svg', join(assets, 'yi-code-logo.svg')],
  ['/update.json', join(releases, 'update.json')],
  ['/mac.json', join(releases, 'mac.json')],
]);
for (const name of ['codex', 'opencode', 'antigravity', 'codebuddy']) {
  files.set(`/${name}.svg`, join(assets, 'icons', `${name}.svg`));
}
const types = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'text/javascript; charset=utf-8',
  '.json': 'application/json',
  '.webp': 'image/webp',
  '.svg': 'image/svg+xml',
  '.zip': 'application/zip',
  '.exe': 'application/vnd.microsoft.portable-executable',
  '.dmg': 'application/x-apple-diskimage',
};
const lan = new BlockList();
lan.addAddress('127.0.0.1');
lan.addSubnet('10.0.0.0', 8);
lan.addSubnet('172.16.0.0', 12);
lan.addSubnet('192.168.0.0', 16);

createServer(async (req, res) => {
  let handle;
  try {
    const rawRemote = req.socket?.remoteAddress ?? '';
    const remote = rawRemote.startsWith('::ffff:') ? rawRemote.slice(7) : rawRemote;
    if (!isIPv4(remote) || !lan.check(remote)) return res.writeHead(403).end();
    if (!['GET', 'HEAD'].includes(req.method)) {
      return res.writeHead(405, { Allow: 'GET, HEAD' }).end();
    }
    const path = (req.url ?? '/').split('?')[0];
    const archive = /^\/yi-code-[a-f0-9]{64}\.zip$/.test(path);
    const installer = /^\/yi-code-Setup-\d+\.\d+\.\d+\.exe$/.test(path) ||
      /^\/yi-code-\d+\.\d+\.\d+-macos-intel\.dmg$/.test(path);
    const file = archive || installer ? join(releases, path.slice(1)) : files.get(path);
    if (!file) return res.writeHead(404).end();

    handle = await open(file);
    const { size } = await handle.stat();
    res.setHeader('Content-Type', types[extname(file)]);
    res.setHeader('Content-Length', size);
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Content-Security-Policy', "default-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'none'");
    res.setHeader('Cache-Control', path.endsWith('.json') ? 'no-store' : 'no-cache');
    if (archive) {
      res.setHeader('Content-Disposition', 'attachment; filename="yi-code-windows-x64.zip"');
    } else if (installer) {
      res.setHeader('Content-Disposition', `attachment; filename="${path.slice(1)}"`);
    }
    if (req.method === 'HEAD') return res.end();
    await pipeline(handle.createReadStream({ autoClose: false }), res);
  } catch (error) {
    if (!res.headersSent) res.writeHead(error?.code === 'ENOENT' ? 404 : 500).end();
    else res.destroy();
  } finally {
    await handle?.close().catch(() => {});
  }
}).listen(8080, '0.0.0.0');
