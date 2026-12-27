import assert from 'node:assert/strict';
import { once } from 'node:events';
import { access, readFile } from 'node:fs/promises';
import { request } from 'node:http';
import { dirname } from 'node:path';
import { test } from 'node:test';
import { createGateway, parseOptions } from './server.mjs';
import { createYiClient } from './yi.mjs';

const workspace = 'test-workspace';
const areaPath = `/v1/workspaces/${workspace}`;
const sessionsPath = `${areaPath}/sessions`;
const id = `chat-${'1'.repeat(32)}`;
const foreignId = `chat-${'2'.repeat(32)}`;
const archivedId = `chat-${'3'.repeat(32)}`;
const newId = `chat-${'4'.repeat(32)}`;
const missingId = `chat-${'5'.repeat(32)}`;
const botId = `bot-${'6'.repeat(32)}`;
const token = 'A'.repeat(43);
const authorization = `Bearer ${token}`;
const info = { id: workspace, name: '移动端', project: 'D:\\code\\yi-code', directory: '不返回此字段' };
const own = { id, name: '本区会话', agent: 'Codex', status: 'awaiting_answer', workspace_id: workspace,
  can_steer: false, active_turn_id: null };
const bot = { ...own, id: botId, name: '本区 Bot', agent: 'OpenCode', status: 'ready' };
const foreign = { ...own, id: foreignId, name: '外区会话', workspace_id: 'other-workspace' };
const archived = { ...own, id: archivedId, status: 'archived', helper_for: id };

function rejectCli(error, code = 'rejected') {
  throw Object.assign(new Error('应忽略的子进程错误详情'), {
    code: 1,
    stdout: JSON.stringify({ ok: false, error, code }),
  });
}

async function setup(t, override, scope = { workspace }) {
  const calls = [];
  const files = [];
  const client = createYiClient({ yi: 'test-yi.exe', ...scope, async run(exe, args, options) {
    assert.equal(exe, 'test-yi.exe');
    assert.equal(args[0], '--json');
    assert.equal(options.shell, false);
    assert.equal(options.windowsHide, true);
    assert.ok(Object.keys(options.env).every((name) => !/^YI_CODE_(SESSION|WORKSPACE)_ID$/i.test(name)));
    const command = args.slice(1);
    calls.push(command);
    const fileIndex = command.indexOf('--file');
    if (fileIndex !== -1) {
      const path = command[fileIndex + 1];
      const text = (await readFile(path, 'utf8')).replace(/^\uFEFF/u, '');
      files.push({ path, text });
    }

    let result = await override?.(command, calls.length);
    if (result === undefined) {
      switch (command.slice(0, 2).join(' ')) {
        case 'provider models':
          result = [
            { agent: 'codex', name: 'Codex', enabled: true, available: true, config: null },
            { agent: 'disabled', name: '停用', enabled: false, available: true },
            { agent: 'missing', name: '不可用', enabled: true, available: false },
            { agent: 'pi', name: 'Pi', enabled: true, available: true, config: [
              { category: 'model', options: [{ value: 'vendor/test', label: '测试模型' }] },
              { category: 'thought_level', options: [{ value: 'high', label: '高' }] },
              { category: 'speed', options: [{ value: 'priority', label: '快速' }] },
              { category: 'mode', options: [{ value: 'full-access', label: '权限' }] },
            ] },
          ];
          break;
        case 'project list':
          result = [{ name: '工作台', workspace_ids: [workspace] }, { name: '外区项目', workspace_ids: [foreign.workspace_id] }];
          break;
        case 'workspace list':
          result = [info, { id: foreign.workspace_id, name: '开发' }];
          break;
        case 'session list':
          result = [own, bot, foreign, archived];
          break;
        case 'session read':
          result = [{ role: 'assistant', text: '你好', truncated: false }];
          break;
        case 'session connect':
          result = { accepted: true };
          break;
        case 'session new':
          result = { session_id: newId, workspace_id: workspace, message_id: 'message-1', state: 'queued' };
          break;
        case 'session send':
          result = { session_id: id, state: 'submitted', message_id: 'message-2' };
          break;
        default:
          throw new Error('测试收到了未知命令');
      }
    }
    return { stdout: JSON.stringify({ ok: true, result }) };
  } });
  const server = createGateway({ client, token });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise((resolve) => server.close(resolve)));
  const base = `http://127.0.0.1:${server.address().port}`;
  return {
    calls, files, base,
    api(path, options) {
      return fetch(base + path, {
        ...options,
        headers: { Authorization: authorization, ...options?.headers },
      });
    },
  };
}

function post(text, options) {
  return { method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify({ text, ...options }) };
}

async function expectError(response, status, message) {
  assert.equal(response.status, status);
  const payload = await response.json();
  assert.deepEqual(Object.keys(payload), ['error']);
  assert.match(payload.error, /[\p{Script=Han}]/u);
  if (message) assert.equal(payload.error, message);
}

