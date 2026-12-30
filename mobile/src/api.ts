import type { PageReader, SyncRequest } from "./sync";
import type { Transport } from "./transport";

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
  projects: PageReader<Project[]>;
  workspace(wid: string, archived: boolean, sync: SyncRequest<Workspace>): Promise<void>;
  setArchived(wid: string, id: string, archived: boolean): Promise<string | undefined>;
  markRead(wid: string, id: string): Promise<{ id: string; status: string }>;
  read(wid: string, id: string, sync: SyncRequest<Conversation>): Promise<void>;
  readConfig(wid: string, id: string, sync: SyncRequest<SessionConfig>): Promise<void>;
  config(wid: string, id: string, change: ConfigChange): Promise<SessionConfig>;
  providers(): Promise<Provider[]>;
  create(wid: string, options: SessionOptions, text: string): Promise<{ id: string }>;
  send(wid: string, id: string, text: string): Promise<{ state: string }>;
  tasks(wid: string, id: string, sync: SyncRequest<TaskState>): Promise<void>;
  control(wid: string, id: string, version: string, action: TaskAction, message?: string): Promise<void>;
};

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

function parseConfig(id: string, data: unknown) {
  if (!isSessionConfig(data) || data.id !== id) throw new Error("工作台返回的会话配置无效，请刷新确认。");
  return data;
}

export function connect(transport: Transport): Client {
  const request = transport.request.bind(transport);
  return {
    projects: (sync) => transport.watch("/v1/workspaces", sync, (data) => {
      if (!isRecord(data) || !Array.isArray(data.projects) || !data.projects.every(isProject)) {
        throw new Error("服务器返回的项目与工作区目录格式无效。");
      }
      return data.projects;
    }),
    workspace: (wid, archived, sync) => transport.watch(workspacePath(wid) + (archived ? "/archived" : ""), sync, (data) => {
      if (!isRecord(data) || typeof data.id !== "string" || typeof data.name !== "string"
        || typeof data.project !== "string" || !Array.isArray(data.sessions) || !data.sessions.every(isSession)) {
        throw new Error("服务器返回的工作区数据格式无效。");
      }
      if (data.id !== wid) throw new Error("工作台返回了不同的工作区。");
      if (data.sessions.some((session) => (session.status === "archived") !== archived)) {
        throw new Error("工作台返回的会话归档状态不匹配。");
      }
      return { id: data.id, name: data.name, project: data.project, sessions: data.sessions };
    }),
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
    read: (wid, id, sync) => transport.watch(sessionPath(wid, id), sync, (data) => {
      const messages = isRecord(data) ? data.messages : undefined;
      if (!isSession(data) || data.id !== id || !Array.isArray(messages) || messages.length > 60 || !messages.every(isMessage)) {
        throw new Error("服务器返回的会话数据格式无效。");
      }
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
    }),
    readConfig: (wid, id, sync) => transport.watch(sessionPath(wid, id) + "/config", sync, (data) => parseConfig(id, data)),
    async config(wid, id, change) {
      const data = parseConfig(id, await request(sessionPath(wid, id) + "/config", change, 75_000));
      if ("field" in change && !data.fields.some((item) => item.field === change.field && item.current === change.value)) {
        throw new Error("工作台尚未确认该选项，请刷新配置。");
      }
      return data;
    },
    tasks: (wid, id, sync) => transport.watch(sessionPath(wid, id) + "/tasks", sync, (data) => {
      if (!isRecord(data) || data.id !== id || typeof data.name !== "string" || typeof data.status !== "string"
        || typeof data.canSteer !== "boolean" || (data.activeTurnId !== null && typeof data.activeTurnId !== "string")
        || typeof data.version !== "string" || !Array.isArray(data.queue) || !data.queue.every(isQueueEntry)
        || !Array.isArray(data.approvals) || !data.approvals.every((title) => typeof title === "string")) {
        throw new Error("工作台返回的任务状态无效。");
      }
      const { name, status, canSteer, activeTurnId, version, queue, approvals } = data;
      return { id, name, status, canSteer, activeTurnId, version, queue, approvals };
    }),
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
