import assert from 'node:assert/strict';
import { once } from 'node:events';
import test from 'node:test';
import { createPairing, createPairingPage } from './pairing.mjs';
import { createGateway } from './server.mjs';

async function listen(t, server) {
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise(resolve => server.close(resolve)));
  return `http://127.0.0.1:${server.address().port}`;
}

test('二维码轮换、到期、并发兑换和访问撤销', async t => {
  let now = Date.now();
  const pairing = createPairing(() => now);
  const client = { listWorkspaces: async () => ({ projects: [] }) };
  const base = await listen(t, createGateway({ client, pairing }));
  const exchange = code => fetch(`${base}/v1/pair`, {
    method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ code }),
  });
  const visit = async token => (await fetch(`${base}/v1/workspaces`, {
    headers: { Authorization: `Bearer ${token}` },
  })).status;
  const old = pairing.generate();
  const next = pairing.generate();
  assert.equal((await exchange(old.code)).status, 401);
  now = next.expires;
  assert.equal((await exchange(next.code)).status, 401);
  const { code } = pairing.generate();
  assert.equal(await visit(code), 401);
  const preflight = await fetch(`${base}/v1/pair`, {
    method: 'OPTIONS', headers: { 'Access-Control-Request-Method': 'POST' },
  });
  assert.equal(preflight.status, 204);
  const attempts = await Promise.all([exchange(code), exchange(code)]);
  assert.deepEqual(attempts.map(res => res.status).sort(), [200, 401]);
  const { token } = await attempts.find(res => res.ok).json();
  assert.equal(await visit(token), 200);
  now += 8 * 3600_000;
  assert.equal(await visit(token), 401);
  const manual = pairing.issueToken();
  assert.equal(await visit(manual), 200);
  const unused = pairing.generate();
  pairing.revoke();
  assert.equal(await visit(manual), 401);
  assert.equal((await exchange(unused.code)).status, 401);
  assert.equal((await fetch(`${base}/generate`, { method: 'POST' })).status, 401);
});

test('电脑端配对操作仅允许本机同源请求', async t => {
  const pairing = createPairing();
  const base = await listen(t, createPairingPage(pairing, 'https://example.com', '测试'));
  const post = (path, origin) => fetch(base + path, {
    method: 'POST', headers: { Origin: origin, 'X-Yi-Local': '1' },
  });
  assert.equal((await post('/token', 'https://example.com')).status, 403);
  assert.equal((await fetch(base + '/token')).status, 403);
  const qr = await post('/generate', base);
  assert.equal(qr.headers.get('cache-control'), 'no-store');
  assert.match((await qr.json()).image, /^data:image\/png;base64,/);
  const { token } = await (await post('/token', base)).json();
  assert.equal(pairing.accepts(token), true);
  await post('/revoke', base);
  assert.deepEqual(pairing.status(), { expires: 0, active: 0 });
});
