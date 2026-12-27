import { cleanup, Clipboard, effect, host, Keyboard, lifecycle, mount, platform, signal, Storage, untracked, UrlScheme } from "nsh";
import { createNavStack, NavStack } from "nsh/base";
import { connect, pair, type Credentials, type Project, type WorkspaceEntry, type WorkspaceStatus, type Workspace, type Session, type Conversation, type Client, type SessionOptions } from "./api";
import { ConnectionScreen, DirectoryScreen, NewSessionScreen, SessionConfigScreen, SessionScreen, WorkspaceScreen, type SessionFilter } from "./screens";
import { TaskScreen } from "./tasks";

function createWorkspaceRoute(entry: WorkspaceEntry, initialFilter: SessionFilter = "全部") {
  return {
    page: "workspace" as const,
    entry,
    initialFilter,
    data: signal<Workspace | null>(null),
    archived: signal(false),
    refreshing: signal(false),
    error: signal(""),
    revision: 0,
  };
}

function summarizeWorkspaceStatus(sessions: Session[]): WorkspaceStatus | undefined {
  let pending = 0;
  let running = 0;
  let unread = 0;
  for (const session of sessions) {
    switch (session.status) {
      case "awaiting_approval":
      case "awaiting_answer":
      case "failed":
        pending++;
        break;
      case "running":
      case "connecting":
      case "queued":
      case "submitted":
        running++;
        break;
      case "unread":
        unread++;
        break;
    }
  }
  if (!pending && !running && !unread) return undefined;
  return {
    ...(pending ? { pending } : {}),
    ...(running ? { running } : {}),
    ...(unread ? { unread } : {}),
  };
}

function sameWorkspaceStatus(first?: WorkspaceStatus, second?: WorkspaceStatus) {
  return (first?.pending ?? 0) === (second?.pending ?? 0)
    && (first?.running ?? 0) === (second?.running ?? 0)
    && (first?.unread ?? 0) === (second?.unread ?? 0);
}

type WorkspaceRoute = ReturnType<typeof createWorkspaceRoute>;
type Route = { page: "connect" } | { page: "directory" } | WorkspaceRoute
  | { page: "new"; workspace: WorkspaceRoute }
  | { page: "session"; workspace: WorkspaceRoute; id: string }
  | { page: "config"; workspace: WorkspaceRoute; id: string }
  | { page: "tasks"; workspace: WorkspaceRoute; id: string };

function createDraft() {
  return {
    text: signal(""),
    sending: signal(false),
    error: signal(""),
    receipt: signal<{ state: string } | null>(null),
    options: undefined as SessionOptions | undefined,
  };
}

type Draft = ReturnType<typeof createDraft>;
type Connection = { client: Client; drafts: Map<string, Map<string | null, Draft>>; saved: string };
const accessKey = "workbenchAccess";

