import type { SyncRequest } from "./sync";

export type Session = {
  id: string;
  name: string;
  agent: string;
  status: string;
  queued?: number;
  helper?: boolean;
  updatedAt?: string;
  error?: string;
};

export type WorkspaceStatus = {
  pending?: number;
  running?: number;
  unread?: number;
};

export type QueueEntry = { id: string; text: string; attachments: number; notification: boolean };
export type TaskState = {
  id: string; name: string; status: string; canSteer: boolean; activeTurnId: string | null;
  version: string; queue: QueueEntry[]; approvals: string[];
};
export type TaskAction = "cancel" | "resume" | "open" | "dequeue" | "move-to-front" | "steer";

export type Workspace = {
  id: string;
  name: string;
  project: string;
  sessions: Session[];
};

export type WorkspaceEntry = Pick<Workspace, "id" | "name"> & { status?: WorkspaceStatus };
export type Project = { name: string; workspaces: WorkspaceEntry[] };

type Message = {
  role: "user" | "assistant";
  text: string;
  truncated: boolean;
  timestamp?: string;
};

export type Conversation = Session & { messages: Message[] };
export type Choice = { value: string; title: string };
export type Provider = { agent: string; name: string; model: Choice[]; effort: Choice[]; speed: Choice[] };
export type SessionOptions = { agent: string; name?: string; model?: string; effort?: string; speed?: string };
export type ConfigField = "model" | "effort" | "speed";
export type SessionConfig = Session & {
  version: string;
  editable: boolean;
  fields: { field: ConfigField; current: string; options: Choice[] }[];
};
type ConfigChange = { action: "connect" } | { version: string; field: ConfigField; value: string };

export type Client = {
  projects(sync: SyncRequest): Promise<Project[]>;
  workspace(wid: string, archived: boolean, sync: SyncRequest): Promise<Workspace>;
  setArchived(wid: string, id: string, archived: boolean): Promise<string | undefined>;
  markRead(wid: string, id: string): Promise<{ id: string; status: string }>;
  read(wid: string, id: string, sync: SyncRequest): Promise<Conversation>;
  config(wid: string, id: string, change?: ConfigChange, sync?: SyncRequest): Promise<SessionConfig>;
  providers(): Promise<Provider[]>;
  create(wid: string, options: SessionOptions, text: string): Promise<{ id: string }>;
  send(wid: string, id: string, text: string): Promise<{ state: string }>;
  tasks(wid: string, id: string, sync: SyncRequest): Promise<TaskState>;
  control(wid: string, id: string, version: string, action: TaskAction, message?: string): Promise<void>;
};

const REQUEST_TIMEOUT_MS = 15_000;
const PAIR_SECRET = /^[A-Za-z0-9_-]{43}$/;

function parseOrigin(address: string): string {
  const invalidAddress = "请输入有效的服务器地址，只填写协议、主机和可选端口。";
  if (typeof address !== "string") throw new Error(invalidAddress);
  const match = /^https?:\/\/(\[[0-9a-f:.]+\]|[a-z0-9.-]+)(?::[0-9]{1,5})?\/?$/i.exec(address);
  if (!match) throw new Error(invalidAddress);

  let url: URL;
  try {
    url = new URL(address);
  } catch {
    throw new Error(invalidAddress);
  }

  const host = match[1].toLowerCase();
  // URL 会把缩写、八进制和十六进制 IPv4 转成普通点分十进制。
  if (!host.startsWith("[") && (host !== url.hostname || /^\.|\.\.|\.$/.test(host))) {
    throw new Error(invalidAddress);
  }
  const loopback = host === "localhost" || url.hostname === "[::1]" || /^127\.(?:\d+\.){2}\d+$/.test(host);
  if (url.protocol !== "https:" && !loopback) {
    throw new Error("服务器地址必须使用 HTTPS，本机回环测试可使用 HTTP。");
  }
  return url.origin;
}

function workspacePath(wid: string): string {
  if (!wid || wid === "." || wid === "..") throw new Error("无效的工作区 ID。");
  return `/v1/workspaces/${encodeURIComponent(wid)}`;
}

