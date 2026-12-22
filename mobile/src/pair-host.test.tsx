import { expect, open, test } from "nsh/test";

const origin = "https://desktop.test:8443";
const code = "a".repeat(43);
const token = "b".repeat(43);
const link = `${origin}/#pair=${code}`;
const workspace = { id: "workspace", name: "自动连接工作区", project: "yi-code", sessions: [] };
const network = {
  [`POST ${origin}/v1/pair`]: { body: { token } },
  [`GET ${origin}/v1/workspaces`]: { body: { projects: [{ name: workspace.project, workspaces: [{ id: workspace.id, name: workspace.name }] }] } },
};

// These tests simulate the embedding host. NSH supports host.handlers on headless only.
test("Web 启动时自动兑换链接并进入项目与工作区目录", async () => {
  const app = await open("./main.tsx", {
    platform: "web",
    host: { handlers: { "pair.startup": { link, canScan: false, startupError: false } } },
    network,
  });
  await app.waitFor(workspace.name);
  expect(app.requests().map((request) => request.url)).toEqual([`${origin}/v1/pair`, `${origin}/v1/workspaces`]);
  expect(JSON.parse(app.requests()[0].body!)).toEqual({ code });
  expect(app.requests()[1].headers.authorization).toBe(`Bearer ${token}`);
  expect(app.storage()).toEqual({});
});

test("鸿蒙扫码按钮在取消时不请求网络，再次扫码自动连接", async () => {
  let scans = 0;
  const app = await open("./main.tsx", {
    host: { handlers: {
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
});
