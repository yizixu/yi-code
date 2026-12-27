import { randomBytes, timingSafeEqual } from 'node:crypto';
import { readFile } from 'node:fs/promises';
import { STATUS_CODES, createServer as createHttpServer } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import { isIP } from 'node:net';
import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseArgs } from 'node:util';
import { createYiClient, GatewayError, sessionIdPattern, validateScope } from './yi.mjs';
import { createSubscriptions } from './sync.mjs';

const bodyLimit = 64 * 1024;
const directoryRoute = '/v1/workspaces';
const workspaceRoute = /^\/v1\/workspaces\/([\w-]+)(\/archived|\/sessions(?:\/([^/]+)(?:\/(messages|tasks|archive|config|read))?)?)?$/u;
const responseHeaders = {
  'Access-Control-Allow-Origin': '*',
  'Cache-Control': 'no-store',
  'Content-Type': 'application/json; charset=utf-8',
  'X-Content-Type-Options': 'nosniff',
};

function sendJson(response, status, payload) {
  response.writeHead(status, responseHeaders);
  response.end(JSON.stringify(payload));
}

function authorized(request, token, pairing) {
  const headers = request.headersDistinct.authorization;
  if (headers?.length !== 1) return false;
  const match = /^Bearer ([A-Za-z0-9_-]{43})$/i.exec(headers[0]);
  if (!match) return false;
  return token ? timingSafeEqual(Buffer.from(match[1]), token) : pairing.accepts(match[1]);
}

async function readPayload(request, response) {
  const type = request.headers['content-type']?.split(';', 1)[0].trim().toLowerCase();
  if (type !== 'application/json') throw new GatewayError(415, '请求须使用 application/json');
  if (request.headers.expect) {
    if (request.headers.expect.toLowerCase() !== '100-continue') {
      throw new GatewayError(417, '不支持该 Expect 请求头');
    }
    response.writeContinue();
  }

  const chunks = [];
  let size = 0;
  for await (const chunk of request.iterator({ destroyOnReturn: false })) {
    size += chunk.length;
    if (size > bodyLimit) throw new GatewayError(413, '请求体超过 64 KiB');
    chunks.push(chunk);
  }

  try {
    return JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(Buffer.concat(chunks, size)));
  } catch {
    throw new GatewayError(400, '请求体必须是有效的 UTF-8 JSON');
  }
}

async function readText(request, response) {
  const payload = await readPayload(request, response);
  if (typeof payload?.text !== 'string' || !payload.text.trim() || !payload.text.isWellFormed() ||
      Object.keys(payload).length !== 1) {
    throw new GatewayError(400, '请求体须只包含非空的 text 字符串');
  }
  return payload.text;
}