function sessionPath(wid: string, id: string): string {
  // URL 解析时会消去点路径段，不能用作会话 ID。
  if (!id || id === "." || id === "..") throw new Error("无效的会话 ID。");
  return `${workspacePath(wid)}/sessions/${encodeURIComponent(id)}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isPositiveInt(value: unknown): boolean {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0;
}

function isWorkspaceStatus(value: unknown): value is WorkspaceStatus {
  return isRecord(value)
    && (value.pending === undefined || isPositiveInt(value.pending))
    && (value.running === undefined || isPositiveInt(value.running))
    && (value.unread === undefined || isPositiveInt(value.unread));
}

function isWorkspaceEntry(value: unknown): value is WorkspaceEntry {
  return isRecord(value) && typeof value.id === "string" && typeof value.name === "string"
    && (value.status === undefined || isWorkspaceStatus(value.status));
}

function isProject(value: unknown): value is Project {
  return isRecord(value) && typeof value.name === "string"
    && Array.isArray(value.workspaces) && value.workspaces.every(isWorkspaceEntry);
}

function isSession(value: unknown): value is Session {
  return isRecord(value) && typeof value.id === "string" && typeof value.name === "string"
    && typeof value.agent === "string" && typeof value.status === "string"
    && (value.helper === undefined || typeof value.helper === "boolean")
    && (value.queued === undefined || isPositiveInt(value.queued))
    && (value.updatedAt === undefined || (typeof value.updatedAt === "string" && Number.isFinite(Date.parse(value.updatedAt))))
    && (value.error === undefined || typeof value.error === "string");
}

function isQueueEntry(value: unknown): value is QueueEntry {
  return isRecord(value) && typeof value.id === "string" && typeof value.text === "string"
    && typeof value.attachments === "number" && Number.isSafeInteger(value.attachments) && value.attachments >= 0
    && typeof value.notification === "boolean";
}

function isChoices(options: unknown): options is Choice[] {
  return Array.isArray(options) && options.every((item) => isRecord(item)
    && typeof item.value === "string" && typeof item.title === "string");
}

function isProvider(value: unknown): value is Provider {
  return isRecord(value) && typeof value.agent === "string" && !!value.agent && typeof value.name === "string"
    && [value.model, value.effort, value.speed].every(isChoices);
}

function isSessionConfig(data: unknown): data is SessionConfig {
  return isRecord(data) && typeof data.version === "string" && !!data.version
    && typeof data.editable === "boolean" && Array.isArray(data.fields)
    && data.fields.every((item) => isRecord(item) && (item.field === "model" || item.field === "effort" || item.field === "speed")
      && typeof item.current === "string" && isChoices(item.options) && item.options.length > 0)
    && isSession(data);
}

function isMessage(value: unknown): value is Message {
  return isRecord(value) && (value.role === "user" || value.role === "assistant")
    && typeof value.text === "string" && typeof value.truncated === "boolean"
    && (value.timestamp === undefined || (typeof value.timestamp === "string" && Number.isFinite(Date.parse(value.timestamp))));
}

function applyDelta(sync: SyncRequest, data: Record<string, unknown>) {
  if (sync.list) {
    const field = Array.isArray(data.projects) ? "projects" : "sessions";
    const { offset, remove } = data;
    const items = data[field];
    if (typeof offset !== "number" || !Number.isSafeInteger(offset) || offset < 0
      || typeof remove !== "number" || !Number.isSafeInteger(remove) || remove < 0
      || offset + remove > sync.list.length || !Array.isArray(items)) throw new Error("列表增量无效。");
    data[field] = sync.list.slice(0, offset).concat(items, sync.list.slice(offset + remove));
  } else {
    const { drop, keep, append, messages } = data;
    const previous = sync.messages;
    if (!previous || typeof drop !== "number" || !Number.isSafeInteger(drop) || drop < 0
      || typeof keep !== "number" || !Number.isSafeInteger(keep) || keep < 0 || drop + keep > previous.length
      || !Array.isArray(messages) || !messages.every(isMessage)) throw new Error("消息增量已过期，正在重新同步。");
    const result = previous.slice(drop, drop + keep);
    if (append !== undefined) {
      const partial = previous[drop + keep];
      if (!partial || typeof append !== "string") throw new Error("消息增量无效。");
      result.push({ ...partial, text: partial.text + append });
    }
    data.messages = result.concat(messages);
  }
}

export type Credentials = { origin: string; token: string };

export async function pair(link: string): Promise<Credentials> {
  // The fragment is never part of an HTTP request. Only the code goes in the POST body.
  const match = /^https:\/\/([^/?#]+)\/#pair=([A-Za-z0-9_-]{43})$/.exec(link);
  if (!match || match[0] !== link) throw new Error("配对链接无效，请扫描或粘贴完整的 HTTPS 配对链接。");
  const origin = parseOrigin(`https://${match[1]}`);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS);
  let data: unknown;
  try {
    const response = await fetch(`${origin}/v1/pair`, {
      method: "POST",
      headers: { Accept: "application/json", "Content-Type": "application/json" },
      body: JSON.stringify({ code: match[2] }),
      redirect: "error",
      credentials: "omit",
      cache: "no-store",
      signal: controller.signal,
    });
    if (!response.ok) throw new Error("pair rejected");
    data = await response.json();
  } catch {
    // A failed or timed out exchange may already have consumed the one-time code.
    throw new Error("配对失败，请获取新的二维码或配对链接后重试。");
  } finally {
    clearTimeout(timer);
  }
  if (!isRecord(data) || typeof data.token !== "string" || data.token.length !== 43 || !PAIR_SECRET.test(data.token)) {
    throw new Error("服务器返回的配对令牌无效，请重新配对。");
  }
  return { origin, token: data.token };
}

