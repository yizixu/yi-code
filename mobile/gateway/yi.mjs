import { createInterface } from 'node:readline';
import { execFile, spawn } from 'node:child_process';
import { createHash } from 'node:crypto';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';

export const sessionIdPattern = /^[a-z]+-[0-9a-f]{32}$/u;
const workspaceIdPattern = /^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$/u;
const scratchGroup = '未关联项目';
const messageLimit = 60;
const parameters = { model: 'model', effort: 'thought_level', speed: 'speed' };
const creationFields = new Set(['agent', 'name', 'text', ...Object.keys(parameters)]);
const uuidPattern = /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/u;
const queueActions = new Set(['dequeue', 'move-to-front', 'steer']);
const sessionActions = new Set(['resume', 'cancel', 'open']);

export class GatewayError extends Error {
  constructor(status, message) {
    super(message);
    this.status = status;
  }
}

class CliRejection extends Error {
  constructor(code) {
    super(code);
    this.code = code;
  }
}

function invalidResponse() {
  return new GatewayError(502, '工作台返回了无效数据');
}

function translateError(error) {
  if (!(error instanceof CliRejection)) return error;
  switch (error.code) {
    case 'workspace_not_found': return new GatewayError(404, '找不到指定工作区');
    case 'session_not_found': return new GatewayError(404, '找不到指定会话');
    case 'provider_unavailable': return new GatewayError(503, '会话供应商暂不可用');
    case 'stale_turn': return new GatewayError(409, '指定轮次已过期，请重新读取会话');
    case 'conflict': return new GatewayError(409, '任务或队列状态已变化，请刷新后确认');
    case 'busy': return new GatewayError(503, '工作台正忙，请稍后重试');
    case 'disconnected': return new GatewayError(503, '工作台连接已断开');
    case 'timeout': return new GatewayError(504, '等待工作台响应超时');
    case 'unsupported': return new GatewayError(409, '当前宿主不支持此操作');
    case 'forbidden': return new GatewayError(403, '当前会话无权执行此操作');
  }
  return new GatewayError(502, '工作台未能完成操作');
}

function sessionSummary(session) {
  if (![session?.id, session?.name, session?.agent, session?.status]
    .every((value) => typeof value === 'string') || !sessionIdPattern.test(session.id)) {
    throw invalidResponse();
  }
  const { id, name, agent, status } = session;
  const summary = { id, name, agent, status };
  if (status === 'archived' && session.helper_for) summary.helper = true;
  if (Number.isSafeInteger(session.queue_count) && session.queue_count > 0) summary.queued = session.queue_count;
  if (typeof session.updated_at === 'string' && Number.isFinite(Date.parse(session.updated_at))) {
    summary.updatedAt = session.updated_at;
  }
  if (status === 'failed' && typeof session.error === 'string' && session.error.trim()) {
    summary.error = session.error.trim().slice(0, 200);
  }
  return summary;
}

function workspaceStatusBucket(status) {
  switch (status) {
    case 'awaiting_approval':
    case 'awaiting_answer':
    case 'failed':
      return 'pending';
    case 'running':
    case 'connecting':
    case 'queued':
    case 'submitted':
      return 'running';
    case 'unread':
      return 'unread';
    default:
      return null;
  }
}

function aggregateWorkspaceStatus(sessions, restrictedId) {
  const counts = new Map();
  for (const session of sessions) {
    if (!session || session.status === 'archived' || typeof session.workspace_id !== 'string') continue;
    if (restrictedId && session.workspace_id !== restrictedId) continue;
    const bucket = workspaceStatusBucket(session.status);
    if (!bucket) continue;
    let entry = counts.get(session.workspace_id);
    if (!entry) {
      entry = {};
      counts.set(session.workspace_id, entry);
    }
    entry[bucket] = (entry[bucket] ?? 0) + 1;
  }
  return counts;
}

function choices(slot) {
  if (!slot) return [];
  if (!Array.isArray(slot.options)) throw invalidResponse();
  return slot.options.map(option => {
    if (typeof option?.value !== 'string' || !option.value || typeof option.label !== 'string') throw invalidResponse();
    return { value: option.value, title: option.label };
  });
}

