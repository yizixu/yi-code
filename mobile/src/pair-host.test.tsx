import { expect, open, test } from "nsh/test";
import { encode } from "./channel";
import { revisionOf } from "./storage";
import { device, hostKey, invitation, invite, origin, publicKey, storage } from "./fixtures";

const link = invitation();
const workspace = { id: "workspace", name: "自动连接工作区", project: "yi-code", sessions: [] };
const directory = { projects: [{ name: workspace.project, workspaces: [{ id: workspace.id, name: workspace.name }] }] };
const url = origin + "/v1/workspaces";
const network = { ["GET " + url]: { body: directory } };
const startup = { "pair.startup": { link: null, canScan: true, startupError: false } };
const pageKey = "pages:" + publicKey;

// NSH supports host.handlers on headless only.
test("Web 启动从邀请片段配对，保存专属密钥，缓存与邀请隔离", async () => {
  const app = await open("./test-app.tsx", {
    platform: "web", clock: {},
    host: { handlers: { "pair.startup": { link, canScan: false, startupError: false } } },
    network,
  });
  await app.waitFor(workspace.name);
  await app.wait(600);
  const records = app.storage();
  const saved = JSON.parse(records.devices);
  expect(saved.active).toBe(hostKey);
  expect(saved.devices[0].origin).toBe(origin);
  expect(saved.devices[0].secretKey.length).toBe(43);
  expect(JSON.stringify(records).includes(invite)).toBe(false);
  const cached = records["pages:" + saved.devices[0].publicKey];
  expect(cached.includes(saved.devices[0].secretKey)).toBe(false);
  expect(cached.includes(workspace.name)).toBe(true);
  expect(app.requests().map((request) => request.url)).toEqual([url]);
});

test("重开先读本机快照，离线可查看目录、工作区和已缓存消息，保持只读", async () => {
  const session = { id: "chat", name: "查阅历史", agent: "Codex", status: "unread" };
  const messages = [{ text: "离线消息", role: "assistant", truncated: false }];
  async function snapshot(result: unknown) {
    return { revision: await revisionOf(result), result };
  }
  const cached = JSON.stringify([
    ["/v1/workspaces", await snapshot(directory)],
    ["/v1/workspaces/workspace", await snapshot({ ...workspace, sessions: [session] })],
    ["/v1/workspaces/workspace/sessions/chat", await snapshot({ ...session, messages })],
  ]);
  const app = await open("./test-app.tsx", {
    clock: {}, storage: { ...storage, [pageKey]: cached },
    host: { handlers: startup, params: { offline: true } }, network: {},
  });
  await app.waitFor(workspace.name);
  await app.press("label:" + workspace.name);
  await app.waitFor(session.name);
  expect(app.shows("label:新建会话")).toBe(false);
  await app.press(session.name);
  await app.waitFor("离线消息");
  expect(app.shows("离线 · 只读缓存")).toBe(true);
  expect(app.shows("id:message-input")).toBe(false);
  expect(app.requests().length).toBe(0);
  expect(app.storage()[pageKey]).toBe(cached);
});

test("撤销的设备清除密钥与快照，业务权限错误只提示", async () => {
  const denied = { status: 403, body: { error: "需要工作区访问权限" } };
  for (const revoked of [true, false]) {
    const app = await open("./test-app.tsx", {
      clock: {}, storage: { ...storage, [pageKey]: "[]" },
      host: { params: { revoked }, handlers: startup },
      network: { ["GET " + url]: denied },
    });
    if (revoked) {
      await app.waitFor("访问授权已失效或已撤销，请重新配对。");
      expect(app.storage()).toEqual({});
    } else {
      await app.waitFor("加载失败 · 需要工作区访问权限");
      expect(JSON.parse(app.storage().devices).devices[0].publicKey).toBe(publicKey);
    }
  }
});