export function connect(credentials: Credentials, onUnauthorized: () => void): Client {
  const origin = parseOrigin(credentials.origin);
  const token = credentials.token;
  if (typeof token !== "string" || !/^[A-Za-z0-9._~+/-]+=*$/.test(token)) {
    throw new Error("请输入有效的访问令牌。");
  }

  async function request(path: string, payload?: Record<string, string | undefined>, timeout = REQUEST_TIMEOUT_MS, sync?: SyncRequest): Promise<unknown> {
    while (true) {
      const result = await fetchPage(path, payload, sync ? 30_000 : timeout, sync);
      if (result !== undefined || !sync?.cursor) return result;
    }
  }

  async function fetchPage(path: string, payload: Record<string, string | undefined> | undefined, timeout: number, sync?: SyncRequest): Promise<unknown> {
    const headers: Record<string, string> = {
      Accept: "application/json",
      Authorization: `Bearer ${token}`,
    };
    if (payload) headers["Content-Type"] = "application/json";
    if (sync) headers["X-Yi-Sync"] = sync.cursor ?? "start";

    const controller = sync?.controller ?? new AbortController();
    const timer = setTimeout(() => controller.abort(), timeout);
    let response: Response;
    let body: string;
    try {
      response = await fetch(`${origin}${path}`, {
        method: payload ? "POST" : "GET",
        headers,
        body: payload ? JSON.stringify(payload) : undefined,
        redirect: "error",
        credentials: "omit",
        cache: "no-store",
        signal: controller.signal,
      });
      body = await response.text();
    } catch (error) {
      if (controller.signal.aborted) {
        throw new Error(payload ? "请求超时，提交结果未知，请先刷新确认。" : "请求超时，请稍后重试。");
      }
      if (error instanceof Error && "code" in error && error.code === "ERR_ACCESS_DENIED") {
        throw new Error("应用的网络权限未放行此服务器。");
      }
      if (payload) throw new Error("网络请求失败，提交结果未知，请先刷新确认。");
      throw new Error("无法连接服务器或读取响应，请检查网络和服务器地址。");
    } finally {
      clearTimeout(timer);
    }

    if (controller.signal.aborted) throw new Error("同步请求已取消。");
    if (response.status === 204 && sync?.cursor) return undefined;
    let data: unknown;
    try {
      data = JSON.parse(body);
    } catch {
      if (response.ok) throw new Error("服务器返回的内容不是有效的 JSON。");
    }
    if (!response.ok) {
      if (response.status === 401) onUnauthorized();
      const message = isRecord(data) && typeof data.error === "string" && data.error.trim();
      throw new Error(message || `请求失败（HTTP ${response.status}）。`);
    }
    if (sync) {
      if (!isRecord(data) || typeof data.cursor !== "string" || !data.cursor || data.cursor === sync.cursor) {
        throw new Error("工作台返回的同步游标无效。");
      }
      if (data.base !== undefined) {
        if (data.base !== sync.cursor) throw new Error("同步版本已过期，正在重新同步。");
        applyDelta(sync, data);
      }
      sync.cursor = data.cursor;
    }
    return data;
  }

  return {
    async projects(sync) {
      const data = await request("/v1/workspaces", undefined, undefined, sync);
      if (!isRecord(data) || !Array.isArray(data.projects) || !data.projects.every(isProject)) {
        throw new Error("服务器返回的项目与工作区目录格式无效。");
      }
      sync.list = data.projects;
      return data.projects;
    },
    async workspace(wid, archived, sync) {
      const data = await request(workspacePath(wid) + (archived ? "/archived" : ""), undefined, undefined, sync);
      if (!isRecord(data) || typeof data.id !== "string" || typeof data.name !== "string"
        || typeof data.project !== "string" || !Array.isArray(data.sessions) || !data.sessions.every(isSession)) {
        throw new Error("服务器返回的工作区数据格式无效。");
      }
      if (data.id !== wid) throw new Error("工作台返回了不同的工作区。");
      if (data.sessions.some((session) => (session.status === "archived") !== archived)) {
        throw new Error("工作台返回的会话归档状态不匹配。");
      }
      sync.list = data.sessions;
      return { id: data.id, name: data.name, project: data.project, sessions: data.sessions };
    },
    async setArchived(wid, id, archived) {
      const data = await request(`${sessionPath(wid, id)}/archive`, { action: archived ? "archive" : "restore" });
      if (!isRecord(data) || data.id !== id || data.archived !== archived
        || (data.warning !== undefined && typeof data.warning !== "string")) {
        throw new Error("操作结果未知，请刷新会话列表确认。");
      }
      return data.warning;
    },
    async markRead(wid, id) {
      const data = await request(`${sessionPath(wid, id)}/read`, {});
      if (!isRecord(data) || data.id !== id || typeof data.status !== "string") {
        throw new Error("无法确认已读状态。");
      }
      return { id: data.id, status: data.status };
    },
    async read(wid, id, sync) {
      const data = await request(sessionPath(wid, id), undefined, undefined, sync);
      const messages = isRecord(data) ? data.messages : undefined;
      if (!isSession(data) || data.id !== id || !Array.isArray(messages) || messages.length > 60 || !messages.every(isMessage)) {
        throw new Error("服务器返回的会话数据格式无效。");
      }
      sync.messages = messages;
      return {
        id: data.id,
        name: data.name,
        agent: data.agent,
        status: data.status,
        queued: data.queued,
        updatedAt: data.updatedAt,
        error: data.error,
        messages,
      };
    },
    async config(wid, id, change, sync) {
      const data = await request(`${sessionPath(wid, id)}/config`, change, change ? 75_000 : REQUEST_TIMEOUT_MS, sync);
      if (!isSessionConfig(data) || data.id !== id) throw new Error("工作台返回的会话配置无效，请刷新确认。");
      if (change && "field" in change && !data.fields.some((item) => item.field === change.field && item.current === change.value)) {
        throw new Error("工作台尚未确认该选项，请刷新配置。");
      }
      return data;
    },
    async tasks(wid, id, sync) {
      const data = await request(`${sessionPath(wid, id)}/tasks`, undefined, undefined, sync);
      if (!isRecord(data) || data.id !== id || typeof data.name !== "string" || typeof data.status !== "string"
        || typeof data.canSteer !== "boolean" || (data.activeTurnId !== null && typeof data.activeTurnId !== "string")
        || typeof data.version !== "string" || !Array.isArray(data.queue) || !data.queue.every(isQueueEntry)
        || !Array.isArray(data.approvals) || !data.approvals.every((title) => typeof title === "string")) {
        throw new Error("工作台返回的任务状态无效。");
      }
      const { name, status, canSteer, activeTurnId, version, queue, approvals } = data;
      return { id, name, status, canSteer, activeTurnId, version, queue, approvals };
    },
    async control(wid, id, version, action, message) {
      const data = await request(`${sessionPath(wid, id)}/tasks`, { version, action, message });
      if (!isRecord(data) || data.accepted !== true) throw new Error("操作结果未知，请刷新任务状态。");
    },
    async providers() {
      const data = await request("/v1/providers", undefined, 75_000);
      if (!Array.isArray(data) || !data.every(isProvider)) throw new Error("工作台返回的智能体选项无效。");
      return data;
    },
    async create(wid, options, text) {
      // 指定模型时 CLI 会先连接供应商并等待配置完成。
      const data = await request(`${workspacePath(wid)}/sessions`, { ...options, text: text.trim() ? text : undefined }, 150_000);
      if (!isRecord(data) || typeof data.id !== "string") {
        throw new Error("服务器返回的会话 ID 格式无效。");
      }
      return { id: data.id };
    },
    async send(wid, id, text) {
      const data = await request(`${sessionPath(wid, id)}/messages`, { text });
      if (!isRecord(data) || typeof data.state !== "string") {
        throw new Error("服务器返回的消息状态格式无效。");
      }
      return { state: data.state };
    },
  };
}