function configSnapshot(session, config = []) {
  if (!Array.isArray(config)) throw invalidResponse();
  const { id, name, agent, status } = sessionSummary(session);
  const fields = [];
  for (const [field, category] of Object.entries(parameters)) {
    const slot = config.find(item => item?.category === category);
    const options = choices(slot);
    if (!options.length) continue;
    if (typeof slot.current !== 'string') throw invalidResponse();
    // CLI 优先匹配供应商原始 key，再解析 model / effort / speed 别名。
    if (config.some(item => item?.key?.toLowerCase() === field && item.category !== category)) continue;
    fields.push({ field, current: slot.current, options });
  }
  const editable = fields.length > 0 && ['ready', 'unread'].includes(status);
  const version = createHash('sha256').update(JSON.stringify([id, agent, status, fields])).digest('hex');
  return { id, name, agent, status, version, fields, editable };
}

function queueEntry(item) {
  if (typeof item?.id !== 'string' || !uuidPattern.test(item.id) || typeof item.text !== 'string') {
    throw invalidResponse();
  }
  const { id, text, images, files, contexts, notification } = item;
  const attachments = [images, files, contexts].reduce((count, list) => count + (list?.length ?? 0), 0);
  return { id, text: text.length > 2000 ? `${text.slice(0, 2000)}…` : text, attachments, notification: notification === true };
}

async function withMessageFile(text, action) {
  const directory = await mkdtemp(join(tmpdir(), 'yi-mobile-'));
  try {
    const file = join(directory, 'message.txt');
    // yi.exe 会移除任务文件开头的一个 BOM，保留消息自身可能包含的 BOM。
    await writeFile(file, `\uFEFF${text}`, { encoding: 'utf8', mode: 0o600, flag: 'wx' });
    return await action(file);
  } finally {
    await rm(directory, { recursive: true, force: true, maxRetries: 3 });
  }
}

export function validateScope(options) {
  const all = options['all-workspaces'] === true;
  const single = options.workspace !== undefined;
  if (all === single || (single && !workspaceIdPattern.test(options.workspace))) {
    throw new GatewayError(400, '请指定 --all-workspaces 或 --workspace ID，二者只能选一个');
  }
}