export function createGateway({ client, token, pairing, tls }) {
  const subscriptions = createSubscriptions(client);
  const tokenBytes = token ? Buffer.from(token) : null;
  if (!tokenBytes && !pairing) throw new Error('网关缺少访问控制');
  async function handle(request, response) {
    try {
      const preflight = request.method === 'OPTIONS';
      const exchange = pairing && request.url === '/v1/pair';
      if (!preflight && !exchange && !authorized(request, tokenBytes, pairing)) {
        response.setHeader('WWW-Authenticate', 'Bearer');
        throw new GatewayError(401, '缺少有效的访问令牌');
      }

      const directory = request.url === directoryRoute;
      const providers = request.url === '/v1/providers';
      const [, workspace, path, session, resource] = workspaceRoute.exec(request.url) ?? [];
      if (!exchange && !directory && !providers && !workspace) throw new GatewayError(404, '找不到接口');
      if (session && !sessionIdPattern.test(session)) throw new GatewayError(404, '找不到指定会话');
      const method = preflight ? request.headers['access-control-request-method'] : request.method;
      const allowed = resource === 'tasks' || resource === 'config' ? ['GET', 'POST'] :
        exchange || resource === 'messages' || resource === 'archive' || resource === 'read' || path === '/sessions' ? ['POST'] : ['GET'];
      const length = Number(request.headers['content-length'] ?? 0);
      if (length > bodyLimit) throw new GatewayError(413, '请求体超过 64 KiB');
      if ((preflight || !allowed.includes('POST') || method === 'GET') && (length > 0 || request.headers['transfer-encoding'])) {
        throw new GatewayError(400, '此请求不接受请求体');
      }
      if ((preflight || method === 'GET') && request.headers.expect) {
        throw new GatewayError(417, '此请求不支持 Expect 请求头');
      }

      if (preflight) {
        if (!allowed.includes(method)) {
          throw new GatewayError(405, '接口不支持预检指定的方法');
        }
        const headers = {
          'Access-Control-Allow-Methods': method,
          'Access-Control-Allow-Headers': 'Authorization, Content-Type, X-Yi-Sync',
          'Access-Control-Max-Age': '600',
        };
        if (request.headers['access-control-request-private-network'] === 'true') {
          headers['Access-Control-Allow-Private-Network'] = 'true';
        }
        response.writeHead(204, { ...responseHeaders, ...headers });
        response.end();
        return;
      }

      if (!allowed.includes(method)) {
        response.setHeader('Allow', [...allowed, 'OPTIONS'].join(', '));
        throw new GatewayError(405, '接口不支持该请求方法');
      }
      if (exchange) {
        const payload = await readPayload(request, response);
        if (typeof payload?.code !== 'string' || Object.keys(payload).length !== 1) {
          throw new GatewayError(400, '请扫描工作台配对二维码');
        }
        sendJson(response, 200, { token: pairing.redeem(payload.code) });
      } else if (providers) {
        sendJson(response, 200, await client.providers());
      } else if (method === 'GET' && request.headers['x-yi-sync'] !== undefined) {
        const page = { workspace, session, resource, archived: path === '/archived' };
        const data = await subscriptions.read(request.url, page, request.headers['x-yi-sync'], response);
        if (response.destroyed) return;
        if (!authorized(request, tokenBytes, pairing)) throw new GatewayError(401, '访问授权已失效');
        if (data) sendJson(response, 200, data);
        else response.writeHead(204, responseHeaders).end();
      } else if (directory) {
        sendJson(response, 200, await client.listWorkspaces());
      } else if (resource === 'archive') {
        const payload = await readPayload(request, response);
        sendJson(response, 200, await client.setArchived(workspace, session, payload));
      } else if (resource === 'read') {
        const payload = await readPayload(request, response);
        if (!payload || typeof payload !== 'object' || Array.isArray(payload) || Object.keys(payload).length !== 0) {
          throw new GatewayError(400, '已读请求体须为空对象');
        }
        sendJson(response, 200, await client.markRead(workspace, session));
      } else if (resource === 'config') {
        const result = method === 'GET' ? await client.config(workspace, session)
          : await client.changeConfig(workspace, session, await readPayload(request, response));
        sendJson(response, 200, result);
      } else if (resource === 'tasks') {
        const result = method === 'GET' ? await client.tasks(workspace, session)
          : await client.control(workspace, session, await readPayload(request, response));
        sendJson(response, 200, result);
      } else if (method === 'GET') {
        const result = session ? await client.getSession(workspace, session) : await client.getWorkspace(workspace, path === '/archived');
        sendJson(response, 200, result);
      } else if (session) {
        const text = await readText(request, response);
        sendJson(response, 200, await client.sendMessage(workspace, session, text));
      } else {
        const payload = await readPayload(request, response);
        sendJson(response, 201, await client.newSession(workspace, payload));
      }
    } catch (error) {
      if (response.destroyed) return;
      const failure = error instanceof GatewayError ? error : new GatewayError(500, '网关未能完成请求');
      response.setHeader('Connection', 'close');
      sendJson(response, failure.status, { error: failure.message });
    }
  }

  const options = { headersTimeout: 10_000, requestTimeout: 15_000, connectionsCheckingInterval: 1000 };
  const server = tls ? createHttpsServer({ ...options, ...tls }, handle) : createHttpServer(options, handle);
  server.on('close', () => subscriptions.close());
  server.on('checkContinue', handle);
  server.on('checkExpectation', handle);
  server.on('clientError', (error, socket) => {
    if (!socket.writable || error.code === 'ECONNRESET') {
      socket.destroy();
      return;
    }
    const [status, message] = error.code === 'ERR_HTTP_REQUEST_TIMEOUT' ? [408, '读取请求超时'] :
      error.code === 'HPE_HEADER_OVERFLOW' ? [431, '请求头过大'] : [400, '无效的 HTTP 请求'];
    const body = JSON.stringify({ error: message });
    const headers = Object.entries(responseHeaders).map(([name, value]) => `${name}: ${value}`);
    socket.end([
      `HTTP/1.1 ${status} ${STATUS_CODES[status]}`,
      ...headers, 'Connection: close', `Content-Length: ${Buffer.byteLength(body)}`, '', body,
    ].join('\r\n'));
  });
  return server;
}