test('只有有效令牌能调用业务接口，ArkWeb 可匿名预检', async (t) => {
  const { api, base, calls } = await setup(t);
  for (const value of [undefined, 'Basic abc', `Bearer ${'B'.repeat(43)}`, `Bearer ${token}extra`]) {
    const headers = value ? { Authorization: value } : {};
    const response = await fetch(`${base}/v1/workspaces`, { headers });
    assert.equal(response.headers.get('www-authenticate'), 'Bearer');
    await expectError(response, 401);
  }
  const preflight = await fetch(`${base}${sessionsPath}/${id}/messages`, {
    method: 'OPTIONS',
    headers: {
      Origin: 'null',
      'Access-Control-Request-Method': 'POST',
      'Access-Control-Request-Headers': 'authorization, content-type',
      'Access-Control-Request-Private-Network': 'true',
    },
  });
  assert.equal(preflight.status, 204);
  assert.equal(preflight.headers.get('access-control-allow-origin'), '*');
  assert.equal(preflight.headers.get('access-control-allow-methods'), 'POST');
  assert.equal(preflight.headers.get('access-control-allow-headers'), 'Authorization, Content-Type, X-Yi-Sync');
  assert.equal(preflight.headers.get('access-control-allow-private-network'), 'true');
  await expectError(await api(areaPath, { method: 'DELETE' }), 405);
  await expectError(await api('/v1/terminal', post('命令')), 404);
  assert.deepEqual(calls, []);
});

test('单区授权隐藏其他项目并拦截跨区读写', async (t) => {
  const { api, calls, files } = await setup(t);
  const result = await api('/v1/workspaces');
  assert.deepEqual(await result.json(), {
    projects: [{ name: '工作台', workspaces: [{ id: workspace, name: info.name, status: { pending: 1 } }] }],
  });
  const other = `/v1/workspaces/${foreign.workspace_id}`;
  await expectError(await api(other), 404);
  await expectError(await api(`${other}/sessions/${foreignId}`), 404);
  await expectError(await api(`${other}/sessions/${foreignId}/messages`, post('越区')), 404);
  await expectError(await api(`${other}/sessions`, post('越区')), 404);
  assert.deepEqual(calls, [['project', 'list'], ['workspace', 'list'], ['session', 'list', '--workspace', workspace]]);
  assert.deepEqual(files, []);
});

test('全部授权按桌面顺序列出同名项目、空项目和独立对话，刷新同步增删', async (t) => {
  const other = { id: foreign.workspace_id, name: '开发' };
  const scratch = { id: 'scratch', name: '对话' };
  const entries = [info, other, { ...scratch, scratch: true }];
  const { api } = await setup(t, ([resource]) => {
    if (resource === 'project') return [
      { name: 'yi-code', workspace_ids: [other.id], path: '不返回此字段' },
      { name: 'yi-code', workspace_ids: [workspace] },
      { name: '新项目', workspace_ids: [] },
    ];
    if (resource === 'workspace') return entries;
  }, { 'all-workspaces': true });
  const directory = async () => (await api('/v1/workspaces')).json();
  assert.deepEqual(await directory(), { projects: [
    { name: 'yi-code', workspaces: [{ ...other, status: { pending: 1 } }] },
    { name: 'yi-code', workspaces: [{ id: workspace, name: info.name, status: { pending: 1 } }] },
    { name: '新项目', workspaces: [] },
    { name: '未关联项目', workspaces: [scratch] },
  ] });
  entries.splice(1, 1);
  assert.deepEqual((await directory()).projects[0].workspaces, []);
});

test('目录汇总工作区的待处理、进行中和未读计数，跳过归档与空闲会话，并传递活跃时间与失败原因', async (t) => {
  const updatedAt = '2026-12-25T18:30:00+08:00';
  const sessions = [
    { ...own, status: 'running', updated_at: updatedAt },
    { ...bot, status: 'unread', updated_at: updatedAt },
    { ...own, id: `chat-${'a'.repeat(32)}`, status: 'failed', error: '  连接超时  ' },
    { ...own, id: `chat-${'b'.repeat(32)}`, status: 'ready', error: '不应透出非失败错误' },
    { ...own, id: `chat-${'c'.repeat(32)}`, status: 'queued' },
    archived,
    foreign,
  ];
  const { api } = await setup(t, ([resource, action]) => {
    if (resource === 'session' && action === 'list') return sessions;
  });
  const directory = await (await api('/v1/workspaces')).json();
  assert.deepEqual(directory.projects[0].workspaces[0].status, { running: 2, unread: 1, pending: 1 });
  const detail = await (await api(areaPath)).json();
  assert.deepEqual(detail.sessions.find((s) => s.id === id), {
    id, name: own.name, agent: own.agent, status: 'running', updatedAt,
  });
  assert.deepEqual(detail.sessions.find((s) => s.id === `chat-${'a'.repeat(32)}`), {
    id: `chat-${'a'.repeat(32)}`, name: own.name, agent: own.agent, status: 'failed', error: '连接超时',
  });
  assert.equal(detail.sessions.find((s) => s.id === `chat-${'b'.repeat(32)}`).error, undefined);
});

