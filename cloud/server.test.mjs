import assert from 'node:assert/strict';
import { createHash, randomBytes } from 'node:crypto';
import { on, once } from 'node:events';
import { mkdtempDisposable, writeFile } from 'node:fs/promises';
import { connect as connectTcp } from 'node:net';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { test } from 'node:test';
import { brotliCompressSync } from 'node:zlib';
import { WebSocket } from 'ws';
import { createRelay } from './server.mjs';

const relayToken = randomBytes(32).toString('base64url');
const tokenSha256 = createHash('sha256').update(relayToken).digest('hex');
const authorization = 'Bearer ' + relayToken;
const desktop = '-_Ab' + 'a'.repeat(39);
const laptop = 'b'.repeat(43);
const unknownChannel = '01234567-1234-4234-8234-0123456789ab';
const maxPayload = 65_535;

async function setup(t, options) {
  const dir = await mkdtempDisposable(join(tmpdir(), 'yi-relay-'));
  t.after(() => dir.remove());
  const server = createRelay({ tokenSha256, publicDir: dir.path, ...options });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const base = '127.0.0.1:' + server.address().port;
  const sockets = new Set();
  t.after(() => {
    for (const socket of sockets) socket.terminate();
    server.close();
    server.closeAllConnections();
    return once(server, 'close');
  });
  function dial(path, options) {
    const headers = /^(host|channel)\//.test(path) ? { authorization } : {};
    const route = path.startsWith('/') ? path : '/v2/' + path;
    const ws = new WebSocket('ws://' + base + route, { headers, ...options });
    sockets.add(ws);
    ws.once('close', () => sockets.delete(ws));
    return ws;
  }
  async function connect(path, options) {
    const ws = dial(path, options);
    await once(ws, 'open');
    return ws;
  }
  async function pair(host, device, options) {
    const invitation = once(host, 'message');
    const client = dial('client/' + device, options);
    const ready = once(client, 'open');
    const [message, binary] = await invitation;
    assert.equal(binary, false);
    assert.match(message.toString(), /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
    assert.equal(client.readyState, WebSocket.CONNECTING);
    const channel = await connect('channel/' + message);
    await ready;
    return { client, channel, id: message.toString() };
  }
  return { base, dial, connect, pair };
}

test('启动时拒绝缺失或格式错误的中继令牌摘要', () => {
  for (const invalid of [null, '', relayToken, 'A'.repeat(64), 'z'.repeat(64), tokenSha256.slice(1), tokenSha256 + ' ']) {
    assert.throws(() => createRelay({ tokenSha256: invalid }), /YI_RELAY_TOKEN_SHA256/);
  }
});

test('主机和通道校验部署令牌，客户端拒绝 Authorization', async (t) => {
  const { connect } = await setup(t);
  for (const path of ['host/' + desktop, 'channel/' + unknownChannel]) {
    await assert.rejects(connect(path, { headers: {} }), /401/);
    for (const invalid of [relayToken, 'Bearer ' + laptop, 'Bearer ' + tokenSha256, authorization + 'x', [authorization, authorization]]) {
      await assert.rejects(connect(path, { headers: { authorization: invalid } }), /401/);
    }
    await assert.rejects(connect(path, { origin: 'https://yi-code.invalid' }), /403/);
  }
  await assert.rejects(connect('client/' + desktop, { headers: { authorization } }), /403/);
  await connect('host/' + desktop);
  await assert.rejects(connect('channel/' + unknownChannel), /404/);
});

test('客户端等待主机接入，独立通道双向保序，慢端恢复后保留消息边界', async (t) => {
  const { connect, pair } = await setup(t);
  const host = await connect('host/' + desktop);
  const first = await pair(host, desktop);
  const second = await pair(host, desktop);
  assert.notEqual(first.id, second.id);
  await assert.rejects(connect('channel/' + first.id), /404/);

  const frames = on(first.channel, 'message');
  first.channel.pause();
  for (let i = 0; i < 96; i++) first.client.send(Buffer.alloc(maxPayload, i));
  const reply = once(second.client, 'message');
  second.channel.send(Buffer.from([0, 255, 3]));
  assert.deepEqual(await reply, [Buffer.from([0, 255, 3]), true]);
  first.channel.resume();
  for (let i = 0; i < 96; i++) {
    assert.deepEqual((await frames.next()).value, [Buffer.alloc(maxPayload, i), true]);
  }
  await frames.return();
  const closed = once(first.channel, 'close');
  first.client.close();
  await closed;
  const stillOpen = once(second.channel, 'message');
  second.client.send(Buffer.from('独立订阅'));
  assert.deepEqual(await stillOpen, [Buffer.from('独立订阅'), true]);
});

test('只接受 v2 的三种 WebSocket 路由及指定的主机公钥和通道格式', async (t) => {
  const { base, connect } = await setup(t);
  for (const path of [
    '/v1/host/' + desktop, '/v1/channel/' + unknownChannel, '/v1/client/' + desktop,
    'mobile/' + desktop, 'host/', 'host/' + desktop.slice(1), 'host/' + desktop + '.',
    'host/.' + desktop.slice(1), 'host/' + desktop + '?key=value', 'client/' + desktop + 'a',
    'channel/' + unknownChannel.replaceAll('-', ''), 'channel/' + unknownChannel.toUpperCase(),
  ]) {
    await assert.rejects(connect(path), /404/);
  }
  for (const path of ['/v1/pair', '/v1/providers', '/v1/workspaces/desk', '/v2/host/' + desktop]) {
    assert.equal((await fetch('http://' + base + path)).status, 404);
  }
  const post = await fetch('http://' + base + '/v1/pair', { method: 'POST', body: '{}' });
  assert.equal(post.status, 405);
  assert.equal(await post.text(), '');
  await connect('host/' + desktop);
  await assert.rejects(connect('host/' + desktop), /409/);
  await assert.rejects(connect('client/' + laptop), /503/);
});

test('客户端允许 HTTPS 同源、Caddy 转发的自托管域名、鸿蒙内置源和原生连接', async (t) => {
  const { base, connect, pair } = await setup(t);
  const host = await connect('host/' + desktop);
  for (const options of [
    {},
    { origin: 'https://' + base },
    { origin: 'https://yi-code.invalid' },
    { origin: 'https://relay.example.test:9443', headers: {
      host: 'relay:8080', 'x-forwarded-host': 'relay.example.test:9443', 'x-forwarded-proto': 'https',
    } },
    { origin: 'https://[2001:db8::1]', headers: { host: '[2001:db8::1]:443' } },
  ]) {
    const { client, channel } = await pair(host, desktop, options);
    const closed = Promise.all([once(client, 'close'), once(channel, 'close')]);
    client.close();
    await closed;
  }
  const notified = t.mock.fn();
  host.on('message', notified);
  for (const options of [
    { origin: 'http://' + base },
    { origin: 'https://' + base + '/' },
    { origin: 'null' },
    { origin: 'https://yi-code.invalid.example.test' },
    { origin: 'https://yi-code.invalid:8443' },
    { origin: 'https://relay.example.test', headers: { 'x-forwarded-host': 'relay.example.test:9443' } },
    { origin: 'https://relay.example.test', headers: { 'x-forwarded-host': 'relay.example.test, another.example.test' } },
    { origin: 'https://relay.example.test', headers: { 'x-forwarded-host': 'relay.example.test/' } },
    { origin: 'https://' + base, headers: { 'x-forwarded-host': 'different.example.test' } },
    { origin: 'https://' + base, headers: { 'x-forwarded-proto': 'http' } },
    { headers: { origin: ['https://' + base, 'https://' + base] } },
  ]) {
    await assert.rejects(connect('client/' + desktop, options), /403/);
  }
  assert.equal(notified.mock.callCount(), 0);
});

test('控制连接断开会清理待配对和已配对连接，并允许主机重新上线', async (t) => {
  const { connect, pair } = await setup(t);
  const host = await connect('host/' + desktop);
  const { client, channel } = await pair(host, desktop);
  const invitation = once(host, 'message');
  const rejected = assert.rejects(connect('client/' + desktop), /503/);
  const [id] = await invitation;
  const closed = Promise.all([once(client, 'close'), once(channel, 'close'), rejected]);
  host.terminate();
  await closed;
  await assert.rejects(connect('channel/' + id), /404/);
  await assert.rejects(connect('client/' + desktop), /503/);
  await connect('host/' + desktop);
});

test('超时或取消配对后无法再使用原通道', async (t) => {
  const { connect, dial } = await setup(t, { pairTimeout: 300 });
  const host = await connect('host/' + desktop);
  const invitation = once(host, 'message');
  const timeout = assert.rejects(connect('client/' + desktop), /504/);
  const [expired] = await invitation;
  await timeout;
  await assert.rejects(connect('channel/' + expired), /404/);

  const next = once(host, 'message');
  const client = dial('client/' + desktop);
  const [cancelled] = await next;
  const error = once(client, 'error');
  client.terminate();
  await error;
  await assert.rejects(connect('channel/' + cancelled), /404/);
});

test('配对前发送数据会断开客户端并释放通道 UUID', async (t) => {
  const { base, connect } = await setup(t);
  const host = await connect('host/' + desktop);
  const socket = connectTcp(Number(base.split(':')[1]), '127.0.0.1');
  t.after(() => socket.destroy());
  await once(socket, 'connect');
  const invitation = once(host, 'message');
  socket.write([
    'GET /v2/client/' + desktop + ' HTTP/1.1', 'Host: ' + base, 'Upgrade: websocket',
    'Connection: Upgrade', 'Sec-WebSocket-Version: 13', 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==',
    '', '',
  ].join('\r\n'));
  const [id] = await invitation;
  const closed = once(socket, 'close');
  socket.write(Buffer.from([0x82, 0x80, 0, 0, 0, 0]));
  await closed;
  await assert.rejects(connect('channel/' + id), /404/);
});

test('未配对请求受单主机和全局上限约束，通道配对后释放名额', async (t) => {
  const { connect, dial } = await setup(t);
  const hosts = [];
  for (let i = 0; i < 9; i++) {
    const id = 'a'.repeat(42) + i;
    hosts.push({ id, ws: await connect('host/' + id) });
  }
  let firstClient;
  let firstChannel;
  for (const host of hosts.slice(0, 8)) {
    for (let i = 0; i < 32; i++) {
      const invitation = once(host.ws, 'message');
      const client = dial('client/' + host.id);
      client.on('error', () => {});
      const [id] = await invitation;
      if (!firstClient) {
        firstClient = client;
        firstChannel = id;
      }
    }
    await assert.rejects(connect('client/' + host.id), /503/);
  }
  const ninth = hosts[8];
  await assert.rejects(connect('client/' + ninth.id), /503/);
  const paired = once(firstClient, 'open');
  await connect('channel/' + firstChannel);
  await paired;
  const invited = once(ninth.ws, 'message');
  const client = dial('client/' + ninth.id);
  const ready = once(client, 'open');
  const [id] = await invited;
  await connect('channel/' + id);
  await ready;
});

test('拒绝文本及超过 65535 字节的二进制消息，并释放另一端', async (t) => {
  const { connect, pair } = await setup(t);
  const host = await connect('host/' + desktop);
  for (const [payload, code] of [['文本', 1003], [Buffer.alloc(maxPayload + 1), 1009]]) {
    const { client, channel } = await pair(host, desktop);
    const closed = Promise.all([once(channel, 'close'), once(client, 'close')]);
    channel.send(payload);
    const [[status]] = await closed;
    assert.equal(status, code);
  }
  const { client, channel } = await pair(host, desktop);
  const closed = Promise.all([once(client, 'close'), once(channel, 'close')]);
  const forwarded = t.mock.fn();
  channel.on('message', forwarded);
  client.send(Buffer.alloc(maxPayload), { fin: false });
  client.send(Buffer.alloc(1), { fin: true });
  const [[status]] = await closed;
  assert.equal(status, 1009);
  assert.equal(forwarded.mock.callCount(), 0);
});

test('心跳清理无回应的控制连接，正常设备保持在线', async (t) => {
  const { connect } = await setup(t, { pingInterval: 100 });
  const alive = await connect('host/' + desktop);
  const sleeping = await connect('host/' + laptop, { autoPong: false });
  await once(sleeping, 'close');
  await assert.rejects(connect('client/' + laptop), /503/);
  assert.equal(alive.readyState, WebSocket.OPEN);
});

test('持续上传时以数据帧续期，停止传输且缺少 pong 时回收通道', async (t) => {
  const { connect, pair } = await setup(t, { pingInterval: 100 });
  const host = await connect('host/' + desktop);
  const { client, channel } = await pair(host, desktop, { autoPong: false });
  for (let i = 0; i < 5; i++) {
    await once(client, 'ping');
    const received = once(channel, 'message');
    client.send(Buffer.from([i]));
    assert.deepEqual(await received, [Buffer.from([i]), true]);
  }
  await Promise.all([once(channel, 'close'), once(client, 'close')]);
  assert.equal(host.readyState, WebSocket.OPEN);
});

test('静态根目录提供手机首页和正确的 WASM 类型', async (t) => {
  const dir = await mkdtempDisposable(join(tmpdir(), 'yi-cloud-web-'));
  t.after(() => dir.remove());
  await writeFile(join(dir.path, 'index.html'), '<title>Yi</title>');
  const bytes = Buffer.from([0, 97, 115, 109]);
  await writeFile(join(dir.path, 'app.wasm'), bytes);
  await writeFile(join(dir.path, 'app.wasm.br'), brotliCompressSync(bytes));
  const { base } = await setup(t, { publicDir: dir.path });
  const page = await fetch('http://' + base + '/');
  assert.equal(await page.text(), '<title>Yi</title>');
  const head = await fetch('http://' + base + '/', { method: 'HEAD' });
  assert.equal(head.status, 200);
  assert.equal(await head.text(), '');
  const wasm = await fetch('http://' + base + '/app.wasm', { headers: { 'Accept-Encoding': 'br' } });
  assert.equal(wasm.headers.get('content-type'), 'application/wasm');
  assert.equal(wasm.headers.get('content-encoding'), 'br');
  assert.deepEqual(Buffer.from(await wasm.arrayBuffer()), bytes);
  assert.equal((await fetch('http://' + base + '/server.mjs')).status, 404);
});
