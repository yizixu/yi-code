import { createHash, randomUUID, timingSafeEqual } from 'node:crypto';
import { existsSync } from 'node:fs';
import { createServer, STATUS_CODES } from 'node:http';
import { join } from 'node:path';
import sirv from 'sirv';
import { WebSocket, WebSocketServer } from 'ws';

const hostRoute = /^\/v2\/(host|client)\/([A-Za-z0-9_-]{43})$/;
const channelRoute = /^\/v2\/(channel)\/([a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12})$/;
const maxPayload = 65_535;
const maxPendingPerHost = 32;
const maxPending = 256;

function authorized(request, expectedDigest) {
  const headers = request.headersDistinct.authorization;
  if (headers?.length !== 1) return false;
  const token = /^Bearer ([A-Za-z0-9_-]{43})$/i.exec(headers[0])?.[1];
  if (!token) return false;
  const digest = createHash('sha256').update(token, 'utf8').digest();
  return timingSafeEqual(digest, expectedDigest);
}

function clientOriginAllowed(headers) {
  if (!headers.origin) return true;
  if (headers.origin.length !== 1) return false;
  const [origin] = headers.origin;
  const proto = headers['x-forwarded-proto'];
  if (proto && (proto.length !== 1 || proto[0] !== 'https')) return false;
  if (origin === 'https://yi-code.invalid') return true;

  // TLS 由反向代理终止。Caddy 改写 Host 时仍会转发外部主机名和端口。
  const authority = headers['x-forwarded-host'] ?? headers.host;
  if (authority?.length !== 1 || /[\s,/@\\?#]/.test(authority[0])) return false;
  return origin === URL.parse('https://' + authority[0])?.origin;
}

function reject(socket, status) {
  if (!socket.writable) return socket.destroy();
  socket.end(
    `HTTP/1.1 ${status} ${STATUS_CODES[status]}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`,
    () => socket.destroy(),
  );
}

function forward(source, destination) {
  let sending = 0;
  source.on('message', (data, binary) => {
    if (source.readyState !== WebSocket.OPEN) return;
    if (!binary) return source.close(1003);
    if (destination.readyState !== WebSocket.OPEN) return source.close();
    // 同一次 TCP 读取可能包含多个帧，全部写出后才继续读下一批。
    source.pause();
    sending++;
    destination.send(data, (error) => {
      if (error) return source.terminate();
      if (--sending === 0) source.resume();
    });
  });
  source.once('close', () => destination.close());
}

export function createRelay({
  tokenSha256 = process.env.YI_RELAY_TOKEN_SHA256,
  publicDir = join(import.meta.dirname, 'public'), pairTimeout = 15_000, pingInterval = 25_000,
} = {}) {
  if (typeof tokenSha256 !== 'string' || !/^[a-f0-9]{64}$/.test(tokenSha256)) {
    throw new Error('YI_RELAY_TOKEN_SHA256 必须为中继令牌的 SHA-256 摘要，使用 64 位小写十六进制字符');
  }
  const expectedDigest = Buffer.from(tokenSha256, 'hex');
  if (!existsSync(publicDir)) {
    throw new Error('请将 Web 构建产物放入 cloud/public/，仅运行中继时可创建空目录');
  }
  const files = sirv(publicDir, { brotli: true, gzip: true, etag: true });
  const server = createServer({ headersTimeout: 10_000, requestTimeout: 15_000 }, (request, response) => {
    if (request.method !== 'GET' && request.method !== 'HEAD') return response.writeHead(405).end();
    files(request, response, () => response.writeHead(404).end());
  });
  const sockets = new WebSocketServer({ noServer: true, maxPayload, closeTimeout: 2000 });
  const hosts = new Map();
  const pending = new Map();

  function upgrade(request, socket, head, role, connected) {
    sockets.handleUpgrade(request, socket, head, (ws) => {
      ws.on('error', () => ws.close());
      // 批量上传时发送方可能等到写完才读 ping。数据帧也能确认连接存活，
      // 数据通道允许一次完整的 65 秒引擎请求，控制通道及时释放离线设备名。
      const limit = role === 'host' ? 1 : 3;
      let missed = 0;
      const heartbeat = setInterval(() => {
        if (ws.readyState !== WebSocket.OPEN) return;
        if (missed >= limit) return ws.terminate();
        missed++;
        ws.ping();
      }, pingInterval).unref();
      const active = () => { missed = 0; };
      ws.on('pong', active);
      ws.on('message', active);
      ws.once('close', () => clearInterval(heartbeat));
      connected(ws);
    });
  }

  function register(id, ws) {
    const links = new Set();
    hosts.set(id, { ws, links, pendingCount: 0 });
    ws.on('message', () => ws.close(1003));
    ws.once('close', () => {
      hosts.delete(id);
      for (const disconnect of links) disconnect();
    });
  }

  function invite(hostId, socket, ready) {
    const host = hosts.get(hostId);
    if (host?.ws.readyState !== WebSocket.OPEN) return reject(socket, 503);
    if (pending.size >= maxPending || host.pendingCount >= maxPendingPerHost || host.ws.bufferedAmount >= maxPayload) {
      return reject(socket, 503);
    }
    const id = randomUUID();
    const timer = setTimeout(() => cancel(504), pairTimeout);
    const offline = () => cancel(503);

    function release() {
      clearTimeout(timer);
      pending.delete(id);
      host.pendingCount--;
      host.links.delete(offline);
      socket.off('close', release);
    }

    function cancel(status) {
      release();
      reject(socket, status);
    }

    socket.once('close', release);
    host.pendingCount++;
    host.links.add(offline);
    pending.set(id, (channel) => {
      release();
      const disconnect = () => channel.terminate();
      host.links.add(disconnect);
      channel.once('close', () => host.links.delete(disconnect));
      ready(channel);
    });
    host.ws.send(id, (error) => {
      if (error) host.ws.terminate();
    });
  }

  server.on('upgrade', (request, socket, head) => {
    const abandon = () => socket.destroy();
    socket.on('error', abandon);
    const { headers, headersDistinct, method, url } = request;
    if (method !== 'GET' || headers.upgrade?.toLowerCase() !== 'websocket' ||
        headers['sec-websocket-version'] !== '13' ||
        !/^[A-Za-z0-9+/]{22}==$/.test(headers['sec-websocket-key'] ?? '') || head.length) {
      return reject(socket, 400);
    }
    const [, role, id] = hostRoute.exec(url) ?? channelRoute.exec(url) ?? [];
    if (!role) return reject(socket, 404);
    if (role === 'client') {
      if (headersDistinct.authorization || !clientOriginAllowed(headersDistinct)) return reject(socket, 403);
    } else {
      if (headersDistinct.origin) return reject(socket, 403);
      if (!authorized(request, expectedDigest)) return reject(socket, 401);
    }
    // 校验和配对完成后才返回 101。提前发送的数据一律丢弃并断开连接。
    socket.once('end', abandon);
    socket.once('data', abandon);
    function accept(connected) {
      socket.off('data', abandon);
      socket.off('end', abandon);
      upgrade(request, socket, head, role, connected);
    }
    if (role === 'host') {
      if (hosts.has(id)) return reject(socket, 409);
      return accept((ws) => register(id, ws));
    }
    if (role === 'channel') {
      const pair = pending.get(id);
      if (!pair) return reject(socket, 404);
      return accept(pair);
    }
    invite(id, socket, (channel) => {
      let paired = false;
      accept((client) => {
        paired = true;
        forward(client, channel);
        forward(channel, client);
      });
      if (!paired) channel.terminate();
    });
  });
  return server;
}

if (import.meta.main) createRelay().listen(Number(process.env.PORT ?? 8080), '0.0.0.0');