test('已读接口按工作区隔离并调用 session mark-read 更新状态', async (t) => {
  const unread = { ...own, status: 'unread' };
  const { api, base, calls } = await setup(t, ([, action, target]) => {
    if (action === 'list') return [unread, foreign, archived];
    if (action === 'mark-read') {
      unread.status = 'ready';
      return { id: target, status: 'ready', cleared: true };
    }
  });
  const readPath = `${sessionsPath}/${id}/read`;
  await expectError(await fetch(base + readPath, taskPost({})), 401);
  await expectError(await api(readPath, taskPost({ extra: true })), 400);
  await expectError(await api(readPath.replace(workspace, 'other-workspace'), taskPost({})), 404);
  await expectError(await api(readPath.replace(id, foreignId), taskPost({})), 404);
  await expectError(await api(readPath.replace(id, archivedId), taskPost({})), 404);
  const response = await api(readPath, taskPost({}));
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), { id, status: 'ready' });
  assert.deepEqual(calls.at(-1), ['session', 'mark-read', id]);
});

test('并发打开工作区互不影响，分叉和计划会话可读，写入按路径核验归属', async (t) => {
  const other = foreign.workspace_id;
  const otherArea = `/v1/workspaces/${other}`;
  const otherSessions = `${otherArea}/sessions`;
  const fork = { ...foreign, id: `fork-${'8'.repeat(32)}` };
  const scheduled = { ...foreign, id: `sched-${'9'.repeat(32)}` };
  const { api, calls } = await setup(t, ([resource, action, target]) => {
    if (resource !== 'session') return;
    if (action === 'list') return [own, foreign, fork, scheduled];
    if (action === 'new') return { session_id: newId, workspace_id: target, message_id: 'msg' };
    if (action === 'send') return { session_id: target, state: 'queued' };
  }, { 'all-workspaces': true });
  for (const alias of ['--help', '%2F', 'a?b', 'a/other']) {
    await expectError(await api(`/v1/workspaces/${alias}/sessions`, post('测试')), 404);
  }
  assert.deepEqual(calls, []);
  const results = await Promise.all([areaPath, otherArea].map(async path => (await api(path)).json()));
  assert.deepEqual(results.map(area => area.sessions.map(s => s.id)), [[id], [foreignId, fork.id, scheduled.id]]);
  for (const entry of [fork, scheduled]) {
    assert.equal((await api(`${otherSessions}/${entry.id}`)).status, 200);
  }
  await expectError(await api(`${otherSessions}/${id}/messages`, post('跨区')), 404);
  assert.equal((await api(`${otherSessions}/${foreignId}/messages`, post('发送'))).status, 200);
  assert.equal((await api(otherSessions, post('创建', { agent: 'codex' }))).status, 201);
  const writes = calls.filter(([, action]) => action === 'new' || action === 'send');
  assert.deepEqual(writes.map(call => call.slice(0, 3)), [['session', 'send', foreignId], ['session', 'new', other]]);
});

test('工作区列表只返回固定工作区的未归档会话和约定字段', async (t) => {
  const { api, calls } = await setup(t);
  const response = await api(areaPath, { headers: { Origin: 'null' } });
  assert.equal(response.status, 200);
  assert.equal(response.headers.get('access-control-allow-origin'), '*');
  assert.equal(response.headers.get('cache-control'), 'no-store');
  assert.deepEqual(await response.json(), {
    id: workspace, name: info.name, project: '工作台',
    sessions: [
      { id, name: own.name, agent: own.agent, status: own.status },
      { id: botId, name: bot.name, agent: bot.agent, status: bot.status },
    ],
  });
  assert.deepEqual(calls, [['project', 'list'], ['workspace', 'list'], ['session', 'list', '--workspace', workspace]]);
});

test('详情和发送拒绝外区、归档、未知与非工作台会话 ID', async (t) => {
  const { api, calls, files } = await setup(t);
  for (const badId of [foreignId, archivedId, missingId]) {
    await expectError(await api(`${sessionsPath}/${badId}`), 404, '找不到指定会话');
    await expectError(await api(`${sessionsPath}/${badId}/messages`, post('不能泄露')), 404, '找不到指定会话');
  }
  for (const alias of ['550e8400-e29b-41d4-a716-446655440000', '--help', '%2F', `${id}?workspace=other`]) {
    await expectError(await api(`${sessionsPath}/${alias}`), 404);
  }
  assert.deepEqual(calls, Array.from({ length: 6 }, () => ['session', 'list', '--workspace', workspace]));
  assert.deepEqual(files, []);
});

test('已有历史直接读取，保留最近 60 条用户和助手消息及 CLI 状态', async (t) => {
  const history = Array.from({ length: 65 }, (_, index) => ({
    role: index % 2 ? 'assistant' : 'user', text: `第 ${index} 条`, truncated: index === 64,
  }));
  history[64].timestamp = '2026-12-24T19:33:20+08:00';
  const { api, calls } = await setup(t, ([, operation]) => {
    if (operation === 'read') return [...history, { role: 'tool', text: '内部消息' }];
  });
  const response = await api(`${sessionsPath}/${id}`);
  assert.equal(response.status, 200);
  assert.deepEqual(await response.json(), {
    id, name: own.name, agent: own.agent, status: own.status, messages: history.slice(-60),
  });
  assert.deepEqual(calls, [
    ['session', 'list', '--workspace', workspace], ['session', 'read', id, '--limit', '60'],
  ]);
});

