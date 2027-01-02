import { expect, open as launch, test } from "nsh/test";

import { invitation, origin, storage } from "./fixtures";

function open(options: NonNullable<Parameters<typeof launch>[1]>) {
  return launch("./test-app.tsx", { storage: { ...storage }, ...options });
}

const directoryUrl = `${origin}/v1/workspaces`;
const workspaceUrl = `${directoryUrl}/workspace`;
const directory = { projects: [{ name: "yi-code", workspaces: [{ id: "workspace", name: "移动端" }] }] };
const session = { id: "chat-0123456789abcdef0123456789abcdef", name: "构建检查", agent: "Codex", status: "ready" };
const providers = [
  { agent: "pi", name: "Pi", model: [], effort: [], speed: [] },
  { agent: "codex", name: "Codex", model: [{ value: "auto/sol", title: "Sol · routing group" }],
    effort: [{ value: "high", title: "高" }], speed: [{ value: "priority", title: "快速" }] },
];

test("创建会话、接收回复增量、断开时保留工作台", async () => {
  const workspace = { id: "workspace", name: "移动端", project: "yi-code", sessions: [] as typeof session[] };
  const messages: { role: string; text: string; truncated: boolean }[] = [];
  let reads = 0;
  const app = await open({
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: () => ({ body: workspace }),
      [`GET ${origin}/v1/providers`]: { body: providers },
      [`POST ${workspaceUrl}/sessions`]: (request) => {
        if (!request.body) throw new Error("缺少首条消息");
        workspace.sessions.push(session);
        messages.push({ role: "user", text: JSON.parse(request.body).text, truncated: false });
        return { status: 201, body: { id: session.id } };
      },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: () => {
        if (++reads === 1) return { body: { ...session, revision: "first", messages } };
        return { body: { base: "first", patch: [{ op: "add", path: "/messages/-",
          value: { role: "assistant", text: "构建成功", truncated: false } }] } };
      },
    },
  });

  await app.waitFor("项目与工作区");
  await app.press("label:移动端");
  await app.waitFor("还没有会话");
  await app.press("label:新建会话");
  await app.waitFor("Codex");
  expect(app.shows("工作台默认")).toBe(true);
  await app.type("id:session-name", "构建检查");
  for (const [label, title] of [["模型", "Sol · routing group"], ["思考强度", "高"], ["速度", "快速"]]) {
    await app.press(`label:${label}`);
    await app.waitFor(title);
    await app.press(title);
  }
  await app.type("id:message-input", "检查构建");
  await app.press("label:创建并发送");
  await app.waitFor("检查构建");
  await app.waitFor("构建成功");
  const created = app.requests().find((request) => request.method === "POST");
  expect(JSON.parse(created!.body!)).toEqual({ agent: "codex", name: "构建检查", model: "auto/sol", effort: "high", speed: "priority", text: "检查构建" });
  await app.press("label:返回会话列表");
  await app.waitFor(session.name);
  await app.press("label:切换工作台");
  await app.waitFor("已配对的电脑");
  expect(app.shows("label:连接 笔记本")).toBe(true);
});

test("加载选项失败可重试，切换智能体清除旧模型，允许创建空会话", async () => {
  let loads = 0;
  const app = await open({
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [] } },
      [`GET ${origin}/v1/providers`]: () => ++loads === 1 ? { status: 503, body: { error: "读取选项失败" } } : { body: providers },
      [`POST ${workspaceUrl}/sessions`]: { status: 201, body: { id: session.id } },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: { body: { ...session, agent: "Pi", messages: [] } },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.waitFor("还没有会话");
  await app.press("label:新建会话");
  await app.waitFor("读取选项失败");
  expect(app.enabled("label:创建会话")).toBe(false);
  await app.press("label:刷新选项");
  await app.waitFor("Codex");
  await app.press("label:模型");
  await app.press("Sol · routing group");
  await app.press("label:智能体");
  await app.press("Pi");
  expect(app.shows("label:模型")).toBe(false);
  await app.press("label:创建会话");
  await app.waitFor("还没有消息");
  expect(JSON.parse(app.requests().find((request) => request.method === "POST")!.body!)).toEqual({ agent: "pi" });
});

