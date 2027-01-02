import type { PageReader, SyncRequest } from "./sync";
import { ApiError, type Transport } from "./transport";

export { ApiError };

export type BotAvatar = {
  masks: [number, number, number, number];
  colors: [string, string, string, string, string];
};

export type BotLatestSession = {
  workspaceId: string;
  workspaceName: string;
  sessionId: string;
  name: string;
  status: string;
};

export type BotSummary = {
  id: string;
  name: string;
  agent: string;
  avatar: BotAvatar;
  status?: string;
  latestSession?: BotLatestSession;
};

export type Session = {
  id: string;
  name: string;
  agent: string;
  status: string;
  queued?: number;
  helper?: boolean;
  updatedAt?: string;
  error?: string;
  botId?: string;
  botName?: string;
  botAvatar?: BotAvatar;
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

export type GroupMemberSummary = {
  slug: string;
  name: string;
  agent: string;
  host: boolean;
  state: string;
  botId?: string;
  botName?: string;
  botAvatar?: BotAvatar;
};

export type GroupSummary = {
  id: string;
  name: string;
  memberCount: number;
  hostName?: string;
  status: string;
  unreadMention: boolean;
  members: GroupMemberSummary[];
};

export type GroupReply = {
  slug: string;
  name: string;
  state: string;
  text: string;
  truncated: boolean;
  error?: string;
};

export type GroupRound = {
  id: string;
  sender: string;
  mentions?: string;
  text: string;
  sequential: boolean;
  summary: boolean;
  replies: GroupReply[];
};

export type GroupDetail = {
  id: string;
  workspaceId: string;
  name: string;
  host?: string;
  status: string;
  unreadMention: boolean;
  members: GroupMemberSummary[];
  rounds: GroupRound[];
};

export type GroupSendMode = "auto" | "all" | "discuss";
export type GroupControlRequest =
  | { action: "stop"; member?: string }
  | { action: "read" }
  | { action: "host"; member?: string; clear?: boolean }
  | { action: "add-member"; agent?: string; botId?: string; name?: string; host?: boolean }
  | { action: "remove-member"; member: string }
  | { action: "rename"; name: string }
  | { action: "delete" }
  | { action: "open-member"; member: string };

export type Workspace = {
  id: string;
  name: string;
  project: string;
  scratch?: boolean;
  worktree?: boolean;
  sessions: Session[];
  groups?: GroupSummary[];
};

export type WorkspaceEntry = Pick<Workspace, "id" | "name"> & {
  scratch?: boolean;
  worktree?: boolean;
  groups?: number;
  status?: WorkspaceStatus;
};
export type Project = { name: string; workspaces: WorkspaceEntry[] };
export type DirectoryData = {
  projects: Project[];
  bots: BotSummary[];
  canSchedule: boolean;
  scheduleCount?: number;
};

type Message = {
  role: "user" | "assistant";
  text: string;
  truncated: boolean;
  timestamp?: string;
};

export type QuestionChoiceOption = {
  value: string;
  label: string;
  description?: string;
};

export type QuestionOtherOption = {
  fieldId?: string;
  label: string;
  description?: string;
  secret: boolean;
  default: string;
  min?: number;
  max?: number;
};

export type QuestionFieldKind =
  | {
    type: "choice";
    options: QuestionChoiceOption[];
    multiple: boolean;
    other?: QuestionOtherOption;
    default: string[];
    min?: number;
    max?: number;
  }
  | {
    type: "text";
    secret: boolean;
    default: string;
    min?: number;
    max?: number;
    note: boolean;
  }
  | {
    type: "integer";
    default?: number;
    min?: number;
    max?: number;
  }
  | {
    type: "number";
    default?: number;
    min?: number;
    max?: number;
  }
  | {
    type: "toggle";
    default?: boolean;
  };

export type QuestionField = {
  id: string;
  label: string;
  description?: string;
  required: boolean;
  kind: QuestionFieldKind;
};

export type PendingQuestion = {
  id: string;
  source: string;
  message: string;
  fields: QuestionField[];
};

export type QuestionAnswerValues = Record<string, string | number | boolean | string[]>;
export type QuestionAnswerSubmission =
  | { request: string; action: "submit"; values: QuestionAnswerValues }
  | { request: string; action: "decline" | "cancel" };

export type Conversation = Session & {
  messages: Message[];
  question?: PendingQuestion;
  pendingQuestions?: number;
};

export type SkillCatalogItem = {
  key: string;
  name: string;
  description: string;
  disabled: boolean;
  requiredTools: string[];
};

export type McpServerCatalogItem = {
  key: string;
  kind: string;
  endpoint: string;
  enabled: boolean;
};

export type ToolCatalogItem = {
  key: string;
  name: string;
};

export type ExtensionsCatalog = {
  skills: SkillCatalogItem[];
  mcpServers: McpServerCatalogItem[];
  tools: ToolCatalogItem[];
};

export type ExtensionSelection = {
  skills: string[];
  mcpServers: string[];
  tools: string[];
};

export type SessionExtensionsState = ExtensionSelection & {
  custom: boolean;
  hasBot: boolean;
  addedTools?: string[];
};

export type Choice = { value: string; title: string };
export type Provider = { agent: string; name: string; model: Choice[]; effort: Choice[]; speed: Choice[] };
export type SessionOptions = {
  agent: string;
  name?: string;
  model?: string;
  effort?: string;
  speed?: string;
  extensions?: Partial<ExtensionSelection>;
};
export type ConfigField = "model" | "effort" | "speed";
export type SessionConfig = Session & {
  version: string;
  editable: boolean;
  fields: { field: ConfigField; current: string; options: Choice[] }[];
  extensions?: SessionExtensionsState;
};
type ConfigChange = { action: "connect" } | { version: string; field: ConfigField; value: string };

export type FlowBranch = { condition: string; to: string };
export type FlowNode = { id: string; kind: "step" | "decision" | "terminal"; label: string; branches: FlowBranch[] };
export type FlowPage = {
  index: number;
  name: string;
  active: boolean;
  source: string;
  hasChanges: boolean;
  nodes: FlowNode[];
  mermaid: string;
  addedCount: number;
  removedCount: number;
  modifiedCount: number;
  diff?: string;
};
export type FlowchartSnapshot = {
  workspaceId: string;
  exists: boolean;
  demo: boolean;
  active: number;
  activePage?: string;
  hasChanges: boolean;
  pages: FlowPage[];
  generatePrompt: string;
  refinePrompt: string;
  implementPrompt?: string;
};

export type ScheduleItem = {
  id: string;
  name: string;
  enabled: boolean;
  triggerSummary: string;
  targetSummary: string;
  runCount: number;
  nextRunAt?: string;
  lastRunAt?: string;
  lastStatus?: string;
  lastSessionId?: string;
};

export type CreateGroupMember = { agent?: string; botId?: string; name?: string; host?: boolean };

export type Client = {
  projects: PageReader<DirectoryData>;
  workspace(wid: string, archived: boolean, sync: SyncRequest<Workspace>): Promise<void>;
  setArchived(wid: string, id: string, archived: boolean): Promise<string | undefined>;
  markRead(wid: string, id: string): Promise<{ id: string; status: string }>;
  read(wid: string, id: string, sync: SyncRequest<Conversation>): Promise<void>;
  answer(wid: string, id: string, submission: QuestionAnswerSubmission): Promise<void>;
  readConfig(wid: string, id: string, sync: SyncRequest<SessionConfig>): Promise<void>;
  config(wid: string, id: string, change: ConfigChange): Promise<SessionConfig>;
  extensionsCatalog(): Promise<ExtensionsCatalog>;
  setExtensions(wid: string, id: string, payload: { action: "reset" } | ({ action: "set" } & ExtensionSelection)): Promise<SessionExtensionsState>;
  providers(): Promise<Provider[]>;
  create(wid: string, options: SessionOptions, text: string): Promise<{ id: string }>;
  runBot(wid: string, botId: string, text?: string): Promise<{ id: string }>;
  send(wid: string, id: string, text: string): Promise<{ state: string }>;
  tasks(wid: string, id: string, sync: SyncRequest<TaskState>): Promise<void>;
  control(wid: string, id: string, version: string, action: TaskAction, message?: string): Promise<void>;
  createGroup(wid: string, payload: { name: string; members: CreateGroupMember[]; text?: string; mode?: GroupSendMode }): Promise<{ id: string }>;
  group(wid: string, gid: string, sync: SyncRequest<GroupDetail>): Promise<void>;
  sendGroup(wid: string, gid: string, text: string, mode?: GroupSendMode, to?: string): Promise<{ roundId: string }>;
  controlGroup(wid: string, gid: string, req: GroupControlRequest): Promise<{ memberId?: string }>;
  flowchart(wid: string): Promise<FlowchartSnapshot>;
  schedules(): Promise<ScheduleItem[]>;
  scheduleAction(id: string, action: "enable" | "disable" | "run"): Promise<{ accepted: boolean; enabled?: boolean; runId?: string }>;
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

function groupPath(wid: string, gid: string): string {
  if (!gid || gid === "." || gid === "..") throw new Error("无效的群聊 ID。");
  return `${workspacePath(wid)}/groups/${encodeURIComponent(gid)}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function isPositiveInt(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value > 0;
}

function isNonNegInt(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isSafeInt(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value);
}

function isFiniteNum(value: unknown): value is number {
  return typeof value === "number" && Number.isFinite(value);
}

function isStringArray(value: unknown): value is string[] {
  return Array.isArray(value) && value.every((item) => typeof item === "string");
}

function isHexColor(value: unknown): value is string {
  return typeof value === "string" && /^#[0-9a-f]{6}$/i.test(value);
}

function isBotAvatar(value: unknown): value is BotAvatar {
  return isRecord(value)
    && Array.isArray(value.masks) && value.masks.length === 4
    && value.masks.every((m) => isNonNegInt(m) && m <= 1023)
    && Array.isArray(value.colors) && value.colors.length === 5
    && value.colors.every(isHexColor);
}

function isBotLatestSession(value: unknown): value is BotLatestSession {
  return isRecord(value)
    && typeof value.workspaceId === "string"
    && typeof value.workspaceName === "string"
    && typeof value.sessionId === "string"
    && typeof value.name === "string"
    && typeof value.status === "string";
}

function isBotSummary(value: unknown): value is BotSummary {
  return isRecord(value)
    && typeof value.id === "string" && !!value.id
    && typeof value.name === "string"
    && typeof value.agent === "string"
    && isBotAvatar(value.avatar)
    && (value.status === undefined || typeof value.status === "string")
    && (value.latestSession === undefined || isBotLatestSession(value.latestSession));
}

function isWorkspaceStatus(value: unknown): value is WorkspaceStatus {
  return isRecord(value)
    && (value.pending === undefined || isPositiveInt(value.pending))
    && (value.running === undefined || isPositiveInt(value.running))
    && (value.unread === undefined || isPositiveInt(value.unread));
}

function isWorkspaceEntry(value: unknown): value is WorkspaceEntry {
  return isRecord(value) && typeof value.id === "string" && typeof value.name === "string"
    && (value.scratch === undefined || typeof value.scratch === "boolean")
    && (value.worktree === undefined || typeof value.worktree === "boolean")
    && (value.groups === undefined || isNonNegInt(value.groups))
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
    && (value.error === undefined || typeof value.error === "string")
    && (value.botId === undefined || typeof value.botId === "string")
    && (value.botName === undefined || typeof value.botName === "string")
    && (value.botAvatar === undefined || isBotAvatar(value.botAvatar));
}

function isGroupMemberSummary(value: unknown): value is GroupMemberSummary {
  return isRecord(value)
    && typeof value.slug === "string"
    && typeof value.name === "string"
    && typeof value.agent === "string"
    && typeof value.host === "boolean"
    && typeof value.state === "string"
    && (value.botId === undefined || typeof value.botId === "string")
    && (value.botName === undefined || typeof value.botName === "string")
    && (value.botAvatar === undefined || isBotAvatar(value.botAvatar));
}

function isGroupSummary(value: unknown): value is GroupSummary {
  return isRecord(value)
    && typeof value.id === "string"
    && typeof value.name === "string"
    && isNonNegInt(value.memberCount)
    && (value.hostName === undefined || typeof value.hostName === "string")
    && typeof value.status === "string"
    && typeof value.unreadMention === "boolean"
    && Array.isArray(value.members) && value.members.every(isGroupMemberSummary);
}

function isGroupReply(value: unknown): value is GroupReply {
  return isRecord(value)
    && typeof value.slug === "string"
    && typeof value.name === "string"
    && typeof value.state === "string"
    && typeof value.text === "string"
    && typeof value.truncated === "boolean"
    && (value.error === undefined || typeof value.error === "string");
}

function isGroupRound(value: unknown): value is GroupRound {
  return isRecord(value)
    && typeof value.id === "string"
    && typeof value.sender === "string"
    && (value.mentions === undefined || typeof value.mentions === "string")
    && typeof value.text === "string"
    && typeof value.sequential === "boolean"
    && typeof value.summary === "boolean"
    && Array.isArray(value.replies) && value.replies.every(isGroupReply);
}

function isGroupDetail(value: unknown): value is GroupDetail {
  return isRecord(value)
    && typeof value.id === "string"
    && typeof value.workspaceId === "string"
    && typeof value.name === "string"
    && (value.host === undefined || typeof value.host === "string")
    && typeof value.status === "string"
    && typeof value.unreadMention === "boolean"
    && Array.isArray(value.members) && value.members.every(isGroupMemberSummary)
    && Array.isArray(value.rounds) && value.rounds.every(isGroupRound);
}

function isQueueEntry(value: unknown): value is QueueEntry {
  return isRecord(value) && typeof value.id === "string" && typeof value.text === "string"
    && isNonNegInt(value.attachments)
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

function isSessionExtensionsState(value: unknown): value is SessionExtensionsState {
  return isRecord(value)
    && typeof value.custom === "boolean"
    && typeof value.hasBot === "boolean"
    && isStringArray(value.skills)
    && isStringArray(value.mcpServers)
    && isStringArray(value.tools)
    && (value.addedTools === undefined || isStringArray(value.addedTools));
}

function isExtensionsCatalog(value: unknown): value is ExtensionsCatalog {
  return isRecord(value)
    && Array.isArray(value.skills) && value.skills.every((item) =>
      isRecord(item) && typeof item.key === "string" && typeof item.name === "string"
      && typeof item.description === "string" && typeof item.disabled === "boolean"
      && isStringArray(item.requiredTools))
    && Array.isArray(value.mcpServers) && value.mcpServers.every((item) =>
      isRecord(item) && typeof item.key === "string" && typeof item.kind === "string"
      && typeof item.endpoint === "string" && typeof item.enabled === "boolean")
    && Array.isArray(value.tools) && value.tools.every((item) =>
      isRecord(item) && typeof item.key === "string" && typeof item.name === "string");
}

function isSessionConfig(data: unknown): data is SessionConfig {
  return isRecord(data) && typeof data.version === "string" && !!data.version
    && typeof data.editable === "boolean" && Array.isArray(data.fields)
    && data.fields.every((item) => isRecord(item) && (item.field === "model" || item.field === "effort" || item.field === "speed")
      && typeof item.current === "string" && isChoices(item.options) && item.options.length > 0)
    && (data.extensions === undefined || isSessionExtensionsState(data.extensions))
    && isSession(data);
}

function isMessage(value: unknown): value is Message {
  return isRecord(value) && (value.role === "user" || value.role === "assistant")
    && typeof value.text === "string" && typeof value.truncated === "boolean"
    && (value.timestamp === undefined || (typeof value.timestamp === "string" && Number.isFinite(Date.parse(value.timestamp))));
}

function isQuestionOtherOption(value: unknown): value is QuestionOtherOption {
  return isRecord(value)
    && (value.fieldId === undefined || (typeof value.fieldId === "string" && !!value.fieldId))
    && typeof value.label === "string"
    && (value.description === undefined || typeof value.description === "string")
    && typeof value.secret === "boolean"
    && typeof value.default === "string"
    && (value.min === undefined || isNonNegInt(value.min))
    && (value.max === undefined || isNonNegInt(value.max));
}

function isQuestionFieldKind(value: unknown): value is QuestionFieldKind {
  if (!isRecord(value) || typeof value.type !== "string") return false;
  switch (value.type) {
    case "choice":
      return Array.isArray(value.options)
        && value.options.every((option) => isRecord(option)
          && typeof option.value === "string" && typeof option.label === "string"
          && (option.description === undefined || typeof option.description === "string"))
        && typeof value.multiple === "boolean"
        && (value.other === undefined || isQuestionOtherOption(value.other))
        && isStringArray(value.default)
        && (value.min === undefined || isNonNegInt(value.min))
        && (value.max === undefined || isNonNegInt(value.max));
    case "text":
      return typeof value.secret === "boolean"
        && typeof value.default === "string"
        && typeof value.note === "boolean"
        && (value.min === undefined || isNonNegInt(value.min))
        && (value.max === undefined || isNonNegInt(value.max));
    case "integer":
      return (value.default === undefined || isSafeInt(value.default))
        && (value.min === undefined || isSafeInt(value.min))
        && (value.max === undefined || isSafeInt(value.max));
    case "number":
      return (value.default === undefined || isFiniteNum(value.default))
        && (value.min === undefined || isFiniteNum(value.min))
        && (value.max === undefined || isFiniteNum(value.max));
    case "toggle":
      return value.default === undefined || typeof value.default === "boolean";
    default:
      return false;
  }
}

function isQuestionField(value: unknown): value is QuestionField {
  return isRecord(value)
    && typeof value.id === "string" && !!value.id
    && typeof value.label === "string"
    && (value.description === undefined || typeof value.description === "string")
    && typeof value.required === "boolean"
    && isQuestionFieldKind(value.kind);
}

function isPendingQuestion(value: unknown): value is PendingQuestion {
  return isRecord(value)
    && typeof value.id === "string" && !!value.id
    && typeof value.source === "string"
    && typeof value.message === "string"
    && Array.isArray(value.fields) && value.fields.every(isQuestionField);
}

function isFlowchartSnapshot(value: unknown): value is FlowchartSnapshot {
  return isRecord(value)
    && typeof value.workspaceId === "string"
    && typeof value.exists === "boolean"
    && typeof value.demo === "boolean"
    && isNonNegInt(value.active)
    && (value.activePage === undefined || typeof value.activePage === "string")
    && typeof value.hasChanges === "boolean"
    && typeof value.generatePrompt === "string"
    && typeof value.refinePrompt === "string"
    && (value.implementPrompt === undefined || typeof value.implementPrompt === "string")
    && Array.isArray(value.pages) && value.pages.every((page) =>
      isRecord(page)
      && isNonNegInt(page.index)
      && typeof page.name === "string"
      && typeof page.active === "boolean"
      && typeof page.source === "string"
      && typeof page.hasChanges === "boolean"
      && typeof page.mermaid === "string"
      && isNonNegInt(page.addedCount)
      && isNonNegInt(page.removedCount)
      && isNonNegInt(page.modifiedCount)
      && (page.diff === undefined || typeof page.diff === "string")
      && Array.isArray(page.nodes) && page.nodes.every((node) =>
        isRecord(node) && typeof node.id === "string" && typeof node.label === "string"
        && (node.kind === "step" || node.kind === "decision" || node.kind === "terminal")
        && Array.isArray(node.branches) && node.branches.every((b) =>
          isRecord(b) && typeof b.condition === "string" && typeof b.to === "string")));
}

function isScheduleItem(value: unknown): value is ScheduleItem {
  return isRecord(value)
    && typeof value.id === "string"
    && typeof value.name === "string"
    && typeof value.enabled === "boolean"
    && typeof value.triggerSummary === "string"
    && typeof value.targetSummary === "string"
    && isNonNegInt(value.runCount)
    && (value.nextRunAt === undefined || typeof value.nextRunAt === "string")
    && (value.lastRunAt === undefined || typeof value.lastRunAt === "string")
    && (value.lastStatus === undefined || typeof value.lastStatus === "string")
    && (value.lastSessionId === undefined || typeof value.lastSessionId === "string");
}

function parseConfig(id: string, data: unknown) {
  if (!isSessionConfig(data) || data.id !== id) throw new Error("工作台返回的会话配置无效，请刷新确认。");
  return data;
}

export function connect(transport: Transport): Client {
  const request = transport.request.bind(transport);
  return {
    projects: (sync) => transport.watch("/v1/workspaces", sync, (data) => {
      if (!isRecord(data) || !Array.isArray(data.projects) || !data.projects.every(isProject)
        || (data.bots !== undefined && (!Array.isArray(data.bots) || !data.bots.every(isBotSummary)))
        || (data.canSchedule !== undefined && typeof data.canSchedule !== "boolean")
        || (data.scheduleCount !== undefined && !isNonNegInt(data.scheduleCount))) {
        throw new Error("服务器返回的项目与工作区目录格式无效。");
      }
      return {
        projects: data.projects,
        bots: (data.bots as BotSummary[] | undefined) ?? [],
        canSchedule: (data.canSchedule as boolean | undefined) ?? false,
        scheduleCount: data.scheduleCount as number | undefined,
      };
    }),
    workspace: (wid, archived, sync) => transport.watch(workspacePath(wid) + (archived ? "/archived" : ""), sync, (data) => {
      if (!isRecord(data) || typeof data.id !== "string" || typeof data.name !== "string"
        || typeof data.project !== "string" || !Array.isArray(data.sessions) || !data.sessions.every(isSession)
        || (data.scratch !== undefined && typeof data.scratch !== "boolean")
        || (data.worktree !== undefined && typeof data.worktree !== "boolean")
        || (data.groups !== undefined && (!Array.isArray(data.groups) || !data.groups.every(isGroupSummary)))) {
        throw new Error("服务器返回的工作区数据格式无效。");
      }
      if (data.id !== wid) throw new Error("工作台返回了不同的工作区。");
      if (data.sessions.some((session) => (session.status === "archived") !== archived)) {
        throw new Error("工作台返回的会话归档状态不匹配。");
      }
      return {
        id: data.id,
        name: data.name,
        project: data.project,
        scratch: data.scratch as boolean | undefined,
        worktree: data.worktree as boolean | undefined,
        sessions: data.sessions,
        groups: data.groups as GroupSummary[] | undefined,
      };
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
      const question = isRecord(data) ? data.question : undefined;
      const pendingQuestions = isRecord(data) ? data.pendingQuestions : undefined;
      if (!isSession(data) || data.id !== id || !Array.isArray(messages) || messages.length > 60 || !messages.every(isMessage)
        || (question !== undefined && !isPendingQuestion(question))
        || (pendingQuestions !== undefined && !isPositiveInt(pendingQuestions))) {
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
        botId: data.botId,
        botName: data.botName,
        botAvatar: data.botAvatar,
        messages,
        ...(question ? { question, pendingQuestions: pendingQuestions ?? 1 } : {}),
      };
    }),
    async answer(wid, id, submission) {
      const data = await request(`${sessionPath(wid, id)}/answer`, submission);
      if (!isRecord(data) || data.accepted !== true || data.requestId !== submission.request) {
        throw new Error("提交结果未知，请刷新会话确认。");
      }
    },
    readConfig: (wid, id, sync) => transport.watch(sessionPath(wid, id) + "/config", sync, (data) => parseConfig(id, data)),
    async config(wid, id, change) {
      const data = parseConfig(id, await request(sessionPath(wid, id) + "/config", change, 75_000));
      if ("field" in change && !data.fields.some((item) => item.field === change.field && item.current === change.value)) {
        throw new Error("工作台尚未确认该选项，请刷新配置。");
      }
      return data;
    },
    async extensionsCatalog() {
      const data = await request("/v1/extensions");
      if (!isExtensionsCatalog(data)) throw new Error("工作台返回的扩展目录无效。");
      return data;
    },
    async setExtensions(wid, id, payload) {
      const data = await request(`${sessionPath(wid, id)}/extensions`, payload);
      if (!isSessionExtensionsState(data)) throw new Error("工作台返回的扩展状态无效。");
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
    async runBot(wid, botId, text) {
      const data = await request(`${workspacePath(wid)}/sessions`, { botId, ...(text?.trim() ? { text } : {}) }, 150_000);
      if (!isRecord(data) || typeof data.id !== "string") {
        throw new Error("服务器返回的 Bot 会话 ID 格式无效。");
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
    async createGroup(wid, payload) {
      const data = await request(`${workspacePath(wid)}/groups`, payload, 75_000);
      if (!isRecord(data) || typeof data.id !== "string") {
        throw new Error("工作台返回的群聊 ID 无效。");
      }
      return { id: data.id };
    },
    group: (wid, gid, sync) => transport.watch(groupPath(wid, gid), sync, (data) => {
      if (!isGroupDetail(data) || data.id !== gid || data.workspaceId !== wid) {
        throw new Error("工作台返回的群聊数据格式无效。");
      }
      return data;
    }),
    async sendGroup(wid, gid, text, mode, to) {
      const body: Record<string, unknown> = { text };
      if (mode) body.mode = mode;
      if (to) body.to = to;
      const data = await request(`${groupPath(wid, gid)}/messages`, body);
      if (!isRecord(data) || typeof data.roundId !== "string") {
        throw new Error("工作台返回的群聊轮次无效。");
      }
      return { roundId: data.roundId };
    },
    async controlGroup(wid, gid, req) {
      const data = await request(`${groupPath(wid, gid)}/control`, req);
      if (!isRecord(data) || data.accepted !== true) {
        throw new Error("操作结果未知，请刷新群聊确认。");
      }
      return { memberId: typeof data.memberId === "string" ? data.memberId : undefined };
    },
    async flowchart(wid) {
      const data = await request(`${workspacePath(wid)}/flowchart`);
      if (!isFlowchartSnapshot(data)) throw new Error("工作台返回的系统流程图格式无效。");
      return data;
    },
    async schedules() {
      const data = await request("/v1/schedules");
      if (!isRecord(data) || !Array.isArray(data.schedules) || !data.schedules.every(isScheduleItem)) {
        throw new Error("工作台返回的定时任务格式无效。");
      }
      return data.schedules;
    },
    async scheduleAction(id, action) {
      if (!id || id === "." || id === "..") throw new Error("无效的任务 ID。");
      const data = await request(`/v1/schedules/${encodeURIComponent(id)}`, { action });
      if (!isRecord(data) || data.accepted !== true) {
        throw new Error("操作结果未知，请刷新定时任务确认。");
      }
      return {
        accepted: true,
        enabled: typeof data.enabled === "boolean" ? data.enabled : undefined,
        runId: typeof data.runId === "string" ? data.runId : undefined,
      };
    },
  };
}