export function parseOptions(args) {
  let values;
  try {
    ({ values } = parseArgs({ args, options: {
      workspace: { type: 'string' },
      'all-workspaces': { type: 'boolean' },
      yi: { type: 'string' },
      host: { type: 'string', default: '127.0.0.1' },
      port: { type: 'string', default: '8787' },
      cert: { type: 'string' },
      key: { type: 'string' },
      help: { type: 'boolean', short: 'h' },
    } }));
  } catch {
    throw new GatewayError(400, '启动参数无效，使用 --help 查看用法');
  }
  if (values.help) return { help: true };
  validateScope(values);
  const { yi, port: portText, cert, key } = values;
  const host = values.host.toLowerCase() === 'localhost' ? '127.0.0.1' : values.host;
  if (!yi?.trim() || !host.trim()) {
    throw new GatewayError(400, '请指定有效的 --yi 和监听地址');
  }
  const port = Number(portText);
  if (!/^\d{1,5}$/u.test(portText) || port < 1 || port > 65_535) {
    throw new GatewayError(400, '--port 须为 1 到 65535 之间的整数');
  }
  const loopback = host === '::1' || (isIP(host) === 4 && host.startsWith('127.'));
  if (!loopback || cert !== undefined || key !== undefined) {
    if (!cert?.trim() || !key?.trim()) {
      throw new GatewayError(400, '启用 HTTPS 须同时指定 --cert 和 --key，非回环地址必须使用 HTTPS');
    }
  }
  return { ...values, yi: resolve(yi), host, port };
}

async function main() {
  const options = parseOptions(process.argv.slice(2));
  if (options.help) {
    console.log('用法：node server.mjs (--all-workspaces | --workspace ID) --yi 路径 [--host 地址] [--port 端口] [--cert PEM --key PEM]');
    return;
  }
  const { host, port, cert, key } = options;
  let tls;
  if (cert) {
    try {
      const [certificate, privateKey] = await Promise.all([readFile(cert), readFile(key)]);
      tls = { cert: certificate, key: privateKey };
    } catch {
      throw new GatewayError(400, '无法读取 HTTPS 证书或私钥');
    }
  }

  const client = createYiClient(options);
  const token = randomBytes(32).toString('base64url');
  let server;
  try {
    server = createGateway({ client, token, tls });
  } catch {
    throw new GatewayError(400, '无法加载 HTTPS 证书和私钥');
  }
  await client.listWorkspaces();
  await new Promise((resolveListen, rejectListen) => {
    server.once('error', rejectListen);
    server.listen(port, host, resolveListen);
  });
  const address = isIP(host) === 6 ? `[${host}]` : host;
  console.log(`yi-code 移动端网关监听 ${cert ? 'https' : 'http'}://${address}:${port}`);
  console.log(`访问令牌 ${token}`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error) => {
    const message = error instanceof GatewayError ? error.message : '无法监听指定地址和端口';
    console.error(`启动失败：${message}`);
    process.exitCode = 1;
  });
}