test('未加载历史时只连接一次，每次详情请求重新获取状态', async (t) => {
  const { api, calls } = await setup(t, ([, operation], count) => {
    if (operation === 'read' && count === 2) rejectCli('会话历史尚未加载且无本地缓存，请先执行 session connect', 'history_not_loaded');
    if (operation === 'read' && count === 4) rejectCli('会话正在连接或加载历史', 'history_loading');
    if (operation === 'list' && count > 1) return [{ ...own, status: 'ready' }];
  });
  const response = await api(`${sessionsPath}/${id}`);
  assert.equal(response.status, 200);
  const result = await response.json();
  assert.equal(result.status, own.status);
  assert.deepEqual(result.messages, [{ role: 'assistant', text: '你好', truncated: false }]);
  const next = await api(`${sessionsPath}/${id}`);
  assert.equal((await next.json()).status, 'ready');
  assert.deepEqual(calls.map((command) => command[1]), ['list', 'read', 'connect', 'read', 'read', 'list', 'read']);
});

const tasksPath = `${sessionsPath}/${id}/tasks`;
const firstMessage = '2054ec62-84f4-4fdc-9f3e-1892de57f510';
const secondMessage = '2054ec62-84f4-4fdc-9f3e-1892de57f511';
const taskPost = body => ({ method: 'POST', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body) });

const configPath = `${sessionsPath}/${id}/config`;
const model = { key: 'model', category: 'model', current: 'auto/fast', options: [
  { value: 'auto/fast', label: '快速模型' }, { value: 'auto/deep', label: '深度模型' },
] };
const mode = { key: 'permission_mode', category: 'mode', current: 'ask', options: [{ value: 'full-access', label: '权限' }] };

test('已有会话配置按工作区隔离，只接受工作台当前提供的精确选项，返回模型联动后的参数', async t => {
  const details = { ...own, status: 'ready', config: [model, mode] };
  const { api, base, calls } = await setup(t, ([, action, target, flag]) => {
    if (action === 'show') return details;
    if (action === 'config') {
      assert.equal(flag, '--model=auto/deep');
      const effort = { key: 'reasoning_effort', category: 'thought_level', current: 'high', options: [{ value: 'high', label: '高' }] };
      return { accepted: true, session_id: target, status: 'ready', config: [{ ...model, current: 'auto/deep' }, mode, effort] };
    }
  });
  await expectError(await fetch(base + configPath), 401);
  await expectError(await api(configPath.replace(workspace, 'other')), 404);
  for (const other of [foreignId, archivedId]) await expectError(await api(configPath.replace(id, other)), 404);
  assert.equal(calls.some(([, action]) => action === 'show'), false);
  const state = await (await api(configPath)).json();
  assert.equal(state.editable, true);
  assert.deepEqual(state.fields, [{ field: 'model', current: 'auto/fast', options: [
    { value: 'auto/fast', title: '快速模型' }, { value: 'auto/deep', title: '深度模型' },
  ] }]);
  const change = { version: state.version, field: 'model', value: 'auto/deep' };
  for (const invalid of [null, { ...change, mode: 'ask' }, { ...change, field: 'mode' }, { ...change, field: '__proto__' },
    { ...change, value: 'a\0b' }, { action: 'connect', id }]) {
    await expectError(await api(configPath, taskPost(invalid)), 400);
  }
  await expectError(await api(configPath, taskPost({ ...change, value: 'deep' })), 409);
  await expectError(await api(configPath.replace(id, foreignId), taskPost(change)), 404);
  details.workspace_id = 'other';
  await expectError(await api(configPath, taskPost(change)), 404);
  details.workspace_id = workspace;
  details.config = [model, { ...mode, key: 'MODEL' }];
  await expectError(await api(configPath, taskPost(change)), 409);
  details.config = [{ ...model, current: 'auto/deep' }];
  await expectError(await api(configPath, taskPost(change)), 409);
  details.config = [model, mode];
  const result = await (await api(configPath, taskPost(change))).json();
  assert.notEqual(result.version, state.version);
  assert.deepEqual(result.fields.map(item => [item.field, item.current]), [['model', 'auto/deep'], ['effort', 'high']]);
  assert.deepEqual(calls.filter(([, action]) => action === 'config'), [['session', 'config', id, '--model=auto/deep']]);
});