test("已有会话切换模型后更新联动选项，每次使用最新版本，返回后保留草稿", async () => {
  const url = `${workspaceUrl}/sessions/${session.id}`;
  const fields = [
    { field: "model", current: "fast", options: [{ value: "fast", title: "快速模型" }, { value: "deep", title: "深度模型" }] },
    { field: "effort", current: "low", options: [{ value: "low", title: "低" }, { value: "high", title: "高" }] },
    { field: "speed", current: "default", options: [{ value: "default", title: "标准" }, { value: "priority", title: "优先" }] },
  ];
  const changes: unknown[] = [];
  const app = await open({
    width: 320, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${url}`]: { body: { ...session, messages: [] } },
      [`GET ${url}/config`]: () => ({ body: { ...session, editable: true, version: `v${changes.length}`, fields: changes.length ? fields : fields.slice(0, 1) } }),
      [`POST ${url}/config`]: (request) => {
        const change = JSON.parse(request.body!);
        changes.push(change);
        fields.find(item => item.field === change.field)!.current = change.value;
        return { body: { ...session, editable: true, version: `v${changes.length}`, fields } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.type("id:message-input", "继续验证");
  await app.press("label:会话配置");
  await app.waitFor("快速模型");
  expect(app.shows("label:速度")).toBe(false);
  for (const [label, option] of [["模型", "深度模型"], ["思考强度", "高"], ["速度", "优先"]]) {
    await app.press(`label:${label}`);
    await app.press(option);
    await app.waitFor(`已更新${label}`);
  }
  expect(changes).toEqual([
    { version: "v0", field: "model", value: "deep" },
    { version: "v1", field: "effort", value: "high" },
    { version: "v2", field: "speed", value: "priority" },
  ]);
  await app.press("label:返回会话");
  expect(app.value("id:message-input")).toBe("继续验证");
});

test("离线会话按需连接，配置冲突刷新后显示电脑端的只读状态", async () => {
  const url = `${workspaceUrl}/sessions/${session.id}`;
  const fields = [{ field: "model", current: "other", options: [{ value: "new", title: "切换目标" }] }];
  let connected = false;
  let changed = false;
  const app = await open({
    clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${url}`]: { body: { ...session, messages: [] } },
      [`GET ${url}/config`]: () => ({ body: { ...session, version: "read", editable: connected && !changed,
        status: changed ? "running" : connected ? "ready" : "offline", fields: connected ? fields : [] } }),
      [`POST ${url}/config`]: (request) => {
        if (JSON.parse(request.body!).action === "connect") {
          connected = true;
          return { body: { ...session, version: "connected", fields, editable: true } };
        }
        changed = true;
        return { status: 409, body: { error: "配置已变化，请刷新" } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.press("label:会话配置");
  await app.press("label:连接会话");
  await app.waitFor("other");
  await app.press("label:模型");
  await app.press("切换目标");
  await app.waitFor("配置已变化，请刷新");
  await app.press("label:刷新配置");
  await app.waitFor("处理中");
  expect(app.enabled("label:模型")).toBe(false);
  expect(app.shows("other")).toBe(true);
});

test("续聊发送失败保留原文，手动重试成功才清空草稿", async () => {
  let attempts = 0;
  const app = await open({
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: { body: { ...session, messages: [] } },
      [`POST ${workspaceUrl}/sessions/${session.id}/messages`]: () => ++attempts === 1
        ? { status: 503, body: { error: "工作台正忙" } }
        : { body: { state: "submitted" } },
    },
  });
  await app.waitFor("项目与工作区");
  await app.press("label:移动端");
  await app.waitFor(session.name);
  await app.press(session.name);
  await app.type("id:message-input", "继续验证");
  await app.press("label:发送消息");
  await app.waitFor("发送失败 · 工作台正忙");
  expect(app.value("id:message-input")).toBe("继续验证");
  await app.press("label:发送消息");
  await app.waitUntil(() => app.value("id:message-input") === "");
  expect(attempts).toBe(2);
});

const pairLink = invitation();
const pairedDirectory = { projects: [{ name: "yi-code", workspaces: [{ id: "workspace", name: "已配对工作区" }] }] };

test("粘贴配对链接后自动连接，可回到设备列表删除工作台", async () => {
  const app = await open({ storage: {}, clock: {}, clipboard: pairLink,
    network: { [`GET ${directoryUrl}`]: { body: pairedDirectory } },
  });
  await app.press("label:粘贴配对链接");
  await app.waitFor("已配对工作区");
  await app.press("label:切换工作台");
  await app.press("label:移除 笔记本");
  await app.press("label:确认移除");
  await app.waitUntil(() => !app.shows("已配对的电脑"));
  expect(app.storage()).toEqual({});
});

test("手动输入配对链接可以连接", async () => {
  const app = await open({ storage: {},
    network: { [`GET ${directoryUrl}`]: { body: pairedDirectory } },
  });
  await app.type("id:pair-link", pairLink);
  await app.press("label:连接工作台");
  await app.waitFor("已配对工作区");
});

test("配对拒绝 HTTP、路径、查询参数、用户信息、旧版码和无效邀请", async () => {
  for (const link of [
    pairLink.replace("https://desktop.test", "http://localhost"),
    pairLink.replace("/#", "/other#"),
    pairLink.replace("/#", "/?x=1#"),
    pairLink.replace("desktop.test", "user@desktop.test"),
    origin + "/#pair=" + "a".repeat(43),
    pairLink + "=",
  ]) {
    const app = await open({ storage: {}, clipboard: link, network: {} });
    await app.press("label:粘贴配对链接");
    await app.waitFor("配对链接无效，请扫描或粘贴完整的 HTTPS 配对链接。");
    expect(app.requests().length).toBe(0);
  }
});

test("邀请已失效时保留已配对设备，输入新邀请可恢复连接", async () => {
  const app = await open({ clipboard: invitation(undefined, "x".repeat(42) + "A"),
    network: { [`GET ${directoryUrl}`]: { body: pairedDirectory } },
  });
  await app.waitFor("已配对工作区");
  await app.press("label:切换工作台");
  await app.waitFor("已配对的电脑");
  await app.press("label:粘贴配对链接");
  await app.waitFor("邀请已失效");
  expect(app.shows("label:连接 笔记本")).toBe(true);
  await app.type("id:pair-link", pairLink);
  await app.press("label:连接工作台");
  await app.waitFor("已配对工作区");
});

test("项目分组搜索、工作区加载重试、当前标记和目录刷新", async () => {
  const projects = { projects: [
    { name: "yi-code", workspaces: [{ id: "workspace", name: "移动端" }, { id: "desktop", name: "桌面端" }] },
    { name: "空项目", workspaces: [] },
    { name: "临时项目", workspaces: [{ id: "scratch", name: "临时工作区" }] },
  ] };
  let directoryReads = 0;
  let workspaceReads = 0;
  const app = await open({
    network: {
      [`GET ${directoryUrl}`]: () => {
        directoryReads++;
        if (directoryReads === 3) return { status: 503, body: { error: "目录暂不可用" } };
        return { body: directoryReads <= 2 ? projects : { projects: [] } };
      },
      [`GET ${workspaceUrl}`]: () => ++workspaceReads === 1
        ? { status: 503, body: { error: "工作区暂不可用" } }
        : { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [] } },
    },
  });
  await app.waitFor("项目与工作区");
  await app.waitFor("暂无工作区");
  await app.type("id:workspace-search", "YI-CODE");
  await app.waitFor("桌面端");
  expect(app.shows("空项目")).toBe(false);
  await app.clear("id:workspace-search");
  await app.type("id:workspace-search", "不存在");
  await app.waitFor("没有匹配的项目或工作区");
  await app.clear("id:workspace-search");
  await app.type("id:workspace-search", "移动端");
  await app.waitFor("移动端");
  expect(app.shows("桌面端")).toBe(false);
  await app.press("label:移动端");
  await app.waitFor("加载失败 · 工作区暂不可用");
  expect(app.enabled("label:新建会话")).toBe(false);
  await app.press("label:刷新工作区");
  await app.waitFor("还没有会话");
  await app.press("label:切换工作区");
  await app.waitFor("当前工作区");
  expect(app.value("id:workspace-search")).toBe("移动端");
  await app.press("label:刷新目录");
  await app.waitFor("加载失败 · 目录暂不可用");
  expect(app.shows("移动端")).toBe(true);
  await app.clear("id:workspace-search");
  await app.press("label:刷新目录");
  await app.waitFor("还没有项目");
});

test("同名项目独立折叠，搜索临时展开，清空后还原", async () => {
  const app = await open({
    network: {
      [`GET ${directoryUrl}`]: { body: { projects: [
        ...directory.projects,
        { name: "yi-code", workspaces: [{ id: "second", name: "桌面端" }] },
      ] } },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:折叠项目 yi-code（第 1 个）");
  expect(app.shows("移动端")).toBe(false);
  expect(app.shows("桌面端")).toBe(true);
  await app.type("id:workspace-search", "移动");
  await app.waitFor("移动端");
  expect(app.shows("桌面端")).toBe(false);
  await app.clear("id:workspace-search");
  await app.waitFor("桌面端");
  expect(app.shows("移动端")).toBe(false);
  await app.press("label:展开项目 yi-code（第 1 个）");
  await app.waitFor("移动端");
});

test("复制会话 ID，手机草稿阻止归档，取消、失败重试和恢复按回执更新列表", async () => {
  const workspace = { id: "workspace", name: "移动端", project: "yi-code" };
  const url = `${workspaceUrl}/sessions/${session.id}`;
  let archived = false;
  const actions: string[] = [];
  const app = await open({
    width: 320, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: () => ({ body: { ...workspace, sessions: archived ? [] : [session] } }),
      [`GET ${workspaceUrl}/archived`]: () => ({ body: { ...workspace, sessions: archived ? [{ ...session, status: "archived", helper: true }] : [] } }),
      [`GET ${url}`]: { body: { ...session, messages: [] } },
      [`POST ${url}/archive`]: (request) => {
        const { action } = JSON.parse(request.body!);
        actions.push(action);
        if (actions.length === 1) return { status: 409, body: { error: "无法归档，会话运行中" } };
        archived = action === "archive";
        return { body: { id: session.id, archived, warning: archived ? undefined : "会话已恢复，清理协助结果失败" } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.type("id:message-input", "保留草稿");
  await app.press("label:返回会话列表");
  await app.waitFor("手机草稿");
  await app.press("label:更多操作 · 构建检查");
  expect(app.enabled("label:归档会话")).toBe(false);
  await app.press("label:复制会话 ID");
  await app.waitFor("已复制");
  expect(app.clipboard()).toBe(session.id);
  await app.press("label:关闭会话操作");
  await app.press(session.name);
  expect(app.value("id:message-input")).toBe("保留草稿");
  await app.clear("id:message-input");
  await app.press("label:返回会话列表");
  await app.press("label:更多操作 · 构建检查");
  await app.press("label:归档会话");
  await app.press("label:取消");
  expect(actions).toEqual([]);
  await app.press("label:更多操作 · 构建检查");
  await app.press("label:归档会话");
  await app.press("label:确认归档");
  await app.waitFor("无法归档，会话运行中");
  await app.press("label:确认归档");
  await app.waitFor("还没有会话");
  await app.press("label:已归档");
  await app.press("label:构建检查，Codex，已归档");
  await app.waitFor("此协助会话恢复后将变为普通会话。");
  await app.press("label:恢复会话");
  await app.waitFor("暂无已归档会话");
  await app.waitFor("会话已恢复，清理协助结果失败");
  await app.press("label:当前会话");
  await app.waitFor(session.name);
  expect(actions).toEqual(["archive", "archive", "restore"]);
});

test("切换到已归档后，迟到的活动会话列表不能覆盖归档结果", async () => {
  const workspace = { id: "workspace", name: "移动端", project: "yi-code" };
  const app = await open({
    clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { delay: 4000, body: { ...workspace, sessions: [session] } },
      [`GET ${workspaceUrl}/archived`]: { body: { ...workspace, sessions: [] } },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press("label:已归档");
  await app.waitFor("暂无已归档会话");
  await app.wait(4100);
  expect(app.shows("暂无已归档会话")).toBe(true);
  expect(app.shows(session.name)).toBe(false);
});

test("会话状态和关键词组合筛选，前台更新列表，后台与详情页暂停列表刷新", async () => {
  const sessions = [
    { ...session, status: "running" },
    { ...session, id: "approve", name: "发布检查", status: "awaiting_approval" },
    { ...session, id: "answer", name: "确认方案", agent: "Pi", status: "awaiting_answer" },
    { ...session, id: "failed", name: "安装失败", status: "failed" },
    { ...session, id: "news", name: "审核结果", status: "unread" },
  ];
  let loads = 0;
  const app = await open({
    width: 320, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: () => {
        loads++;
        const area = { id: "workspace", name: "移动端", project: "yi-code" };
        if (loads === 2) return { body: { base: "v1", patch: [{ op: "replace", path: "/sessions/0", value: sessions[0] }] } };
        return { body: { ...area, sessions, revision: loads === 1 ? "v1" : "idle" } };
      },
      [`GET ${workspaceUrl}/sessions/answer`]: { body: { ...sessions[2], messages: [] } },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.waitFor("id:session-search");
  await app.press("label:进行中");
  expect(app.shows("构建检查")).toBe(true);
  expect(app.shows("确认方案")).toBe(false);
  sessions[0].status = "ready";
  await app.wait(15100);
  await app.waitFor("没有匹配的会话");
  expect(loads).toBe(2);
  await app.setLifecycle("background");
  await app.wait(32000);
  expect(loads).toBe(2);
  await app.setLifecycle("active");
  await app.waitUntil(() => loads === 3);
  await app.press("label:待处理");
  for (const title of ["发布检查", "确认方案", "安装失败"]) expect(app.shows(title)).toBe(true);
  await app.type("id:session-search", "pi");
  expect(app.shows("发布检查")).toBe(false);
  await app.press("确认方案");
  await app.waitFor("正在加载智能体提问…");
  await app.wait(16000);
  expect(loads).toBe(3);
  await app.press("label:返回会话列表");
  expect(app.value("id:session-search")).toBe("pi");
  await app.press("label:未读");
  await app.press("label:清除筛选");
  await app.type("id:session-search", "审核");
  await app.waitFor("审核结果");
  expect(app.shows("确认方案")).toBe(false);
});

test("助手回复渲染 Markdown，复制保留原文，后台暂停会话订阅", async () => {
  const text = "## 验证报告\n\n**通过**\n\n```js\nconst value = 7;\n```\n\n[查看详情](https://example.com/report)";
  let reads = 0;
  const app = await open({
    clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: () => {
        reads++;
        return { body: { ...session, messages: [{ role: "assistant", text, truncated: false }] } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.waitFor("验证报告");
  await app.press("label:复制回复");
  await app.waitFor("已复制");
  expect(app.clipboard()).toBe(text);
  await app.press("label:复制代码");
  expect(app.clipboard()?.trim()).toBe("const value = 7;");
  await app.setLifecycle("background");
  await app.wait(10000);
  expect(reads).toBe(1);
  await app.setLifecycle("active");
  await app.waitUntil(() => app.requests().some(request =>
    request.url.endsWith(session.id) && request.headers["x-base"] === "idle"));
  expect(reads).toBe(2);
});

test("上翻后区分补全时间与新回复，点击提示返回底部", async () => {
  const messages = Array.from({ length: 30 }, (_, i) => ({
    role: "assistant", text: `第 ${i + 1} 条回复`, truncated: false, timestamp: "2024-01-01T10:30:00Z",
  }));
  const app = await open({
    width: 320, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: (request) => {
        const revision = messages.length + messages[29].timestamp;
        return request.headers["x-base"] === revision ? { status: 204, delay: 500 } : { body: { ...session, messages, revision } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.waitFor("第 30 条回复");
  await app.scroll("id:message-list", -900);
  await app.waitFor("label:最新消息");
  messages[29].timestamp = "2024-01-01T10:31:00Z";
  await app.wait(2600);
  expect(app.shows("label:有新消息")).toBe(false);
  messages.push({ ...messages[29], text: "最新结果" });
  await app.wait(2600);
  await app.press("label:有新消息");
  await app.waitFor("最新结果");
  await app.waitUntil(() => !app.shows("label:有新消息"));
});

test("任务面板按能力显示插话，处理过期轮次和队列操作，返回后保留草稿", async () => {
  const url = `${workspaceUrl}/sessions/${session.id}`;
  const running = { ...session, status: "running", queued: 1 };
  const item = { id: "message-1", text: "稍后执行", attachments: 0, notification: false };
  const state = { ...running, version: "unsupported", canSteer: false,
    activeTurnId: "2054ec62-84f4-4fdc-9f3e-1892de57f512", queue: [item], approvals: [] };
  let reads = 0;
  const app = await open({
    width: 320, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [running] } },
      [`GET ${url}`]: { body: { ...running, messages: [] } },
      [`GET ${url}/tasks`]: () => {
        reads++;
        return { body: state };
      },
      [`POST ${url}/tasks`]: (request) => {
        const body = JSON.parse(request.body!);
        if (body.action === "steer") {
          expect(body).toEqual({ action: "steer", message: item.id, version: "first" });
          state.activeTurnId = "2054ec62-84f4-4fdc-9f3e-1892de57f513";
          state.version = "next-turn";
          return { status: 409, body: { error: "指定轮次已过期，请重新读取会话" } };
        }
        if (body.action === "cancel") {
          expect(body).toEqual({ action: "cancel", version: "next-turn" });
          state.status = "queued";
          state.version = "second";
        } else {
          expect(body).toEqual({ action: "dequeue", message: item.id, version: "second" });
          state.queue = [];
          state.version = "third";
        }
        return { body: { accepted: true } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.type("id:message-input", "还未提交");
  await app.press("label:待发 1");
  await app.waitFor("稍后执行");
  expect(app.shows("label:插入当前轮")).toBe(false);
  state.canSteer = true;
  for (const status of ["awaiting_approval", "awaiting_answer", "running"]) {
    state.status = status;
    state.version = status === "running" ? "first" : status;
    await app.press("label:刷新任务");
    await app.wait(100);
    expect(app.shows("label:插入当前轮")).toBe(status === "running");
  }
  await app.press("label:插入当前轮");
  await app.press("label:取消");
  expect(app.requests().some((req) => req.method === "POST")).toBe(false);
  await app.press("label:插入当前轮");
  await app.press("label:确认");
  await app.waitFor("指定轮次已过期，请重新读取会话");
  expect(app.shows("稍后执行")).toBe(true);
  await app.waitUntil(() => reads === 6);
  await app.press("label:中断当前轮");
  await app.wait(6000);
  expect(reads).toBe(6);
  await app.press("label:确认");
  await app.waitFor("继续发送");
  await app.press("label:移除");
  await app.press("label:确认");
  await app.waitFor("暂无待发消息");
  await app.press("label:返回会话");
  expect(app.value("id:message-input")).toBe("还未提交");
});

test("配对后首次目录加载失败可以直接重试", async () => {
  let reads = 0;
  const app = await open({
    clock: {}, storage: {}, clipboard: pairLink,
    network: {
      [`GET ${directoryUrl}`]: () => ++reads === 1
        ? { status: 503, body: { error: "目录加载失败" } }
        : { body: pairedDirectory },
    },
  });
  await app.press("label:粘贴配对链接");
  await app.waitFor("加载失败 · 目录加载失败");
  await app.press("label:刷新目录");
  await app.waitFor("已配对工作区");
  expect(app.requests().map((request) => request.url)).toEqual([directoryUrl, directoryUrl]);
});

test("切区后迟到的工作区响应无效，返回目录保留当前标记", async () => {
  const other = { id: "other", name: "第二工作区", project: "yi-code", sessions: [] };
  const app = await open({
    clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: { projects: [{ name: "yi-code", workspaces: [directory.projects[0].workspaces[0], other] }] } },
      [`GET ${workspaceUrl}`]: { delay: 4000, body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${directoryUrl}/other`]: { body: other },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.waitFor("正在加载工作区…");
  await app.back();
  await app.press("label:第二工作区");
  await app.waitFor("还没有会话");
  await app.wait(4500);
  expect(app.shows(session.name)).toBe(false);
  await app.press("label:切换工作区");
  await app.waitFor("label:第二工作区，当前工作区");
  expect(app.shows("label:移动端，当前工作区")).toBe(false);
});

test("跨工作区隔离新建和续聊草稿，迟到的创建结果不会进入另一区的会话", async () => {
  const wid = "other/二";
  const otherUrl = `${directoryUrl}/${encodeURIComponent(wid)}`;
  const other = { id: wid, name: "第二工作区", project: "yi-code", sessions: [session] };
  const first = { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] };
  const app = await open({
    clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: { projects: [{ name: "yi-code", workspaces: [first, other] }] } },
      [`GET ${workspaceUrl}`]: { body: first },
      [`GET ${origin}/v1/providers`]: { body: providers },
      [`GET ${otherUrl}`]: { body: other },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: { body: { ...session, messages: [{ role: "assistant", text: "第一工作区消息", truncated: false }] } },
      [`GET ${otherUrl}/sessions/${session.id}`]: { body: { ...session, messages: [{ role: "assistant", text: "第二工作区消息", truncated: false }] } },
      [`POST ${workspaceUrl}/sessions`]: { delay: 4000, status: 201, body: { id: "created-first" } },
      [`POST ${otherUrl}/sessions/${session.id}/messages`]: { body: { state: "submitted" } },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.waitFor(session.name);
  await app.press(session.name);
  await app.waitFor("第一工作区消息");
  await app.type("id:message-input", "第一工作区续聊草稿");
  await app.press("label:返回会话列表");
  await app.press("label:新建会话");
  await app.waitFor("Codex");
  await app.type("id:message-input", "第一工作区首条消息");
  await app.press("label:创建并发送");
  await app.press("label:返回会话列表");
  await app.press("label:切换工作区");
  await app.press("label:第二工作区");
  await app.waitFor(session.name);
  await app.press("label:新建会话");
  expect(app.value("id:message-input")).toBe("");
  await app.type("id:message-input", "第二工作区首条草稿");
  await app.wait(4500);
  expect(app.value("id:message-input")).toBe("第二工作区首条草稿");
  expect(app.shows("label:创建并发送")).toBe(true);
  await app.press("label:返回会话列表");
  await app.press(session.name);
  await app.waitFor("第二工作区消息");
  expect(app.value("id:message-input")).toBe("");
  await app.type("id:message-input", "发送到第二工作区");
  await app.press("label:发送消息");
  await app.waitUntil(() => app.value("id:message-input") === "");
  await app.press("label:返回会话列表");
  await app.press("label:切换工作区");
  await app.press("label:移动端");
  await app.waitFor(session.name);
  await app.press(session.name);
  await app.waitFor("第一工作区消息");
  expect(app.value("id:message-input")).toBe("第一工作区续聊草稿");
  const posts = app.requests().filter((request) => request.method === "POST");
  expect(posts.map((request) => request.url)).toEqual([`${workspaceUrl}/sessions`, `${otherUrl}/sessions/${session.id}/messages`]);
});

test("目录展示工作区状态徽章与筛选，点状态徽章进入对应筛选，读取未读会话后自动标记已读并同步目录", async () => {
  const unreadSession = { ...session, id: "chat-11111111111111111111111111111111", name: "编译结果", status: "unread" };
  const runningSession = { ...session, id: "chat-22222222222222222222222222222222", name: "代码审查", status: "running" };
  const failedSession = { ...session, id: "chat-33333333333333333333333333333333", name: "部署任务", status: "failed", error: "网络请求超时" };
  let markReadCalls = 0;
  let directoryReads = 0;
  const app = await open({
    width: 360, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: () => {
        directoryReads++;
        const status: { running?: number; unread?: number; pending?: number } = { running: 1, pending: 1 };
        if (unreadSession.status === "unread") status.unread = 1;
        return {
          body: {
            projects: [
              { name: "led-slint-playback", workspaces: [{ id: "workspace", name: "Rust+Slint播控", status }] },
              { name: "idle-project", workspaces: [{ id: "idle", name: "空闲区" }] },
            ],
          },
        };
      },
      [`GET ${workspaceUrl}`]: () => ({
        body: { id: "workspace", name: "Rust+Slint播控", project: "led-slint-playback", sessions: [unreadSession, runningSession, failedSession] },
      }),
      [`GET ${workspaceUrl}/sessions/${unreadSession.id}`]: () => ({
        body: { ...unreadSession, messages: [{ role: "assistant", text: "编译已完成", truncated: false }] },
      }),
      [`POST ${workspaceUrl}/sessions/${unreadSession.id}/read`]: () => {
        markReadCalls++;
        unreadSession.status = "ready";
        return { body: { id: unreadSession.id, status: "ready" } };
      },
      [`GET ${workspaceUrl}/sessions/${failedSession.id}`]: () => ({
        body: { ...failedSession, messages: [{ role: "user", text: "开始部署", truncated: false }] },
      }),
    },
  });

  await app.waitFor("Rust+Slint播控");
  expect(app.shows("label:Rust+Slint播控 · 进行中 1")).toBe(true);
  expect(app.shows("label:Rust+Slint播控 · 待处理 1")).toBe(true);
  expect(app.shows("label:Rust+Slint播控 · 未读 1")).toBe(true);
  // 目录筛选只显示有未读的工作区
  await app.press("label:未读");
  expect(app.shows("Rust+Slint播控")).toBe(true);
  expect(app.shows("空闲区")).toBe(false);
  await app.press("label:全部");
  await app.waitFor("空闲区");
  // 点未读状态徽章直接以「未读」筛选进入工作区
  await app.press("label:Rust+Slint播控 · 未读 1");
  await app.waitFor("编译结果");
  expect(app.shows("代码审查")).toBe(false);
  // 打开未读会话，自动标记已读，头部变为「就绪」
  await app.press("编译结果");
  await app.waitFor("编译已完成");
  await app.waitFor("就绪");
  expect(markReadCalls).toBe(1);
  // 返回工作区列表，未读列表已清空，切回「全部」可见该会话已为就绪
  await app.press("label:返回会话列表");
  await app.waitFor("没有匹配的会话");
  await app.press("label:全部");
  await app.waitFor("编译结果");
  await app.waitFor("网络请求超时");
  // 打开失败会话展示失败原因
  await app.press("部署任务");
  await app.waitFor("网络请求超时");
  await app.press("label:返回会话列表");
  // 返回目录后立即核对当前状态，空闲时不重复刷新。
  await app.press("label:切换工作区");
  await app.waitFor("Rust+Slint播控");
  expect(app.shows("label:Rust+Slint播控 · 未读 1")).toBe(false);
  expect(app.shows("label:Rust+Slint播控 · 进行中 1")).toBe(true);
  await app.waitUntil(() => directoryReads === 2);
  await app.wait(15100);
  expect(directoryReads).toBe(2);
  await app.setLifecycle("background");
  await app.wait(20000);
  expect(directoryReads).toBe(2);
  await app.setLifecycle("active");
  await app.waitUntil(() => directoryReads === 3);
});

test("上翻浏览历史时收到未读回复不自动已读，滑回底部后才标记已读", async () => {
  const messages = Array.from({ length: 30 }, (_, i) => ({
    role: "assistant", text: `历史消息 ${i + 1}`, truncated: false,
  }));
  const live = { ...session, status: "running" };
  let markReadCalls = 0;
  const app = await open({
    width: 320, height: 640, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: () => ({ body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [live] } }),
      [`GET ${workspaceUrl}/sessions/${session.id}`]: (req) => req.headers["x-base"] === live.status ? { status: 204, delay: 500 } : { body: { ...live, messages, revision: live.status } },
      [`POST ${workspaceUrl}/sessions/${session.id}/read`]: () => {
        markReadCalls++;
        live.status = "ready";
        return { body: { id: session.id, status: "ready" } };
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.waitFor("智能体正在处理…");
  await app.scroll("id:message-list", -900);
  await app.waitFor("label:最新消息");
  live.status = "unread";
  messages.push({ role: "assistant", text: "最终答复", truncated: false });
  await app.wait(2600);
  await app.waitFor("label:有新消息");
  expect(markReadCalls).toBe(0);
  await app.press("label:有新消息");
  await app.waitFor("最终答复");
  await app.waitUntil(() => markReadCalls === 1);
  await app.waitFor("就绪");
});

test("会话静默续订、增量拼接、断线恢复与切页取消", async () => {
  const revisions: string[] = [];
  const message = { role: "assistant", text: "第一段", truncated: false };
  const app = await open({
    clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [session] } },
      [`GET ${workspaceUrl}/sessions/${session.id}`]: (request) => {
        revisions.push(request.headers["x-base"]);
        switch (revisions.length) {
          case 1: return { body: { ...session, revision: "v1", messages: [message] } };
          case 2: return { status: 204, delay: 20000 };
          case 3: return { body: { revision: "v2", base: "v1", patch: [{ op: "replace", path: "/messages/0/text", value: "第一段与第二段" }] } };
          case 4: return { status: 503, body: { error: "引擎断线" } };
          default: return { body: { ...session, messages: [{ ...message, text: "重新同步成功" }] } };
        }
      },
    },
  });
  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.waitFor("第一段");
  await app.type("id:message-input", "手机草稿");
  await app.wait(15000);
  expect(revisions).toEqual(["start", "v1"]);
  expect(app.enabled("label:刷新会话")).toBe(true);
  await app.wait(5100);
  await app.waitFor("第一段与第二段");
  await app.waitFor("加载失败 · 引擎断线");
  await app.wait(1200);
  await app.waitFor("重新同步成功");
  expect(revisions).toEqual(["start", "v1", "v1", "v2", "v2"]);
  expect(app.value("id:message-input")).toBe("手机草稿");
  await app.press("label:返回会话列表");
  const before = app.requests().filter(r => r.url.endsWith(session.id)).length;
  await app.wait(45000);
  expect(app.requests().filter(r => r.url.endsWith(session.id)).length).toBe(before);
});

const sampleAvatar = {
  masks: [0x149, 0x149, 0x2, 0x1c7],
  colors: ["#F0EDFF", "#2D235C", "#2D235C", "#7C6FE0", "#B56A8A"],
};

test("提问卡片支持多题切换、五类字段校验、收起保留草稿、跳过与冲突自动重同步", async () => {
  const url = `${workspaceUrl}/sessions/${session.id}`;
  const firstQuestion = {
    id: "q-1",
    source: "Codex",
    message: "请确认以下发布参数",
    fields: [
      {
        id: "env",
        label: "目标环境",
        required: true,
        kind: {
          type: "choice",
          multiple: false,
          options: [{ value: "staging", label: "预发" }, { value: "prod", label: "生产" }],
          other: { fieldId: "env_custom", label: "自定义", secret: false, default: "", min: 2 },
          default: [],
        },
      },
      {
        id: "checks",
        label: "检查项",
        required: true,
        kind: {
          type: "choice",
          multiple: true,
          options: [{ value: "lint", label: "Lint" }, { value: "test", label: "单测" }],
          default: ["lint"],
          min: 1,
        },
      },
      {
        id: "note",
        label: "备注",
        required: true,
        kind: { type: "text", secret: false, default: "", min: 3, note: true },
      },
      {
        id: "retries",
        label: "重试次数",
        required: true,
        kind: { type: "integer", min: 0, max: 5, default: 1 },
      },
      {
        id: "ratio",
        label: "灰度比例",
        required: true,
        kind: { type: "number", min: 0, max: 1, default: 0.5 },
      },
      {
        id: "confirm",
        label: "立即通知",
        required: true,
        kind: { type: "toggle" },
      },
    ],
  };
  const secondQuestion = {
    id: "q-2",
    source: "Codex",
    message: "请确认是否继续",
    fields: [{ id: "go", label: "继续执行", required: true, kind: { type: "toggle" } }],
  };
  let stage: "first" | "second" | "done" = "first";
  const answers: unknown[] = [];
  const app = await open({
    width: 360, height: 700, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [{ ...session, status: "awaiting_answer" }] } },
      [`GET ${url}`]: () => ({
        body: {
          ...session,
          status: stage === "done" ? "running" : "awaiting_answer",
          messages: [],
          ...(stage === "first" ? { question: firstQuestion, pendingQuestions: 2 } : {}),
          ...(stage === "second" ? { question: secondQuestion, pendingQuestions: 1 } : {}),
        },
      }),
      [`POST ${url}/answer`]: (request) => {
        const body = JSON.parse(request.body!);
        answers.push(body);
        if (body.request === "q-1" && answers.length === 1) {
          stage = "second";
          return { status: 409, body: { error: "提问已变化，请刷新" } };
        }
        stage = "done";
        return { body: { accepted: true, requestId: body.request } };
      },
    },
  });

  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.press(session.name);
  await app.waitFor("提问 · Codex");
  await app.press("label:自定义");
  await app.type("id:question-other-input-env", "qa");
  await app.press("label:下一题");
  await app.press("label:单测");
  await app.press("label:下一题");
  await app.type("id:question-input-note", "ok");
  await app.press("label:下一题");
  await app.clear("id:question-input-retries");
  await app.type("id:question-input-retries", "2");
  await app.press("label:下一题");
  await app.clear("id:question-input-ratio");
  await app.type("id:question-input-ratio", "0.8");
  await app.press("label:下一题");
  await app.press("label:立即通知：是");
  await app.press("label:收起提问");
  await app.waitFor("id:message-input");
  await app.type("id:message-input", "补充说明");
  await app.press("label:展开回答");
  await app.press("label:提交答案");
  await app.waitFor("字符数不能小于 3");
  await app.type("id:question-input-note", "发布检查");
  await app.press("label:提交答案");
  // 409 triggers auto re-sync to q-2.
  await app.waitFor("请确认是否继续");
  await app.press("label:跳过");
  await app.waitFor("处理中");
  expect(app.value("id:message-input")).toBe("补充说明");
  expect(answers).toEqual([
    {
      request: "q-1",
      action: "submit",
      values: { env_custom: "qa", checks: ["lint", "test"], note: "ok发布检查", retries: 2, ratio: 0.8, confirm: true },
    },
    { request: "q-2", action: "decline" },
  ]);
});

test("目录展示 Bot 像素头像花名册与发起对话，会话配置按需加载扩展并可恢复跟随 Bot", async () => {
  const botId = "bot-1111";
  const botSession = { ...session, id: "bot-sess", name: "代码巡检", botId, botName: "小助手", botAvatar: sampleAvatar };
  let catalogLoads = 0;
  let extState = { custom: false, hasBot: true, skills: [] as string[], mcpServers: [] as string[], tools: [] as string[] };
  const extCalls: unknown[] = [];
  const app = await open({
    width: 360, height: 700, clock: {},
    network: {
      [`GET ${directoryUrl}`]: {
        body: {
          projects: [
            { name: "未关联项目", workspaces: [{ id: "scratch", name: "随手对话", scratch: true }] },
            ...directory.projects,
          ],
          bots: [{ id: botId, name: "小助手", agent: "Codex", avatar: sampleAvatar, status: "running" }],
          canSchedule: false,
        },
      },
      [`POST ${directoryUrl}/scratch/sessions`]: (request) => {
        expect(JSON.parse(request.body!)).toEqual({ botId, text: "巡检仓库" });
        return { status: 201, body: { id: botSession.id } };
      },
      [`GET ${directoryUrl}/scratch/sessions/${botSession.id}`]: { body: { ...botSession, messages: [] } },
      [`GET ${directoryUrl}/scratch/sessions/${botSession.id}/config`]: () => ({
        body: { ...botSession, version: "cfg-1", editable: true, fields: [], extensions: extState },
      }),
      [`GET ${origin}/v1/extensions`]: () => {
        catalogLoads++;
        return {
          body: {
            skills: [{ key: "git-review", name: "代码评审", description: "评审 diff", disabled: false, requiredTools: ["git"] }],
            mcpServers: [{ key: "docs", kind: "http", endpoint: "https://mcp.test", enabled: true }],
            tools: [{ key: "git", name: "Git 工具" }, { key: "shell", name: "终端" }],
          },
        };
      },
      [`POST ${directoryUrl}/scratch/sessions/${botSession.id}/extensions`]: (request) => {
        const body = JSON.parse(request.body!);
        extCalls.push(body);
        if (body.action === "reset") {
          extState = { custom: false, hasBot: true, skills: [], mcpServers: [], tools: [] };
        } else {
          extState = { custom: true, hasBot: true, skills: body.skills, mcpServers: body.mcpServers, tools: body.tools };
        }
        return { body: extState };
      },
    },
  });

  await app.waitFor("小助手");
  await app.press("label:Bot 小助手");
  await app.type("label:补充指令", "巡检仓库");
  await app.press("label:发起新 Bot 对话");
  await app.waitFor("代码巡检");
  await app.press("label:会话配置");
  await app.waitFor("扩展能力");
  expect(catalogLoads).toBe(0);
  await app.press("label:调整扩展");
  await app.waitFor("代码评审");
  expect(catalogLoads).toBe(1);
  await app.press("label:代码评审");
  await app.press("label:应用扩展");
  await app.waitFor("已保存，将在下一条消息生效。");
  await app.press("label:调整扩展");
  await app.press("label:跟随 Bot");
  await app.waitFor("已恢复跟随 Bot 默认。");
  expect(extCalls).toEqual([
    { action: "set", skills: ["git-review"], mcpServers: [], tools: ["git"] },
    { action: "reset" },
  ]);
});

test("工作区内联群聊、自动清除 @我、快捷路由发消息、主持人汇总与成员管理", async () => {
  const gid = "group-1";
  const groupUrl = `${workspaceUrl}/groups/${gid}`;
  const groupMember = { slug: "codex", name: "Codex", agent: "Codex", host: true, state: "idle", botAvatar: sampleAvatar };
  let detail = {
    id: gid,
    workspaceId: "workspace",
    name: "发布评审群",
    host: "codex",
    status: "idle",
    unreadMention: true,
    members: [groupMember],
    rounds: [
      {
        id: "r-1",
        sender: "我",
        text: "总结进展",
        sequential: false,
        summary: true,
        replies: [{ slug: "codex", name: "Codex", state: "completed", text: "全部绿灯", truncated: false }],
      },
    ],
  };
  const sends: unknown[] = [];
  const controls: unknown[] = [];
  const app = await open({
    width: 360, height: 700, clock: {},
    network: {
      [`GET ${directoryUrl}`]: { body: directory },
      [`GET ${workspaceUrl}`]: {
        body: {
          id: "workspace", name: "移动端", project: "yi-code", sessions: [],
          groups: [{
            id: gid, name: "发布评审群", memberCount: 1, hostName: "Codex",
            status: "idle", unreadMention: true, members: [groupMember],
          }],
        },
      },
      [`GET ${groupUrl}`]: () => ({ body: detail }),
      [`POST ${groupUrl}/messages`]: (request) => {
        sends.push(JSON.parse(request.body!));
        return { status: 201, body: { roundId: `r-${sends.length + 1}` } };
      },
      [`POST ${groupUrl}/control`]: (request) => {
        const body = JSON.parse(request.body!);
        controls.push(body);
        if (body.action === "read") detail = { ...detail, unreadMention: false };
        if (body.action === "rename") detail = { ...detail, name: body.name };
        return { body: { accepted: true } };
      },
      [`GET ${origin}/v1/providers`]: { body: providers },
    },
  });

  await app.waitFor("移动端");
  await app.press("label:移动端");
  await app.waitFor("发布评审群");
  await app.waitFor("@我");
  await app.press("label:群聊 发布评审群，1 人，有未读 @我");
  await app.waitFor("主持人汇总");
  await app.waitFor("全部绿灯");
  await app.waitUntil(() => controls.some((c) => JSON.stringify(c) === JSON.stringify({ action: "read" })));
  await app.press("label:@全体");
  await app.type("id:group-message-input", "同步进度");
  await app.press("label:发送群消息");
  await app.waitUntil(() => sends.length === 1);
  await app.press("label:@讨论");
  await app.type("id:group-message-input", "方案对比");
  await app.press("label:发送群消息");
  await app.waitUntil(() => sends.length === 2);
  await app.press("label:@Codex");
  await app.type("id:group-message-input", "检查脚本");
  await app.press("label:发送群消息");
  await app.waitUntil(() => sends.length === 3);
  await app.press("label:群成员与设置");
  await app.clear("label:群聊名称");
  await app.type("label:群聊名称", "核心评审群");
  await app.press("label:保存");
  await app.waitFor("群聊已重命名");
  expect(sends).toEqual([
    { text: "同步进度", mode: "all" },
    { text: "方案对比", mode: "discuss" },
    { text: "检查脚本", mode: "auto", to: "codex" },
  ]);
  expect(controls).toContainEqual({ action: "rename", name: "核心评审群" });
});

test("项目工作区查看流程图并一键交接 AI，目录管理定时任务启停与立即执行", async () => {
  const scheduleActions: unknown[] = [];
  const app = await open({
    width: 360, height: 700, clock: {},
    network: {
      [`GET ${directoryUrl}`]: {
        body: { ...directory, bots: [], canSchedule: true, scheduleCount: 1 },
      },
      [`GET ${origin}/v1/schedules`]: {
        body: {
          schedules: [{
            id: "sch-1", name: "每日巡检", enabled: true,
            triggerSummary: "每天 09:00", targetSummary: "yi-code / 移动端", runCount: 3,
          }],
        },
      },
      [`POST ${origin}/v1/schedules/sch-1`]: (request) => {
        const body = JSON.parse(request.body!);
        scheduleActions.push(body);
        return { body: { accepted: true, enabled: body.action === "enable", runId: body.action === "run" ? "run-1" : undefined } };
      },
      [`GET ${workspaceUrl}`]: { body: { id: "workspace", name: "移动端", project: "yi-code", sessions: [] } },
      [`GET ${workspaceUrl}/flowchart`]: {
        body: {
          workspaceId: "workspace",
          exists: true,
          demo: false,
          active: 0,
          activePage: "主流程",
          hasChanges: true,
          pages: [{
            index: 0,
            name: "主流程",
            active: true,
            source: "src/main.rs",
            hasChanges: true,
            nodes: [
              { id: "A", kind: "terminal", label: "启动", branches: [{ condition: "成功", to: "B" }] },
              { id: "B", kind: "step", label: "同步", branches: [] },
            ],
            mermaid: "flowchart TD\n  A([启动]) -->|成功| B[同步]",
            addedCount: 1,
            removedCount: 0,
            modifiedCount: 0,
            diff: "+ B[同步]",
          }],
          generatePrompt: "生成流程图",
          refinePrompt: "完善流程图",
          implementPrompt: "按变更实现",
        },
      },
      [`GET ${origin}/v1/providers`]: { body: providers },
      [`POST ${workspaceUrl}/sessions`]: (request) => {
        expect(JSON.parse(request.body!)).toEqual({ agent: "codex", name: "实现流程变更 · 主流程", text: "按变更实现" });
        return { status: 201, body: { id: "flow-ai" } };
      },
      [`GET ${workspaceUrl}/sessions/flow-ai`]: {
        body: { id: "flow-ai", name: "实现流程变更 · 主流程", agent: "Codex", status: "running", messages: [] },
      },
    },
  });

  await app.waitFor("移动端");
  await app.press("label:定时任务（1）");
  await app.waitFor("每日巡检");
  await app.press("label:暂停");
  await app.waitFor("已暂停「每日巡检」。");
  await app.press("label:立即执行");
  await app.waitFor("已触发「每日巡检」立即执行。");
  await app.press("label:返回目录");
  await app.press("label:移动端");
  await app.press("label:流程图");
  await app.waitFor("启动");
  await app.press("label:变更 Diff");
  await app.waitFor("+ B[同步]");
  await app.press("label:Mermaid");
  await app.waitFor("flowchart TD\n  A([启动]) -->|成功| B[同步]");
  await app.press("label:按变更实现");
  await app.waitFor("实现流程变更 · 主流程");
  expect(scheduleActions).toEqual([{ action: "disable" }, { action: "run" }]);
});