export function createYiClient(options) {
  validateScope(options);
  const { yi, workspace: restrictedId, run = promisify(execFile) } = options;
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) =>
    !['YI_CODE_SESSION_ID', 'YI_CODE_WORKSPACE_ID'].includes(name.toUpperCase())));

  function checkWorkspace(id) {
    if (!workspaceIdPattern.test(id) || (restrictedId && id !== restrictedId)) {
      throw new GatewayError(404, '找不到指定工作区');
    }
  }

  async function call(args, timeout = 70_000) {
    let stdout;
    let rejected = false;
    try {
      ({ stdout } = await run(yi, ['--json', ...args], {
        env,
        encoding: 'utf8',
        maxBuffer: 16 * 1024 * 1024,
        shell: false,
        timeout,
        windowsHide: true,
      }));
    } catch (error) {
      if (error.killed) throw new GatewayError(504, '等待工作台响应超时');
      if (!Number.isInteger(error.code)) {
        throw new GatewayError(502, '无法调用 yi.exe，请检查工作台和启动路径');
      }
      stdout = error.stdout;
      rejected = true;
    }

    let reply;
    try {
      reply = JSON.parse(stdout);
    } catch {
      throw invalidResponse();
    }
    if (rejected && reply?.ok === false && typeof reply.error === 'string') {
      throw new CliRejection(reply.code);
    }
    if (rejected || reply?.ok !== true || !Object.hasOwn(reply, 'result')) {
      throw invalidResponse();
    }
    return reply.result;
  }

  async function invoke(args, timeout) {
    try {
      return await call(args, timeout);
    } catch (error) {
      throw translateError(error);
    }
  }

  async function readDirectory(statusByWorkspace = null) {
    const [projects, workspaces] = await Promise.all([
      invoke(['project', 'list']), invoke(['workspace', 'list']),
    ]);
    if (!Array.isArray(projects) || !Array.isArray(workspaces)) throw invalidResponse();
    const byId = new Map();
    const scratch = [];
    for (const item of workspaces) {
      if (restrictedId && item?.id !== restrictedId) continue;
      if (typeof item?.id !== 'string' || !workspaceIdPattern.test(item.id) || typeof item.name !== 'string') {
        throw invalidResponse();
      }
      const summary = { id: item.id, name: item.name };
      const status = statusByWorkspace?.get(item.id);
      if (status) summary.status = status;
      if (item.scratch) scratch.push(summary);
      else byId.set(item.id, summary);
    }
    const groups = [];
    for (const project of projects) {
      if (typeof project?.name !== 'string' || !Array.isArray(project.workspace_ids)) throw invalidResponse();
      // 项目名可以重复，按工作台的 ID 和顺序关联，跳过两次查询间已删除的工作区。
      const entries = project.workspace_ids.map((id) => byId.get(id)).filter(Boolean);
      if (!restrictedId || entries.length) groups.push({ name: project.name, workspaces: entries });
    }
    if (scratch.length) groups.push({ name: scratchGroup, workspaces: scratch });
    if (restrictedId && !groups.length) throw new GatewayError(404, '找不到指定工作区');
    return { projects: groups };
  }

  async function listWorkspaces() {
    const sessionArgs = restrictedId ? ['session', 'list', '--workspace', restrictedId] : ['session', 'list'];
    const [directory, sessions] = await Promise.all([
      readDirectory(),
      invoke(sessionArgs),
    ]);
    if (!Array.isArray(sessions)) throw invalidResponse();
    const statusByWorkspace = aggregateWorkspaceStatus(sessions, restrictedId);
    for (const project of directory.projects) {
      for (const entry of project.workspaces) {
        const status = statusByWorkspace.get(entry.id);
        if (status) entry.status = status;
      }
    }
    return directory;
  }

  async function providers() {
    const entries = await invoke(['provider', 'models']);
    if (!Array.isArray(entries)) throw invalidResponse();
    return entries.filter(entry => entry?.enabled && entry.available).map(({ agent, name, config }) => {
      if (typeof agent !== 'string' || typeof name !== 'string' || (config != null && !Array.isArray(config))) {
        throw invalidResponse();
      }
      const provider = { agent, name };
      for (const [field, category] of Object.entries(parameters)) {
        provider[field] = choices(config?.find(item => item?.category === category));
      }
      return provider;
    });
  }

  async function listSessions(workspace, archived = false) {
    checkWorkspace(workspace);
    const args = ['session', 'list', '--workspace', workspace];
    if (archived) args.push('--archived');
    const sessions = await invoke(args);
    if (!Array.isArray(sessions)) throw invalidResponse();
    // CLI 的 --archived 会同时返回活动会话和已归档会话。
    return sessions.filter((session) => session?.workspace_id === workspace && (session.status === 'archived') === archived);
  }

  async function ownedSession(workspace, id, archived = false) {
    if (!sessionIdPattern.test(id)) throw new GatewayError(404, '找不到指定会话');
    const session = (await listSessions(workspace, archived)).find((entry) => entry.id === id);
    if (!session) throw new GatewayError(404, '找不到指定会话');
    return session;
  }

  async function tasks(workspace, id) {
    const session = await ownedSession(workspace, id);
    const { name, status } = sessionSummary(session);
    const { can_steer: canSteer, active_turn_id: activeTurnId } = session;
    if (typeof canSteer !== 'boolean' || (activeTurnId !== null &&
        (typeof activeTurnId !== 'string' || !uuidPattern.test(activeTurnId)))) throw invalidResponse();
    const items = await invoke(['session', 'queue', id]);
    if (!Array.isArray(items)) throw invalidResponse();
    const queue = items.map(queueEntry);
    let approvals = [];
    if (status === 'awaiting_approval') {
      const details = await invoke(['session', 'show', id]);
      if (details?.workspace_id !== workspace || details.id !== id || !Array.isArray(details.approvals)) {
        throw new GatewayError(409, '审批状态已变化，请刷新后确认');
      }
      approvals = details.approvals.map(({ tool_call }) => {
        const title = tool_call?.title;
        return typeof title === 'string' && title.trim() ? title.slice(0, 300) : '智能体操作';
      });
    }
    const version = createHash('sha256').update(JSON.stringify([
      id, status, session.updated_at, canSteer, activeTurnId, approvals, queue.map(item => item.id),
    ])).digest('hex');
    return { id, name, status, canSteer, activeTurnId, version, queue, approvals };
  }

  const controlling = new Set();
  async function withControl(workspace, id, operation) {
    checkWorkspace(workspace);
    if (controlling.has(id)) throw new GatewayError(409, '正在处理此会话的操作，请稍后刷新');
    controlling.add(id);
    try {
      return await operation();
    } finally {
      controlling.delete(id);
    }
  }

  async function config(workspace, id) {
    await ownedSession(workspace, id);
    const details = await invoke(['session', 'show', id]);
    if (details?.id !== id || details.workspace_id !== workspace || details.status === 'archived') {
      throw new GatewayError(404, '找不到指定会话');
    }
    return configSnapshot(details, details.config);
  }

  async function changeConfig(workspace, id, payload) {
    const { action, version, field, value } = payload ?? {};
    const connect = action === 'connect' && Object.keys(payload).length === 1;
    if (!connect && (typeof field !== 'string' || !Object.hasOwn(parameters, field) ||
        typeof version !== 'string' || !/^[a-f0-9]{64}$/.test(version) || typeof value !== 'string' ||
        !value.trim() || value !== value.trim() || !value.isWellFormed() || value.includes('\0') || Object.keys(payload).length !== 3)) {
      throw new GatewayError(400, '请检查会话配置和选项');
    }
    return withControl(workspace, id, async () => {
      const current = await config(workspace, id);
      if (connect) {
        if (current.status !== 'offline') return current;
        const result = await invoke(['session', 'connect', id]);
        if (result?.accepted !== true) throw invalidResponse();
        const deadline = performance.now() + 10_000;
        let updated;
        do {
          await delay(500);
          updated = await config(workspace, id);
        } while (['offline', 'connecting'].includes(updated.status) && performance.now() < deadline);
        return updated;
      }
      const slot = current.fields.find(item => item.field === field);
      if (!current.editable || current.version !== version || !slot?.options.some(option => option.value === value)) {
        throw new GatewayError(409, '会话状态或配置已变化，请刷新后重新选择');
      }
      if (slot.current === value) return current;
      const receipt = await invoke(['session', 'config', id, `--${field}=${value}`]);
      if (receipt?.accepted !== true || receipt.session_id !== id || typeof receipt.status !== 'string') throw invalidResponse();
      const updated = configSnapshot({ ...current, status: receipt.status }, receipt.config);
      if (!updated.fields.some(item => item.field === field && item.current === value)) {
        throw new GatewayError(409, '工作台未确认该选项，请刷新配置');
      }
      return updated;
    });
  }

  async function setArchived(workspace, id, payload) {
    const action = payload?.action;
    if (!['archive', 'restore'].includes(action) || Object.keys(payload).length !== 1) {
      throw new GatewayError(400, '请指定归档或恢复操作');
    }
    return withControl(workspace, id, async () => {
      await ownedSession(workspace, id, action === 'restore');
      const result = await invoke(['session', action, id]);
      if (action === 'archive') {
        if (result?.skipped?.[0]?.id === id) {
          const reason = result.skipped[0].reason;
          const message = ['后台会话正在接回', '无法读取待发队列', '有排队消息', '有待审批操作', '有待回答的问题', '会话运行中', '有待处理的协作任务',
            '有未发送的草稿或附件', '尚未发送消息的临时会话', '会话正在连接或配置', '有尚未确认的消息'].includes(reason)
            ? reason : '会话状态已变化，请刷新后重试';
          throw new GatewayError(409, `无法归档，${message}`);
        }
        if (!Array.isArray(result?.archived) || result.archived.length !== 1 || result.archived[0] !== id) throw invalidResponse();
        return { id, archived: true };
      }
      if (result?.applied !== true || (result.warning !== undefined && typeof result.warning !== 'string')) {
        throw invalidResponse();
      }
      return { id, archived: false, warning: result.warning };
    });
  }

  async function control(workspace, id, payload) {
    const { action, version, message } = payload ?? {};
    const withMessage = queueActions.has(action);
    if ((!withMessage && !sessionActions.has(action)) || typeof version !== 'string' || !/^[a-f0-9]{64}$/.test(version) ||
        Object.keys(payload).length !== (withMessage ? 3 : 2) ||
        (withMessage && (typeof message !== 'string' || !uuidPattern.test(message)))) {
      throw new GatewayError(400, '请检查任务操作和消息 ID');
    }
    return withControl(workspace, id, async () => {
      const current = await tasks(workspace, id);
      const pending = ['awaiting_approval', 'awaiting_answer'].includes(current.status);
      const running = current.status === 'running';
      const index = current.queue.findIndex(item => item.id === message);
      if (version !== current.version || (withMessage && (index < 0 || current.queue[index].notification)) ||
          (action === 'move-to-front' && index === 0) ||
          (action === 'steer' && (!running || !current.canSteer || !current.activeTurnId)) ||
          (action === 'cancel' && !running && !pending) || (action === 'open' && !pending) ||
          (action === 'resume' && (!current.queue.length || pending || running || current.status === 'connecting'))) {
        throw new GatewayError(409, '任务或队列状态已变化，请刷新后确认');
      }
      const args = ['session', action, id];
      if (withMessage) args.push(message);
      if (action === 'steer') args.push('--turn', current.activeTurnId);
      const result = await invoke(args);
      if (withMessage && result?.message_id !== message) throw invalidResponse();
      if (action === 'open' && result?.applied !== true) throw invalidResponse();
      if (['cancel', 'resume', 'steer'].includes(action) && result?.accepted !== true) throw invalidResponse();
      return { accepted: true };
    });
  }

  function mobileMessages(messages) {
    if (!Array.isArray(messages)) throw invalidResponse();
    return messages.filter((message) => ['user', 'assistant'].includes(message?.role))
      .slice(-messageLimit).map(({ role, text, truncated, timestamp }) => {
        if (typeof text !== 'string' || typeof truncated !== 'boolean') throw invalidResponse();
        const message = { role, text, truncated };
        if (typeof timestamp === 'string' && Number.isFinite(Date.parse(timestamp))) message.timestamp = timestamp;
        return message;
      });
  }

  async function readMessages(id) {
    const deadline = performance.now() + 10_000;
    let connected = false;
    while (performance.now() < deadline) {
      const remaining = () => Math.max(1, Math.ceil(deadline - performance.now()));
      try {
        const messages = await call(['session', 'read', id, '--limit', String(messageLimit)], remaining());
        return mobileMessages(messages);
      } catch (error) {
        if (!(error instanceof CliRejection)) throw error;
        if (error.code === 'history_not_loaded' && !connected) {
          const result = await invoke(['session', 'connect', id], remaining());
          if (result?.accepted !== true) throw invalidResponse();
          connected = true;
        } else if (error.code !== 'history_loading' && error.code !== 'history_not_loaded') {
          throw translateError(error);
        }
      }
      await delay(Math.min(250, remaining()));
    }
    throw new GatewayError(503, '会话历史仍在加载，请稍后重试');
  }

  async function markRead(workspace, id) {
    await ownedSession(workspace, id);
    const result = await invoke(['session', 'mark-read', id]);
    if (result?.id !== id || typeof result.status !== 'string') throw invalidResponse();
    return { id, status: result.status };
  }

  async function getWorkspace(workspace, archived = false) {
    checkWorkspace(workspace);
    const [{ projects }, rawSessions] = await Promise.all([
      readDirectory(),
      listSessions(workspace, archived),
    ]);
    for (const project of projects) {
      const info = project.workspaces.find((entry) => entry.id === workspace);
      if (info) {
        const sessions = rawSessions.map(sessionSummary);
        return { ...info, project: project.name, sessions };
      }
    }
    throw new GatewayError(404, '找不到指定工作区');
  }

  async function* snapshots(args, signal) {
    const child = spawn(yi, ['--json', 'session', ...args], {
      env, windowsHide: true, stdio: ['ignore', 'pipe', 'ignore'],
    });
    const stop = () => child.kill();
    signal.addEventListener('abort', stop, { once: true });
    child.once('error', () => child.stdout.destroy());
    const lines = createInterface({ input: child.stdout, crlfDelay: Infinity });
    try {
      for await (const line of lines) {
        const reply = JSON.parse(line);
        if (reply?.ok === false) throw translateError(new CliRejection(reply.code));
        if (!reply?.ok || !reply.result) throw invalidResponse();
        yield reply.result;
      }
    } finally {
      signal.removeEventListener('abort', stop);
      lines.close();
      stop();
    }
  }

  async function* watchPage({ workspace, session, archived, resource }, signal) {
    if (workspace) checkWorkspace(workspace);
    if (!session) {
      // A standalone gateway may outlive an automatically started background host.
      // A one-shot command can wake it. The subscription itself requires a running host.
      await invoke(['status']);
      if (signal.aborted) return;
      const args = ['watch-list'];
      const scope = workspace ?? restrictedId;
      if (scope) args.push('--workspace', scope);
      if (archived) args.push('--archived');
      for await (const snapshot of snapshots(args, signal)) {
        if (typeof snapshot.revision !== 'string') throw invalidResponse();
        yield workspace ? await getWorkspace(workspace, archived) : await listWorkspaces();
      }
      return;
    }
    const initial = await ownedSession(workspace, session);
    if (signal.aborted) return;
    const args = ['watch', session];
    if (!resource) args.push('--history');
    let last;
    for await (const snapshot of snapshots(args, signal)) {
      if (snapshot.workspace_id !== workspace || snapshot.session_id !== session || snapshot.status === 'archived') {
        throw new GatewayError(404, '找不到指定会话');
      }
      if (resource) {
        // Streaming text is irrelevant to the queue and configuration panels.
        const relevant = resource === 'tasks'
          ? [snapshot.can_steer, snapshot.active_turn_id, snapshot.queue, snapshot.approvals, snapshot.updated_at]
          : [snapshot.config_revision, snapshot.configurable];
        const key = JSON.stringify([snapshot.name, snapshot.agent, snapshot.status, ...relevant]);
        if (key === last) continue;
        last = key;
        yield resource === 'tasks' ? await tasks(workspace, session) : await config(workspace, session);
      } else {
        const summary = sessionSummary({ ...snapshot, id: session, queue_count: snapshot.queue.length,
          updated_at: snapshot.updated_at ?? initial.updated_at });
        // A detached conversation can have history only in the host's disk cache.
        const messages = snapshot.messages.length || !['offline', 'connecting'].includes(snapshot.status)
          ? mobileMessages(snapshot.messages) : await readMessages(session);
        yield { ...summary, messages };
      }
    }
  }

  return {
    watchPage,
    listWorkspaces,
    providers,
    config,
    changeConfig,
    tasks,
    control,
    setArchived,
    markRead,
    getWorkspace,
    async getSession(workspace, id) {
      const session = sessionSummary(await ownedSession(workspace, id));
      const messages = await readMessages(id);
      return { ...session, messages };
    },
    async newSession(workspace, payload) {
      checkWorkspace(workspace);
      if (!payload?.agent || Object.entries(payload).some(([key, value]) =>
        !creationFields.has(key) || typeof value !== 'string' || !value.trim() || !value.isWellFormed())) {
        throw new GatewayError(400, '请指定智能体并检查会话参数');
      }
      const { agent, name, text } = payload;
      if (name && ([...name.trim()].length > 80 || /[\r\n\0]/u.test(name))) {
        throw new GatewayError(400, '会话名称须为 1 至 80 个字符的单行文本');
      }
      const provider = (await providers()).find(entry => entry.agent === agent);
      if (!provider) throw new GatewayError(400, '智能体已不可用，请刷新后重新选择');
      const args = ['session', 'new', workspace, '--standalone', `--agent=${agent}`];
      if (name) args.push(`--name=${name.trim()}`);
      for (const field of Object.keys(parameters)) {
        if (payload[field] === undefined) continue;
        if (!provider[field].some(option => option.value === payload[field])) {
          throw new GatewayError(400, '模型或参数已不可用，请刷新后重新选择');
        }
        args.push(`--${field}=${payload[field]}`);
      }
      const receipt = text
        ? await withMessageFile(text, file => invoke([...args, '--file', file]))
        : await invoke(args);
      const id = receipt?.session_id;
      if (typeof id !== 'string' || !id.startsWith('chat-') || !sessionIdPattern.test(id) ||
          receipt.workspace_id !== workspace || (text && typeof receipt.message_id !== 'string')) {
        throw invalidResponse();
      }
      return { id };
    },
    async sendMessage(workspace, id, text) {
      await ownedSession(workspace, id);
      const receipt = await withMessageFile(text, (file) =>
        invoke(['session', 'send', id, '--file', file]));
      if (receipt?.session_id !== id || typeof receipt.state !== 'string') throw invalidResponse();
      return { state: receipt.state };
    },
  };
}