test('离线会话显式连接，运行时只读，配置提交互斥并核验工作台回执', async t => {
  const details = { ...own, status: 'offline' };
  const started = Promise.withResolvers();
  const finish = Promise.withResolvers();
  let writes = 0;
  const { api, calls } = await setup(t, async ([, action]) => {
    if (action === 'show') return details;
    if (action === 'connect') {
      details.status = 'running';
      details.config = [model];
      return { accepted: true };
    }
    if (action === 'config') {
      if (++writes === 1) {
        started.resolve();
        await finish.promise;
      }
      return { accepted: true, session_id: writes === 1 ? foreignId : id, config: [model], status: 'ready' };
    }
  });
  const offline = await (await api(configPath)).json();
  assert.deepEqual(offline.fields, []);
  assert.equal(offline.editable, false);
  const running = await (await api(configPath, taskPost({ action: 'connect' }))).json();
  assert.equal(running.editable, false);
  assert.equal(running.status, 'running');
  const change = version => api(configPath, taskPost({ version, field: 'model', value: 'auto/deep' }));
  await expectError(await change(running.version), 409);
  details.status = 'ready';
  const { version } = await (await api(configPath)).json();
  const request = change(version);
  await started.promise;
  try {
    await expectError(await change(version), 409);
    await expectError(await api(`${sessionsPath}/${id}/archive`, taskPost({ action: 'archive' })), 409);
  } finally {
    finish.resolve();
  }
  await expectError(await request, 502);
  await expectError(await change(version), 409, '工作台未确认该选项，请刷新配置');
  assert.equal(calls.filter(([, action]) => action === 'connect').length, 1);
});

test('归档列表按工作区隔离，归档和恢复分别核实状态、归属及 CLI 回执', async t => {
  const { api, calls, base } = await setup(t, ([, action, target]) => {
    if (action === 'archive') return { archived: [target], skipped: [] };
    if (action === 'restore') return { applied: true, warning: '会话已恢复，清理协助结果失败' };
  });
  const path = `${sessionsPath}/${botId}/archive`;
  const change = action => taskPost({ action });
  await expectError(await fetch(base + path, change('archive')), 401);
  await expectError(await api('/v1/workspaces/other-workspace/archived'), 404);
  await expectError(await api(path.replace(workspace, 'other-workspace'), change('archive')), 404);
  await expectError(await api(path, change('delete')), 400);
  await expectError(await api(path, taskPost({ action: 'restore', id })), 400);
  assert.deepEqual(calls, []);
  const result = await (await api(`${areaPath}/archived`)).json();
  assert.deepEqual(result.sessions, [{ id: archivedId, name: archived.name, agent: archived.agent, status: 'archived', helper: true }]);
  assert.deepEqual(calls.at(-1), ['session', 'list', '--workspace', workspace, '--archived']);
  await expectError(await api(path, change('restore')), 404);
  await expectError(await api(path.replace(botId, archivedId), change('archive')), 404);
  await expectError(await api(path.replace(botId, foreignId), change('archive')), 404);
  assert.deepEqual(await (await api(path, change('archive'))).json(), { id: botId, archived: true });
  assert.deepEqual(await (await api(path.replace(botId, archivedId), change('restore'))).json(), {
    id: archivedId, archived: false, warning: '会话已恢复，清理协助结果失败',
  });
  assert.deepEqual(calls.filter(([, action]) => ['archive', 'restore'].includes(action)), [
    ['session', 'archive', botId], ['session', 'restore', archivedId],
  ]);
});

test('归档跳过不报成功，隐藏内部错误，拒绝错误回执和重复提交', async t => {
  const started = Promise.withResolvers();
  const finish = Promise.withResolvers();
  let attempts = 0;
  const { api } = await setup(t, ([, action]) => {
    if (action === 'restore') return { applied: false };
    if (action !== 'archive') return;
    attempts++;
    if (attempts === 1) {
      started.resolve();
      return finish.promise;
    }
    if (attempts === 2) return { archived: [], skipped: [{ id, reason: 'private' }] };
    return { archived: [foreignId], skipped: [] };
  });
  const archive = () => api(`${sessionsPath}/${id}/archive`, taskPost({ action: 'archive' }));
  const first = archive();
  await started.promise;
  try {
    await expectError(await archive(), 409);
  } finally {
    finish.resolve({ archived: [], skipped: [{ id, reason: '有未发送的草稿或附件' }] });
  }
  await expectError(await first, 409, '无法归档，有未发送的草稿或附件');
  await expectError(await archive(), 409, '无法归档，会话状态已变化，请刷新后重试');
  await expectError(await archive(), 502);
  await expectError(await api(`${sessionsPath}/${archivedId}/archive`, taskPost({ action: 'restore' })), 502);
});

