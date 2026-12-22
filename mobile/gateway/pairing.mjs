import { createHash, randomBytes, timingSafeEqual } from 'node:crypto';
import { readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { createServer } from 'node:http';
import QRCode from 'qrcode';
import { GatewayError } from './yi.mjs';

const secret = () => randomBytes(32).toString('base64url');
const codeLifetime = 120_000;
const accessLifetime = 8 * 60 * 60 * 1000;

const digest = token => createHash('sha256').update(token).digest('hex');

function readDevices(file, origin, workspace, time) {
  try {
    const saved = JSON.parse(readFileSync(file, 'utf8'));
    if (saved?.origin !== origin || saved?.workspace !== workspace || !Array.isArray(saved.devices)) return new Map();
    return new Map(saved.devices.filter(entry => Array.isArray(entry) && entry.length === 2 &&
      typeof entry[0] === 'string' && /^[a-f0-9]{64}$/.test(entry[0]) &&
      Number.isSafeInteger(entry[1]) && entry[1] > time && entry[1] <= time + accessLifetime));
  } catch (error) {
    if (error.code === 'ENOENT' || error instanceof SyntaxError) return new Map();
    throw error;
  }
}

export function createPairing({ file, origin, workspace = null, now = Date.now } = {}) {
  let pending;
  let devices = file ? readDevices(file, origin, workspace, now()) : new Map();

  function commit(next) {
    if (file) {
      const temp = `${file}.${process.pid}.tmp`;
      try {
        const data = JSON.stringify({ origin, workspace, devices: [...next] });
        writeFileSync(temp, data, { mode: 0o600, flush: true });
        renameSync(temp, file);
      } catch (error) {
        rmSync(temp, { force: true });
        throw error;
      }
    }
    devices = next;
  }

  function expire() {
    const time = now();
    if (pending && pending.expires <= time) pending = undefined;
    for (const [token, expires] of devices) {
      if (expires <= time) devices.delete(token);
    }
  }

  function issueToken() {
    expire();
    const token = secret();
    commit(new Map(devices).set(digest(token), now() + accessLifetime));
    return token;
  }

  return {
    generate() {
      pending = { code: secret(), expires: now() + codeLifetime };
      return pending;
    },
    redeem(code) {
      expire();
      if (!pending || !/^[A-Za-z0-9_-]{43}$/.test(code) ||
          !timingSafeEqual(Buffer.from(code), Buffer.from(pending.code))) {
        throw new GatewayError(401, '配对码无效、已使用或已过期，请在电脑上刷新二维码。');
      }
      // 校验和消费之间保持同步，两个同时到达的请求只能成功一次。
      pending = undefined;
      return issueToken();
    },
    issueToken,
    accepts(token) {
      expire();
      return devices.has(digest(token));
    },
    status() {
      expire();
      return { expires: pending?.expires ?? 0, active: devices.size };
    },
    revoke() {
      commit(new Map());
      pending = undefined;
    },
  };
}

// 这个监听器只绑定本机，SSH 只转发另一个业务端口。
export function createPairingPage(pairing, origin, workspace, online = () => true) {
  const html = readFileSync(new URL('./pairing.html', import.meta.url));
  return createServer(async (req, res) => {
    const host = `127.0.0.1:${req.socket.localPort}`;
    res.setHeader('Cache-Control', 'no-store');
    res.setHeader('Referrer-Policy', 'no-referrer');
    res.setHeader('X-Content-Type-Options', 'nosniff');
    res.setHeader('Content-Security-Policy', "default-src 'none'; frame-ancestors 'none'; connect-src 'self'; img-src data:; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'");
    if (req.headers.host !== host) return res.writeHead(403).end();
    if (req.method === 'GET' && req.url === '/') {
      return res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8' }).end(html);
    }
    if (req.method !== 'POST' || req.headers.origin !== `http://${host}` || req.headers['x-yi-local'] !== '1') {
      return res.writeHead(403).end();
    }
    const result = { origin, workspace, online: online() };
    try {
      if (req.url === '/generate') {
        const { code, expires } = pairing.generate();
        result.image = await QRCode.toDataURL(`${origin}/#pair=${code}`, { width: 480, margin: 4 });
        result.expires = expires;
      } else if (req.url === '/token') {
        result.token = pairing.issueToken();
      } else if (req.url === '/revoke') {
        pairing.revoke();
      } else if (req.url !== '/status') {
        return res.writeHead(404).end();
      }
    } catch {
      return res.writeHead(500).end();
    }
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ ...pairing.status(), ...result }));
  });
}