test("鸿蒙扫码取消后可以重试，切换主机使用独立静态密钥，可单独移除", async () => {
  let scans = 0;
  const secondHost = encode(new Uint8Array(32).fill(5));
  const app = await open("./test-app.tsx", {
    clock: {}, storage: { devices: JSON.stringify({ devices: [device] }) }, host: { handlers: {
      ...startup,
      "pair.scan": () => ++scans === 1 ? null : invitation(secondHost),
    } }, network,
  });
  await app.waitFor("扫描配对二维码");
  await app.press("label:扫描配对二维码");
  expect(app.requests().length).toBe(0);
  await app.press("label:扫描配对二维码");
  await app.waitFor(workspace.name);
  const paired = JSON.parse(app.storage().devices);
  expect(paired.devices.length).toBe(2);
  expect(paired.active).toBe(secondHost);
  expect(paired.devices[0].secretKey === device.secretKey).toBe(false);
  await app.press("label:切换工作台");
  await app.press("label:连接 笔记本");
  await app.waitFor(workspace.name);
  expect(JSON.parse(app.storage().devices).active).toBe(hostKey);
  await app.press("label:切换工作台");
  await app.press("label:移除 办公室");
  await app.press("label:确认移除");
  await app.waitUntil(() => !app.shows("办公室"));
  expect(JSON.parse(app.storage().devices).devices).toEqual([device]);
  expect(app.storage()["pages:" + paired.devices[0].publicKey]).toBe(undefined);
});

test("只读手机可查看对话、队列和配置，隐藏写入操作并保持未读", async () => {
  const session = { id: "chat", name: "只读会话", agent: "Codex", status: "unread" };
  const sessionUrl = url + "/workspace/sessions/chat";
  const app = await open("./test-app.tsx", {
    clock: {}, storage, host: { params: { viewer: true }, handlers: startup },
    network: {
      ...network,
      ["GET " + url + "/workspace"]: { body: { ...workspace, sessions: [session] } },
      ["GET " + sessionUrl]: { body: { ...session, messages: [{ text: "未读消息", role: "assistant", truncated: false }] } },
      ["GET " + sessionUrl + "/tasks"]: { body: { ...session, status: "running", version: "v1", canSteer: true, activeTurnId: "turn",
        queue: [{ id: "a", text: "待发内容", attachments: 0, notification: false }], approvals: [] } },
      ["GET " + sessionUrl + "/config"]: { body: { ...session, status: "offline", editable: true, version: "v1", fields: [] } },
    },
  });
  await app.waitFor(workspace.name);
  await app.press("label:" + workspace.name);
  await app.waitFor(session.name);
  expect(app.shows("label:新建会话")).toBe(false);
  await app.press("label:更多操作 · " + session.name);
  expect(app.shows("label:归档会话")).toBe(false);
  await app.press("label:关闭会话操作");
  await app.press(session.name);
  await app.waitFor("未读消息");
  expect(app.shows("id:message-input")).toBe(false);
  await app.press("label:任务");
  await app.waitFor("待发内容");
  expect(app.shows("label:移除")).toBe(false);
  expect(app.shows("label:中断当前轮")).toBe(false);
  await app.press("label:返回会话");
  await app.press("label:会话配置");
  await app.waitFor("当前设备仅有查看权限");
  expect(app.shows("label:连接会话")).toBe(false);
  expect(app.requests().every((request) => request.method === "GET")).toBe(true);
});

test("订阅携带缓存版本，基线不匹配后取消并请求完整快照", async () => {
  const requests: string[] = [];
  const revision = await revisionOf(directory);
  const cached = JSON.stringify([["/v1/workspaces", { revision, result: directory }]]);
  const app = await open("./test-app.tsx", {
    clock: {}, storage: { ...storage, [pageKey]: cached },
    network: { ["GET " + url]: (request) => {
      requests.push(request.headers["x-base"]);
      if (requests.length === 1) return { body: { base: "v0", revision: "v2", patch: [] } };
      return { body: { projects: [{ name: "已校正", workspaces: [] }] } };
    } },
  });
  await app.waitFor("已校正");
  expect(requests).toEqual([revision, "start"]);
});

test("快照损坏时忽略本地页面和版本，直接读取主机完整结果", async () => {
  const cached = JSON.stringify([["/v1/workspaces", { revision: await revisionOf(directory),
    result: { projects: [{ name: "非本机快照", workspaces: [] }] } }]]);
  const app = await open("./test-app.tsx", { clock: {}, storage: { ...storage, [pageKey]: cached }, network });
  await app.waitFor(workspace.name);
  expect(app.requests()[0].headers["x-base"]).toBe("start");
});