test('任务面板只返回队列摘要，按 ID 执行操作并核验回执', async t => {
  const turn = '2054ec62-84f4-4fdc-9f3e-1892de57f512';
  const session = { ...own, status: 'running', queue_count: 2, can_steer: true, active_turn_id: turn };
  const { api, calls } = await setup(t, ([group, action, , message]) => {
    if (group !== 'session') return;
    if (action === 'list') return [session];
    if (action === 'queue') return [
      { id: firstMessage, text: '检查', files: [{ path: 'private' }] },
      { id: secondMessage, text: '测试' },
    ];
    if (action === 'open') return { applied: true };
    return { message_id: message, accepted: true };
  });
  assert.equal((await (await api(areaPath)).json()).sessions[0].queued, 2);
  const read = async () => (await api(tasksPath)).json();
  const state = await read();
  assert.deepEqual(state.queue[0], { id: firstMessage, text: '检查', attachments: 1, notification: false });
  for (const action of ['move-to-front', 'steer', 'dequeue']) {
    const response = await api(tasksPath, taskPost({ action, version: state.version, message: secondMessage }));
    assert.deepEqual(await response.json(), { accepted: true });
    assert.deepEqual(calls.at(-1), ['session', action, id, secondMessage, ...(action === 'steer' ? ['--turn', turn] : [])]);
  }
  for (const [status, action] of [['running', 'cancel'], ['awaiting_answer', 'open'], ['queued', 'resume']]) {
    session.status = status;
    const { version } = await read();
    assert.equal((await api(tasksPath, taskPost({ action, version }))).status, 200);
    assert.deepEqual(calls.at(-1), ['session', action, id]);
  }
});

test('插话绑定能力和轮次，拒绝过期、待处理和并发请求，保留原队列', async t => {
  const firstTurn = '2054ec62-84f4-4fdc-9f3e-1892de57f512';
  const secondTurn = '2054ec62-84f4-4fdc-9f3e-1892de57f513';
  const session = { ...own, status: 'running', can_steer: true, active_turn_id: firstTurn };
  const started = Promise.withResolvers();
  const finish = Promise.withResolvers();
  const { api, calls } = await setup(t, async ([, action, , message, , turn]) => {
    if (action === 'list') return [session];
    if (action === 'show') return { ...session, approvals: [] };
    if (action === 'queue') return [{ id: secondMessage, text: '保留消息' }];
    if (action === 'steer') {
      started.resolve();
      await finish.promise;
      if (turn !== session.active_turn_id) rejectCli('指定轮次已过期，请重新读取会话', 'stale_turn');
      return { message_id: message, accepted: true };
    }
  });
  const read = async () => (await api(tasksPath)).json();
  const steer = state => api(tasksPath, taskPost({ action: 'steer', version: state.version, message: secondMessage }));
  const original = await read();
  assert.equal(original.canSteer, true);
  assert.equal(original.activeTurnId, firstTurn);
  session.can_steer = false;
  const unsupported = await read();
  assert.notEqual(unsupported.version, original.version);
  await expectError(await steer(unsupported), 409);
  session.can_steer = true;
  session.active_turn_id = null;
  await expectError(await steer(await read()), 409);
  session.active_turn_id = secondTurn;
  await expectError(await steer(original), 409);
  for (const status of ['awaiting_approval', 'awaiting_answer']) {
    session.status = status;
    await expectError(await steer(await read()), 409);
  }
  session.status = 'running';
  assert.ok(calls.every(([, action]) => ['list', 'show', 'queue'].includes(action)));
  const current = await read();
  const first = steer(current);
  await started.promise;
  try {
    await expectError(await steer(current), 409);
    await expectError(await api(tasksPath, taskPost({ action: 'cancel', version: current.version })), 409);
    await expectError(await api(`${sessionsPath}/${id}/archive`, taskPost({ action: 'archive' })), 409);
  } finally {
    session.active_turn_id = firstTurn;
    finish.resolve();
  }
  await expectError(await first, 409, '指定轮次已过期，请重新读取会话');
  assert.deepEqual((await read()).queue, original.queue);
  assert.deepEqual(calls.filter(([, action]) => action === 'steer'), [
    ['session', 'steer', id, secondMessage, '--turn', secondTurn],
  ]);
});

test('拒绝越区、无授权、任意命令、过期任务以及操作协作通知', async t => {
  const session = { ...own, status: 'running', updated_at: '10:00' };
  const { api, calls, base } = await setup(t, ([, action]) => {
    if (action === 'list') return [session];
    if (action === 'queue') return [{ id: firstMessage, text: '通知', notification: true }];
  });
  const { version } = await (await api(tasksPath)).json();
  const cancel = taskPost({ action: 'cancel', version });
  assert.equal((await fetch(base + tasksPath, cancel)).status, 401);
  await expectError(await api(tasksPath.replace(workspace, 'outside'), cancel), 404);
  await expectError(await api(tasksPath.replace(id, foreignId), cancel), 404);
  for (const body of [{ action: 'approve' }, { action: 'delete' }, { action: 'dequeue', message: '--help' },
    { action: 'cancel', extra: true }, { action: 'dequeue' }]) {
    await expectError(await api(tasksPath, taskPost({ version, ...body })), 400);
  }
  for (const message of [firstMessage, secondMessage]) {
    await expectError(await api(tasksPath, taskPost({ action: 'dequeue', version, message })), 409);
  }
  session.updated_at = '10:01';
  await expectError(await api(tasksPath, cancel), 409);
  assert.ok(calls.every(([, action]) => ['list', 'queue'].includes(action)));
});

