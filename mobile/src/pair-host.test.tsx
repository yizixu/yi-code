import { expect, open, test } from "nsh/test";

const origin = "https://desktop.test:8443";
const code = "a".repeat(43);
const token = "b".repeat(43);
const link = `${origin}/#pair=${code}`;
const storage = { workbenchAccess: JSON.stringify({ origin, token }) };
const workspace = { id: "workspace", name: "自动连接工作区", project: "yi-code", sessions: [] };
const network = {
  [`POST ${origin}/v1/pair`]: { body: { token } },
  [`GET ${origin}/v1/workspaces`]: { body: { cursor: "initial", projects: [{ name: workspace.project, workspaces: [{ id: workspace.id, name: workspace.name }] }] } },
};

// These tests simulate the embedding host. NSH supports host.handlers on headless only.
test("Web 启动时自动兑换链接并进入项目与工作区目录", async () => {
  const app = await open("./main.tsx", {
    platform: "web", clock: {},
    storage: { workbenchAccess: JSON.stringify({ origin, token: "previous" }) },
    host: { handlers: { "pair.startup": { link, canScan: false, startupError: false } } },
    network,
  });
  await app.waitFor(workspace.name);
  expect(app.requests().map((request) => request.url)).toEqual([`${origin}/v1/pair`, `${origin}/v1/workspaces`]);
  expect(JSON.parse(app.requests()[0].body!)).toEqual({ code });
  expect(app.requests()[1].headers.authorization).toBe(`Bearer ${token}`);
  expect(app.storage()).toEqual(storage);
});

test("重新打开后使用已有令牌，网络失败保留授权，重试成功后可断开清除", async () => {
  let attempts = 0;
  const app = await open("./main.tsx", {
    storage,
    host: { handlers: { "pair.startup": { link: null, canScan: true, startupError: false } } },
    network: {
      [`GET ${origin}/v1/workspaces`]: () => ++attempts === 1
        ? { status: 503, body: { error: "工作台离线" } }
        : network[`GET ${origin}/v1/workspaces`],
    },
  });
  await app.waitFor("加载失败 · 工作台离线");
  expect(app.storage()).toEqual(storage);
  expect(app.requests()[0].headers.authorization).toBe(`Bearer ${token}`);
  await app.press("label:刷新目录");
  await app.waitFor(workspace.name);
  await app.press("label:断开连接");
  await app.waitFor("扫描配对二维码");
  expect(app.storage()).toEqual({});
});

test("授权失效或全局撤销后，启动或进入工作区遇到 401 都清除令牌", async () => {
  const denied = { status: 401, body: { error: "令牌失效" } };
  for (const atStartup of [true, false]) {
    const app = await open("./main.tsx", {
      storage,
      network: {
        ...network,
        [atStartup ? `GET ${origin}/v1/workspaces` : `GET ${origin}/v1/workspaces/${workspace.id}`]: denied,
      },
    });
    if (!atStartup) {
      await app.waitFor(workspace.name);
      await app.press(`label:${workspace.name}`);
    }
    await app.waitFor("访问授权已失效或已撤销，请重新配对。");
    expect(app.storage()).toEqual({});
  }
});

test("鸿蒙扫码按钮在取消时不请求网络，再次扫码自动连接", async () => {
  let scans = 0;
  const app = await open("./main.tsx", {
    clock: {}, host: { handlers: {
      "pair.startup": { link: null, canScan: true, startupError: false },
      "pair.scan": () => ++scans === 1 ? null : link,
    } },
    network,
  });
  await app.waitFor("扫描配对二维码");
  await app.press("label:扫描配对二维码");
  expect(app.requests().length).toBe(0);
  await app.press("label:扫描配对二维码");
  await app.waitFor(workspace.name);
  expect(app.requests().length).toBe(2);
  expect(app.storage()).toEqual(storage);
});
