import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createHost } from '../host.js';

function page(url, scanner) {
  globalThis.location = new URL(url);
  globalThis.window = { YiCodeScanner: scanner };
  window.top = window;
  globalThis.history = {
    state: {},
    replaceState(state, title, path) {
      assert.equal(state, this.state);
      globalThis.location = new URL(path, location);
    },
  };
}

test('Web host 同步清除片段，配对链接只交付一次', async () => {
  const link = `https://desktop.test:8443/#pair=${'a'.repeat(43)}`;
  page(link);
  const host = createHost();
  assert.equal(location.href, 'https://desktop.test:8443/');
  assert.deepEqual(await host.call('pair.startup'), { link, canScan: false, startupError: false });
  assert.deepEqual(await host.call('pair.startup'), { link: null, canScan: false, startupError: false });
});

test('片段清除失败时不交付一次性码', async () => {
  page(`https://desktop.test/#pair=${'a'.repeat(43)}`);
  history.replaceState = () => { throw new Error('blocked'); };
  assert.deepEqual(await createHost().call('pair.startup'), { link: null, canScan: false, startupError: true });
});

test('只有鸿蒙本地顶层页面可调用扫码桥，扫码取消不返回链接', async () => {
  let starts = 0;
  let result = JSON.stringify({ link: `https://desktop.test/#pair=${'a'.repeat(43)}` });
  const scanner = {
    startScan() { starts++; return true; },
    takeScanResult() { return result; },
  };
  for (const url of ['https://desktop.test/', 'https://yi-code.invalid.evil.test/']) {
    page(url, scanner);
    const host = createHost();
    assert.equal((await host.call('pair.startup')).canScan, false);
    await assert.rejects(host.call('pair.scan'));
  }
  page('https://yi-code.invalid/', scanner);
  window.top = {};
  assert.equal((await createHost().call('pair.startup')).canScan, false);
  page('https://yi-code.invalid/', scanner);
  const host = createHost();
  assert.equal((await host.call('pair.startup')).canScan, true);
  assert.equal(await host.call('pair.scan'), JSON.parse(result).link);
  result = JSON.stringify({ link: null });
  assert.equal(await host.call('pair.scan'), null);
  assert.equal(starts, 2);
});