function App() {
  const nav = createNavStack<Route>([{ page: "connect" }]);
  const projects = signal<Project[] | null>(null);
  const selectedId = signal<string | null>(null);
  const connecting = signal(false);
  const connectionError = signal("");
  const canScan = signal(false);
  const directoryRefreshing = signal(false);
  const directoryError = signal("");
  let connection: Connection | null = null;
  let disposed = false;

  const isTop = (route: Route) => nav.routes().at(-1) === route;
  cleanup(() => {
    disposed = true;
    connection = null;
  });

  type Access = Credentials & { restored?: boolean };
  async function openConnection(getCredentials: () => Access | null | Promise<Access | null>, manual = false) {
    if (connecting()) return;
    connecting.set(true);
    connectionError.set("");
    try {
      const credentials = await getCredentials();
      if (!credentials || disposed) return;
      const client = connect(credentials, () => {
        if (connection?.client === client) disconnect("访问授权已失效或已撤销，请重新配对。");
      });
      // 手填令牌先验证。扫码和恢复连接时允许在目录中重试网络错误。
      const initial = manual ? await client.projects() : null;
      if (disposed) return;
      const { origin, token } = credentials;
      const saved = JSON.stringify({ origin, token });
      if (!credentials.restored && /^https:\/\//i.test(origin)) {
        try {
          await Storage.setItem(accessKey, saved);
        } catch {
          throw new Error("本机无法保存访问令牌，请允许应用存储后重新连接。");
        }
      }
      if (disposed) return;
      connection = { client, drafts: new Map(), saved };
      projects.set(initial);
      Keyboard.dismiss();
      nav.replace({ page: "directory" });
      if (!manual) void refreshProjects();
    } catch (error) {
      if (!disposed) connectionError.set(errorMessage(error, "无法连接工作台。"));
    } finally {
      if (!disposed) connecting.set(false);
    }
  }

  function pastePair(link?: string) {
    return openConnection(async () => {
      if (link === undefined) {
        try {
          link = await Clipboard.readText();
        } catch {
          throw new Error("无法读取剪贴板，请将配对链接粘贴到工作台地址框。");
        }
      }
      return pair(link.trim());
    });
  }

  function scanPair() {
    return openConnection(async () => {
      const link = await host.call("pair.scan", null, { timeout: 0 });
      if (link === null) return null;
      if (typeof link !== "string") throw new Error("扫码结果无效，请重新扫码。");
      return pair(link);
    });
  }

  void openConnection(async () => {
    if (host.available()) {
      const initial = await host.call("pair.startup") as { link: string | null; canScan: boolean; startupError: boolean };
      canScan.set(initial.canScan === true);
      if (initial.startupError) throw new Error("无法清除地址中的配对链接，请重新打开页面。");
      if (typeof initial.link === "string" && platform.os === "web") {
        // The player was initialized before createHost, so synchronize its own history too.
        const url = new URL(initial.link);
        url.hash = "";
        UrlScheme.setUrl(url.href);
      }
      if (typeof initial.link === "string") return pair(initial.link);
    }
    const saved = await Storage.getItem(accessKey);
    if (!saved) return null;
    try {
      const { origin, token } = JSON.parse(saved);
      if (typeof origin === "string" && /^https:\/\//i.test(origin) && typeof token === "string") {
        return { origin, token, restored: true };
      }
    } catch {
      // 损坏的记录与缺失字段按同一方式清除。
    }
    await Storage.removeItem(accessKey);
    return null;
  });

  function disconnect(message = "") {
    const current = connection;
    connection = null;
    connectionError.set(message);
    if (current) void forgetAccess(current.saved);
    projects.set(null);
    selectedId.set(null);
    directoryError.set("");
    directoryRefreshing.set(false);
    nav.setRoutes([{ page: "connect" }]);
  }

  async function forgetAccess(saved: string) {
    // 其他标签页可能已完成下一次配对。
    try {
      if (await Storage.getItem(accessKey) === saved) await Storage.removeItem(accessKey);
    } catch {
      if (!disposed && !connection) connectionError.set("无法清除本机令牌，请在电脑端撤销授权。");
    }
  }

  async function refreshProjects() {
    const current = connection;
    if (!current || directoryRefreshing()) return;
    directoryRefreshing.set(true);
    try {
      const updated = await current.client.projects();
      if (connection !== current) return;
      projects.set(updated);
      directoryError.set("");
    } catch (error) {
      if (connection === current) directoryError.set(errorMessage(error, "无法加载项目与工作区。"));
    } finally {
      if (connection === current) directoryRefreshing.set(false);
    }
  }

  function syncWorkspaceStatus(wid: string, sessions: Session[]) {
    const nextStatus = summarizeWorkspaceStatus(sessions);
    projects.update((list) => {
      if (!list) return list;
      let changed = false;
      const updated = list.map((project) => {
        let projectChanged = false;
        const workspaces = project.workspaces.map((entry) => {
          if (entry.id !== wid || sameWorkspaceStatus(entry.status, nextStatus)) return entry;
          projectChanged = true;
          changed = true;
          return nextStatus ? { ...entry, status: nextStatus } : { id: entry.id, name: entry.name };
        });
        return projectChanged ? { ...project, workspaces } : project;
      });
      return changed ? updated : list;
    });
  }

  function openWorkspace(entry: WorkspaceEntry, initialFilter: SessionFilter = "全部") {
    Keyboard.dismiss();
    nav.push(createWorkspaceRoute(entry, initialFilter));
  }

  function refreshVisibleWorkspace(wid: string) {
    const route = nav.routes().find((item) => item.page === "workspace" && item.entry.id === wid);
    if (route?.page === "workspace") void refreshWorkspace(route, true);
  }

  async function refreshWorkspace(route: WorkspaceRoute, force = false) {
    const current = connection;
    if (!current || !nav.routes().includes(route) || (route.refreshing() && !force)) return;
    const revision = ++route.revision;
    const archived = route.archived();
    const active = () => connection === current && nav.routes().includes(route) && revision === route.revision;

    route.refreshing.set(true);
    try {
      const updated = await current.client.workspace(route.entry.id, archived);
      if (!active()) return;
      route.data.set(updated);
      if (!archived) syncWorkspaceStatus(updated.id, updated.sessions);
      selectedId.set(updated.id);
      route.error.set("");
    } catch (error) {
      if (active()) route.error.set(errorMessage(error, "无法刷新工作区。"));
    } finally {
      if (active()) route.refreshing.set(false);
    }
  }

  async function submit(route: Extract<Route, { page: "new" | "session" }>, draft: Draft, options?: SessionOptions) {
    const current = connection;
    const wid = route.workspace.entry.id;
    const original = draft.text();
    if (!current || !isTop(route) || draft.sending()) return;
    if (route.page === "session" && !original.trim()) return;

    draft.sending.set(true);
    draft.error.set("");
    try {
      if (route.page === "new") {
        if (!options) return;
        const { id } = await current.client.create(wid, { ...options, name: options.name?.trim() || undefined }, original);
        if (connection !== current) return;
        draft.options = undefined;
        if (draft.text() === original) draft.text.set("");
        if (isTop(route)) {
          if (draft.text()) {
            getDraft(current, wid, id).text.set(draft.text());
            draft.text.set("");
          }
          Keyboard.dismiss();
          nav.replace({ page: "session", workspace: route.workspace, id });
        }
        refreshVisibleWorkspace(wid);
      } else {
        const receipt = await current.client.send(wid, route.id, original);
        if (connection !== current) return;
        if (draft.text() === original) draft.text.set("");
        draft.receipt.set(receipt);
        patchSession(route.workspace, {
          id: route.id,
          status: receipt.state === "queued" ? "queued" : "running",
        });
      }
    } catch (error) {
      if (connection === current) {
        draft.error.set(errorMessage(error, route.page === "new" ? "无法创建会话。" : "无法发送消息。"));
      }
    } finally {
      if (connection === current) draft.sending.set(false);
    }
  }

  function getDraft(current: Connection, wid: string, id: string | null): Draft {
    let drafts = current.drafts.get(wid);
    if (!drafts) {
      drafts = new Map();
      current.drafts.set(wid, drafts);
    }
    const existing = drafts.get(id);
    if (existing) return existing;
    const draft = createDraft();
    drafts.set(id, draft);
    return draft;
  }

  function hasDraft(current: Connection, wid: string, id: string) {
    const draft = current.drafts.get(wid)?.get(id);
    return !!draft && (draft.sending() || !!draft.text());
  }

  async function setArchived(route: WorkspaceRoute, id: string, archived: boolean) {
    const current = connection;
    const wid = route.entry.id;
    if (!current || !isTop(route) || route.archived() === archived || !route.data()?.sessions.some((item) => item.id === id)) {
      throw new Error("会话状态已变化，请刷新后重试。");
    }
    if (archived && hasDraft(current, wid, id)) throw new Error("请先处理手机上的草稿或等待发送完成。");
    try {
      const warning = await current.client.setArchived(wid, id, archived);
      if (connection === current && route.archived() !== archived) {
        let nextSessions: Session[] | null = null;
        route.data.update((data) => {
          if (!data) return data;
          nextSessions = data.sessions.filter((item) => item.id !== id);
          return { ...data, sessions: nextSessions };
        });
        if (archived && nextSessions) syncWorkspaceStatus(wid, nextSessions);
      }
      return warning;
    } finally {
      if (connection === current) refreshVisibleWorkspace(wid);
    }
  }

  function patchSession(route: WorkspaceRoute, patch: Partial<Session> & { id: string }, prependIfMissing = false) {
    if (route.archived()) return;
    let synced: Session[] | null = null;
    route.data.update((current) => {
      if (!current) return current;
      const existing = current.sessions.find((item) => item.id === patch.id);
      if (!existing) {
        if (!prependIfMissing || !patch.name || !patch.agent || !patch.status) return current;
        const created: Session = {
          id: patch.id,
          name: patch.name,
          agent: patch.agent,
          status: patch.status,
          queued: patch.queued,
          updatedAt: patch.updatedAt,
          error: patch.error,
        };
        synced = [created, ...current.sessions];
        return { ...current, sessions: synced };
      }
      const next: Session = {
        ...existing,
        ...patch,
        queued: "queued" in patch ? patch.queued : existing.queued,
        error: "error" in patch ? patch.error : (patch.status && patch.status !== "failed" ? undefined : existing.error),
      };
      if (existing.name === next.name && existing.agent === next.agent && existing.status === next.status
        && existing.queued === next.queued && existing.updatedAt === next.updatedAt && existing.error === next.error) {
        return current;
      }
      synced = current.sessions.map((item) => item.id === patch.id ? next : item);
      return { ...current, sessions: synced };
    });
    if (synced) syncWorkspaceStatus(route.entry.id, synced);
  }

  function updateSession(route: WorkspaceRoute, conversation: Conversation) {
    const { id, name, agent, status, queued, updatedAt, error } = conversation;
    patchSession(route, { id, name, agent, status, queued, updatedAt, error }, true);
  }

  async function markSessionRead(route: WorkspaceRoute, id: string): Promise<string | null> {
    const current = connection;
    if (!current) return null;
    try {
      const result = await current.client.markRead(route.entry.id, id);
      if (connection !== current) return null;
      patchSession(route, { id, status: result.status });
      return result.status;
    } catch {
      return null;
    }
  }

  function goBack(route: Route) {
    if (!isTop(route)) return;
    Keyboard.dismiss();
    nav.pop();
  }

  let wasBackground = false;
  effect(() => {
    const state = lifecycle();
    const top = nav.routes().at(-1);
    const resumed = wasBackground && state === "active";
    wasBackground = state !== "active";
    if (state !== "active" || !top) return;
    if (top.page === "workspace") {
      const refresh = () => { void refreshWorkspace(top); };
      untracked(refresh);
      const timer = setInterval(refresh, 15_000);
      cleanup(() => clearInterval(timer));
    } else if (top.page === "directory") {
      const refresh = () => { void refreshProjects(); };
      if (resumed) untracked(refresh);
      const timer = setInterval(refresh, 15_000);
      cleanup(() => clearInterval(timer));
    }
  });

  return (
    <NavStack state={nav} style={{ flex: 1 }}>
      {(route) => {
        if (route.page === "connect") {
          return <ConnectionScreen
            pending={connecting()} error={connectionError()} canScan={canScan()}
            onConnect={(address, token) => openConnection(() => ({ origin: address.trim(), token: token.trim() }), true)}
            onPastePair={pastePair} onScan={scanPair}
          />;
        }
        if (route.page === "directory") {
          return <DirectoryScreen
            projects={projects()} currentId={selectedId()} refreshing={directoryRefreshing()} error={directoryError()}
            onRefresh={() => { void refreshProjects(); }} onDisconnect={() => disconnect()}
            onOpen={(entry, initialFilter) => { if (isTop(route)) openWorkspace(entry, initialFilter); }}
          />;
        }
        if (route.page === "workspace") {
          const current = connection!;
          return (
            <WorkspaceScreen
              name={route.entry.name}
              workspace={route.data()}
              initialFilter={route.initialFilter}
              archived={route.archived()}
              hasDraft={(id) => isTop(route) && hasDraft(current, route.entry.id, id)}
              onArchivedChange={(archived) => {
                if (!isTop(route) || archived === route.archived()) return;
                Keyboard.dismiss();
                route.data.set(null);
                route.error.set("");
                route.archived.set(archived);
                void refreshWorkspace(route, true);
              }}
              onArchive={(id, archived) => setArchived(route, id, archived)}
              refreshing={route.refreshing()}
              error={route.error()}
              onRefresh={() => { void refreshWorkspace(route); }}
              onBack={() => goBack(route)}
              onDisconnect={() => disconnect()}
              onOpen={(id) => {
                if (!isTop(route) || route.archived()) return;
                Keyboard.dismiss();
                nav.push({ page: "session", workspace: route, id });
              }}
              onNew={() => {
                if (!isTop(route) || route.archived()) return;
                Keyboard.dismiss();
                nav.push({ page: "new", workspace: route });
              }}
            />
          );
        }
        const current = connection!;
        const wid = route.workspace.entry.id;
        const active = () => connection === current && isTop(route) && lifecycle() === "active";
        if (route.page === "config") {
          return <SessionConfigScreen active={active} onBack={() => goBack(route)}
            read={() => current.client.config(wid, route.id)}
            connect={() => current.client.config(wid, route.id, { action: "connect" })}
            apply={(version, field, value) => current.client.config(wid, route.id, { version, field, value })}
            onSync={(config) => patchSession(route.workspace, { id: config.id, name: config.name, agent: config.agent, status: config.status })} />;
        }
        if (route.page === "tasks") {
          return <TaskScreen active={active} onBack={() => goBack(route)}
            read={() => current.client.tasks(wid, route.id)}
            control={(version, action, message) => current.client.control(wid, route.id, version, action, message)}
            onSync={(state) => patchSession(route.workspace, {
              id: state.id,
              name: state.name,
              status: state.status,
              queued: state.queue.length || undefined,
            })} />;
        }
        const draft = getDraft(current, wid, route.page === "new" ? null : route.id);
        const composer = {
          draft: draft.text,
          setDraft: (text: string) => draft.text.set(text),
          sending: draft.sending,
          error: draft.error,
          onSend: (options?: SessionOptions) => { void submit(route, draft, options); },
        };
        if (route.page === "new") {
          return <NewSessionScreen
            {...composer}
            workspaceName={route.workspace.data()?.name ?? route.workspace.entry.name}
            providers={current.client.providers}
            initial={draft.options}
            onChange={(options) => { draft.options = options; }}
            onBack={() => goBack(route)}
          />;
        }

        const openPanel = (page: "tasks" | "config") => {
          if (!active()) return;
          Keyboard.dismiss();
          nav.push({ page, workspace: route.workspace, id: route.id });
        };
        return (
          <SessionScreen
            {...composer}
            id={route.id}
            summary={route.workspace.data()?.sessions.find((item) => item.id === route.id)}
            receipt={draft.receipt}
            active={active}
            onTasks={() => openPanel("tasks")}
            onConfig={() => openPanel("config")}
            read={() => current.client.read(wid, route.id)}
            onRead={(conversation) => updateSession(route.workspace, conversation)}
            onMarkRead={() => markSessionRead(route.workspace, route.id)}
            onBack={() => goBack(route)}
          />
        );
      }}
    </NavStack>
  );
}

function errorMessage(error: unknown, fallback: string) {
  return error instanceof Error && error.message.trim() ? error.message : fallback;
}

mount(App);