test('待审批任务只显示标题，同一会话的并发操作只提交一次', async t => {
  const session = { ...own, status: 'awaiting_approval' };
  const started = Promise.withResolvers();
  const finish = Promise.withResolvers();
  const { api, calls } = await setup(t, ([, action]) => {
    if (action === 'list') return [session];
    if (action === 'queue') return [];
    if (action === 'show') return { ...session, approvals: [{ tool_call: { title: '修改文件', rawInput: 'private' } }] };
    if (action === 'cancel') {
      started.resolve();
      return finish.promise;
    }
  });
  const snapshot = await (await api(tasksPath)).json();
  assert.deepEqual(snapshot.approvals, ['修改文件']);
  assert.ok(!JSON.stringify(snapshot).includes('private'));
  const cancel = () => api(tasksPath, taskPost({ action: 'cancel', version: snapshot.version }));
  const first = cancel();
  await started.promise;
  try {
    await expectError(await cancel(), 409);
  } finally {
    finish.resolve({ accepted: true });
  }
  assert.equal((await first).status, 200);
  assert.equal(calls.filter(([, action]) => action === 'cancel').length, 1);
});

test('智能体目录限定可用项，空会话使用指定配置，拒绝越权及过期选项', async (t) => {
  const { api, calls, files, base } = await setup(t, ([, action]) => {
    if (action === 'new') return { session_id: newId, workspace_id: workspace };
  });
  await expectError(await fetch(`${base}/v1/providers`), 401);
  assert.deepEqual(await (await api('/v1/providers')).json(), [
    { agent: 'codex', name: 'Codex', model: [], effort: [], speed: [] },
    { agent: 'pi', name: 'Pi', model: [{ value: 'vendor/test', title: '测试模型' }],
      effort: [{ value: 'high', title: '高' }], speed: [{ value: 'priority', title: '快速' }] },
  ]);
  const options = { agent: 'pi', model: 'vendor/test', name: '--help', effort: 'high', speed: 'priority' };
  for (const invalid of [{ permission: 'full-access' }, { agent: 'disabled' }, { speed: 'other' }, { model: 'test' },
    { agent: 'codex' }, { name: '长'.repeat(81) }, { effort: null }, { text: ' ' }]) {
    await expectError(await api(sessionsPath, post(undefined, { ...options, ...invalid })), 400);
  }
  assert.equal((await api(sessionsPath, post(undefined, options))).status, 201);
  assert.deepEqual(calls.filter(([, action]) => action === 'new'), [[
    'session', 'new', workspace, '--standalone', '--agent=pi', '--name=--help', '--model=vendor/test', '--effort=high', '--speed=priority',
  ]]);
  assert.deepEqual(files, []);
});

test('创建固定工作区的 Codex 会话和发送只通过临时文件传文本', async (t) => {
  const { api, calls, files } = await setup(t);
  const text = '\uFEFF第一行\n--help & 中文 🔒\n';
  const created = await api(sessionsPath, post(text, { agent: 'codex' }));
  assert.equal(created.status, 201);
  assert.deepEqual(await created.json(), { id: newId });
  const sent = await api(`${sessionsPath}/${id}/messages`, post(text));
  assert.equal(sent.status, 200);
  assert.deepEqual(await sent.json(), { state: 'submitted' });
  assert.deepEqual(calls, [
    ['provider', 'models'],
    ['session', 'new', workspace, '--standalone', '--agent=codex', '--file', files[0].path],
    ['session', 'list', '--workspace', workspace],
    ['session', 'send', id, '--file', files[1].path],
  ]);
  for (const file of files) {
    assert.equal(file.text, text);
    await assert.rejects(access(dirname(file.path)), { code: 'ENOENT' });
  }
});

test('CLI 出错时会清理文件，返回中文错误且隐藏底层详情', async (t) => {
  const { api, files } = await setup(t, ([, operation]) => {
    if (operation === 'new') rejectCli('供应商当前不可用', 'provider_unavailable');
    if (operation === 'send') rejectCli('含有内部路径和消息内容的工作台错误');
  });
  await expectError(await api(sessionsPath, post('测试', { agent: 'codex' })), 503, '会话供应商暂不可用');
  await expectError(await api(`${sessionsPath}/${id}/messages`, post('测试')), 502, '工作台未能完成操作');
  assert.equal(files.length, 2);
  for (const file of files) await assert.rejects(access(dirname(file.path)), { code: 'ENOENT' });
});

