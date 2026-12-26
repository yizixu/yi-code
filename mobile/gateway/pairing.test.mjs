import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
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
  const pairing = createPairing({ now: () => now });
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
  now += 30 * 24 * 3600_000;
  assert.equal(await visit(token), 200);
  const manual = pairing.issueToken();
  assert.equal(await visit(manual), 200);
  const unused = pairing.generate();
  pairing.revoke();
  assert.equal(await visit(token), 401);
  assert.equal(await visit(manual), 401);
  assert.equal((await exchange(unused.code)).status, 401);
  assert.equal((await fetch(`${base}/generate`, { method: 'POST' })).status, 401);
});

function authorizationFile(t) {
  const dir = mkdtempSync(join(tmpdir(), 'yi-pairing-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  return join(dir, 'mobile-authorizations.json');
}

test('重启恢复扫码和手动授权，保留授权范围、兼容旧格式并支持撤销', t => {
  let now = Date.now();
  const file = authorizationFile(t);
  const options = { file, origin: 'https://desktop.test', workspace: 'one', now: () => now };
  const first = createPairing(options);
  const token = first.redeem(first.generate().code);
  now += 1000;
  const manual = first.issueToken();
  const { code } = first.generate();
  const saved = readFileSync(file, 'utf8');
  for (const value of [token, manual, code]) assert.ok(!saved.includes(value));
  assert.equal(createPairing({ ...options, workspace: undefined }).accepts(token), false);
  assert.equal(createPairing({ ...options, origin: 'https://other.test' }).accepts(token), false);
  now += 30 * 24 * 3600_000;
  const restarted = createPairing(options);
  assert.deepEqual(restarted.status(), { active: 2, expires: 0 });
  assert.throws(() => restarted.redeem(code), { status: 401 });
  assert.ok(restarted.accepts(token));
  assert.ok(restarted.accepts(manual));
  restarted.revoke();
  assert.equal(createPairing(options).accepts(token), false);
  assert.equal(createPairing(options).accepts(manual), false);
  const legacyToken = 'legacy-token';
  const legacyDigest = createHash('sha256').update(legacyToken).digest('hex');
  writeFileSync(file, JSON.stringify({
    origin: options.origin,
    workspace: options.workspace,
    devices: [[legacyDigest, now - 1000]],
  }));
  const migrated = createPairing(options);
  assert.deepEqual(migrated.status(), { active: 1, expires: 0 });
  assert.ok(migrated.accepts(legacyToken));
  writeFileSync(file, '{');
  assert.equal(createPairing(options).status().active, 0);
});

test('授权文件写入失败时不签发新令牌，也不报告撤销成功', async t => {
  const file = authorizationFile(t);
  const origin = 'https://desktop.test';
  const pairing = createPairing({ file, origin });
  const issued = pairing.issueToken();
  const base = await listen(t, createPairingPage(pairing, origin, '测试'));
  rmSync(file);
  mkdirSync(file);
  for (const path of ['/token', '/revoke']) {
    const response = await fetch(base + path, { method: 'POST', headers: { Origin: base, 'X-Yi-Local': '1' } });
    assert.equal(response.status, 500);
    assert.equal(pairing.status().active, 1);
    assert.ok(pairing.accepts(issued));
  }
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