test('验证 UTF-8 JSON、禁止额外字段并限制定长和分块请求体', async (t) => {
  const { api, base, calls } = await setup(t);
  const headers = { 'Content-Type': 'application/json' };
  for (const body of ['{', 'null', '[]', '{"text":"  "}', '{"text":1}', '{"text":"测试","command":"status"}',
    '{"text":"\\ud800"}', Buffer.from([0xff])]) {
    await expectError(await api(sessionsPath, { method: 'POST', headers, body }), 400);
  }
  await expectError(await api(sessionsPath, { method: 'POST', body: '测试' }), 415);
  await expectError(await api(sessionsPath, post('中'.repeat(22_000))), 413);

  const oversized = await new Promise((resolve, reject) => {
    const req = request(`${base}${sessionsPath}`, { method: 'POST', headers: { ...headers, Authorization: authorization } },
      (response) => {
        let body = '';
        response.setEncoding('utf8').on('data', (chunk) => { body += chunk; });
        response.on('end', () => resolve({ status: response.statusCode, body }));
      });
    req.on('error', reject);
    req.write('x'.repeat(32 * 1024));
    req.end('x'.repeat(32 * 1024 + 1));
  });
  assert.equal(oversized.status, 413);
  assert.deepEqual(JSON.parse(oversized.body), { error: '请求体超过 64 KiB' });
  assert.deepEqual(calls, []);
});

test('启动默认回环，其他监听地址要求一对 TLS 参数', () => {
  const args = ['--workspace', workspace, '--yi', 'yi.exe'];
  assert.throws(() => parseOptions(['--yi', 'yi.exe']), /--all-workspaces/);
  assert.throws(() => parseOptions([...args, '--all-workspaces']), /--all-workspaces/);
  assert.equal(parseOptions(['--all-workspaces', '--yi', 'yi.exe'])['all-workspaces'], true);
  assert.equal(parseOptions(args).host, '127.0.0.1');
  assert.equal(parseOptions(args).port, 8787);
  assert.equal(parseOptions([...args, '--host', 'localhost']).host, '127.0.0.1');
  assert.equal(parseOptions([...args, '--host', '::1']).host, '::1');
  for (const host of ['0.0.0.0', '::', '192.168.1.8', 'mobile.example.test']) {
    assert.throws(() => parseOptions([...args, '--host', host]), /非回环地址必须使用 HTTPS/u);
  }
  assert.throws(() => parseOptions([...args, '--cert', 'cert.pem']), /同时指定 --cert 和 --key/u);
  const tls = parseOptions([...args, '--host', '0.0.0.0', '--cert', 'cert.pem', '--key', 'key.pem', '--port', '9443']);
  assert.deepEqual([tls.host, tls.port, tls.cert, tls.key], ['0.0.0.0', 9443, 'cert.pem', 'key.pem']);
});

test('页面订阅共用引擎流，忽略重复帧，按游标增量下发并在回包前复查授权', async t => {
  const { PassThrough } = await import('node:stream');
  const stream = new PassThrough({ objectMode: true });
  let starts = 0;
  let valid = true;
  const client = {
    watchPage({ workspace: wid, session }, signal) {
      assert.equal(wid, workspace);
      assert.equal(session, id);
      starts++;
      signal.addEventListener('abort', () => stream.destroy());
      return stream;
    },
  };
  const server = createGateway({ client, pairing: { accepts: () => valid } });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => {
    server.close();
    server.closeAllConnections();
  });
  const url = `http://127.0.0.1:${server.address().port}${sessionsPath}/${id}`;
  const load = cursor => fetch(url, { headers: { authorization, 'X-Yi-Sync': cursor }, signal: AbortSignal.timeout(2500) });
  const message = text => ({ role: 'assistant', text, truncated: false });
  const initial = { id, messages: Array.from({ length: 60 }, (_, i) => message('消息' + i)) };
  stream.write(initial);
  const first = await (await load('start')).json();
  const other = await (await load('start')).json();
  assert.equal(starts, 1);
  assert.equal(first.cursor, other.cursor);
  const pending = load(first.cursor);
  stream.write(initial);
  const advanced = [...initial.messages.slice(1), message('新')];
  stream.write({ id, messages: advanced });
  const delta = await (await pending).json();
  assert.equal(delta.base, first.cursor);
  assert.equal(delta.drop, 1);
  assert.equal(delta.keep, 59);
  assert.deepEqual(delta.messages, [message('新')]);
  stream.write({ id, messages: [...advanced.slice(0, -1), message('新回复')] });
  const tail = await (await load(delta.cursor)).json();
  assert.equal(tail.keep, 59);
  assert.equal(tail.append, '回复');
  assert.deepEqual(tail.messages, []);
  const reset = await (await load(first.cursor)).json();
  assert.equal(reset.base, undefined);
  assert.equal(reset.messages.length, 60);
  const arrived = once(server, 'request');
  const revoked = load(tail.cursor);
  await arrived;
  valid = false;
  stream.write({ id, messages: [message('撤销后的内容')] });
  await expectError(await revoked, 401);
});

test('订阅拒绝无效游标、越区访问和已归档会话', async t => {
  const { api, calls } = await setup(t);
  const headers = { 'X-Yi-Sync': 'start' };
  await expectError(await api(areaPath, { headers: { 'X-Yi-Sync': 'invalid' } }), 400);
  await expectError(await api('/v1/workspaces/other-workspace', { headers }), 404);
  assert.equal(calls.length, 0);
  await expectError(await api(sessionsPath + '/' + foreignId, { headers }), 404);
  await expectError(await api(sessionsPath + '/' + archivedId, { headers }), 404);
  assert.ok(calls.every(args => args[1] === 'list'));
});
