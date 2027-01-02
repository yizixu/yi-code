import { cleanup, Clipboard, effect, host, Keyboard, lifecycle, platform, signal, untracked, UrlScheme } from "nsh";
import { createNavStack, NavStack } from "nsh/base";
import {
  connect, type DirectoryData, type GroupSummary, type WorkspaceEntry, type WorkspaceStatus,
  type Workspace, type Session, type Conversation, type Client, type SessionOptions,
} from "./api";
import { pair, type Access, type Dial, type Workbench } from "./channel";
import { Transport } from "./transport";
import { clearPages, observeDevices, remember, savedDevices } from "./storage";
import { ConnectionScreen, DirectoryScreen, NewSessionScreen, SessionConfigScreen, SessionScreen, WorkspaceScreen, type SessionFilter } from "./screens";
import { FlowchartScreen } from "./flowchart";
import { GroupScreen } from "./groups";
import { SchedulesScreen } from "./schedules";
import { pageSync } from "./sync";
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
  };
}

function summarizeWorkspaceStatus(sessions: Session[], groups?: GroupSummary[]): WorkspaceStatus | undefined {
  let pending = 0;
  let running = 0;
  let unread = 0;
  const countStatus = (status: string) => {
    switch (status) {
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
  };
  for (const session of sessions) countStatus(session.status);
  for (const group of groups ?? []) {
    if (group.unreadMention) unread++;
    else countStatus(group.status);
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
type Route = { page: "connect" } | { page: "directory" } | { page: "schedules" } | WorkspaceRoute
  | { page: "new"; workspace: WorkspaceRoute }
  | { page: "session"; workspace: WorkspaceRoute; id: string }
  | { page: "group"; workspace: WorkspaceRoute; id: string }
  | { page: "flowchart"; workspace: WorkspaceRoute }
  | { page: "config"; workspace: WorkspaceRoute; id: string }
  | { page: "tasks"; workspace: WorkspaceRoute; id: string };

function createDraft() {
  return {
    text: signal(""),
    sending: signal(false),
    error: signal(""),
    options: undefined as SessionOptions | undefined,
  };
}

type Draft = ReturnType<typeof createDraft>;
type Connection = { client: Client; drafts: Map<string, Map<string | null, Draft>>; transport: Transport; device: Workbench };

export function App(dial: Dial) {
  const nav = createNavStack<Route>([{ page: "connect" }]);
  const draftsByDevice = new Map<string, Connection["drafts"]>();
  const directory = signal<DirectoryData | null>(null);
  const selectedId = signal<string | null>(null);
  const connecting = signal(false);
  const connectionError = signal("");
  const canScan = signal(false);
  const devices = signal<Workbench[]>([]);
  const access = signal<Access | undefined>(undefined);
  const canWrite = () => access()?.role === "operator";
  const directoryRefreshing = signal(false);
  const directoryError = signal("");
  let connection: Connection | null = null;
  let disposed = false;

  const isTop = (route: Route) => nav.routes().at(-1) === route;
  let opening: Transport | undefined;
  cleanup(() => {
    disposed = true;
    opening?.close();
    connection?.transport.close();
    connection = null;
  });

  cleanup(observeDevices((list) => {
    devices.set(list);
    const current = connection?.device;
    if (current && !list.some((item) => item.publicKey === current.publicKey)) {
      draftsByDevice.delete(current.publicKey);
      disconnect("本机授权已移除，请重新选择工作台。");
    }
  }));

  function disconnect(message = "") {
    const keepCachedPages = !message;
    connection?.transport.close(keepCachedPages);
    connection = null;
    access.set(undefined);
    connectionError.set(message);
    directory.set(null);
    selectedId.set(null);
    directoryError.set("");
    directoryRefreshing.set(false);
    nav.setRoutes([{ page: "connect" }]);
  }

  async function forget(device: Workbench, revoked = false) {
    if (revoked) disconnect("访问授权已失效或已撤销，请重新配对。");
    draftsByDevice.delete(device.publicKey);
    devices.update((list) => list.filter((item) => item.publicKey !== device.publicKey));
    try {
      await Promise.all([remember(devices()), clearPages(device)]);
    } catch {
      connectionError.set("无法清除本机记录，请检查存储权限。");
    }
  }

  function switchDevice() {
    disconnect();
    void remember(devices()).catch((reason) => connectionError.set(reason.message));
  }

  async function openConnection(select: () => Promise<Workbench | string | null>) {
    if (connecting()) return;
    connecting.set(true);
    connectionError.set("");
    try {
      const selection = await select();
      if (!selection || disposed) return;
      const target = typeof selection === "string" ? pair(selection.trim()) : { device: selection };
      const transport: Transport = new Transport(target.device, dial, (status) => {
        if (connection?.transport !== transport) return;
        access.set(status);
        if (!status) return;
        const previous = connection.device;
        if (status.role === previous.role && status.name === previous.name && status.workspace === previous.workspace) return;
        const updated = { ...previous, ...status };
        connection.device = updated;
        devices.update((list) => list.map((item) => item.publicKey === previous.publicKey ? updated : item));
        void remember(devices(), updated.host).catch((reason) => directoryError.set(reason.message));
      }, () => {
        if (connection?.transport === transport) void forget(connection.device, true);
      });
      opening = transport;
      // Saved devices can enter the directory offline. A new device must first
      // authenticate with the host, and only its own key is persisted.
      let device: Workbench;
      if ("invite" in target) {
        const channel = await transport.open(target.invite);
        device = { ...target.device, ...channel.access };
        access.set(channel.access);
      } else {
        device = target.device;
      }
      if (disposed) return;
      const previous = devices().find((item) => item.host === device.host);
      const next = [device, ...devices().filter((item) => item.host !== device.host)];
      await remember(next, device.host);
      if (previous && previous.publicKey !== device.publicKey) {
        draftsByDevice.delete(previous.publicKey);
        await clearPages(previous);
      }
      if (disposed) return;
      devices.set(next);
      const drafts = draftsByDevice.get(device.publicKey) ?? new Map();
      draftsByDevice.set(device.publicKey, drafts);
      connection = { client: connect(transport), drafts, transport, device };
      opening = undefined;
      Keyboard.dismiss();
      nav.replace({ page: "directory" });
    } catch (error) {
      if (!disposed) connectionError.set(errorMessage(error, "无法连接工作台。"));
    } finally {
      opening?.close();
      opening = undefined;
      if (!disposed) connecting.set(false);
    }
  }

  function pastePair(link?: string) {
    return openConnection(async () => {
      if (link !== undefined) return link;
      try {
        return await Clipboard.readText();
      } catch {
        throw new Error("无法读取剪贴板，请将链接粘贴到配对链接框。");
      }
    });
  }

  function scanPair() {
    return openConnection(async () => {
      const link = await host.call("pair.scan", null, { timeout: 0 });
      if (link === null) return null;
      if (typeof link !== "string") throw new Error("扫码结果无效，请重新扫码。");
      return link;
    });
  }

  void openConnection(async () => {
    const saved = await savedDevices();
    devices.set(saved.devices);
    if (host.available()) {
      const initial = await host.call("pair.startup") as { link: string | null; canScan: boolean; startupError: boolean };
      canScan.set(initial.canScan === true);
      if (initial.startupError) throw new Error("无法清除地址中的配对链接，请重新打开页面。");
      if (typeof initial.link === "string" && platform.os === "web") {
        const url = new URL(initial.link);
        url.hash = "";
        UrlScheme.setUrl(url.href);
      }
      if (typeof initial.link === "string") return initial.link;
    }
    return saved.devices.find((item) => item.host === saved.active) ?? null;
  });

  const directorySync = pageSync<DirectoryData>(
    (sync) => connection!.client.projects(sync),
    (next) => {
      directory.set(next);
      directoryError.set("");
    },
    (reason) => directoryError.set(errorMessage(reason, "无法加载项目与工作区。")),
    directoryRefreshing.set,
  );

  function syncWorkspaceStatus(wid: string, sessions: Session[], groups?: GroupSummary[]) {
    const nextStatus = summarizeWorkspaceStatus(sessions, groups);
    directory.update((current) => {
      if (!current) return current;
      let changed = false;
      const updated = current.projects.map((project) => {
        let projectChanged = false;
        const workspaces = project.workspaces.map((entry) => {
          if (entry.id !== wid || sameWorkspaceStatus(entry.status, nextStatus)) return entry;
          projectChanged = true;
          changed = true;
          const { status: _prev, ...rest } = entry;
          return nextStatus ? { ...rest, status: nextStatus } : rest;
        });
        return projectChanged ? { ...project, workspaces } : project;
      });
      return changed ? { ...current, projects: updated } : current;
    });
  }

  function openWorkspace(entry: WorkspaceEntry, initialFilter: SessionFilter = "全部") {
    Keyboard.dismiss();
    nav.push(createWorkspaceRoute(entry, initialFilter));
  }

  function openSessionFromDirectory(workspaceId: string, workspaceName: string, sessionId: string) {
    Keyboard.dismiss();
    const wsRoute = createWorkspaceRoute({ id: workspaceId, name: workspaceName });
    nav.setRoutes([...nav.routes(), wsRoute, { page: "session", workspace: wsRoute, id: sessionId }]);
  }

  async function startBotFromDirectory(botId: string, workspaceId: string, workspaceName: string, text?: string) {
    const current = connection;
    if (!current || !canWrite()) return;
    const { id } = await current.client.runBot(workspaceId, botId, text);
    if (connection !== current || disposed) return;
    openSessionFromDirectory(workspaceId, workspaceName, id);
  }

  let refreshWorkspace: (() => void) | undefined;

  async function submit(route: Extract<Route, { page: "new" | "session" }>, draft: Draft, options?: SessionOptions) {
    const current = connection;
    const wid = route.workspace.entry.id;
    const original = draft.text();
    if (!current || !canWrite() || !isTop(route) || draft.sending()) return;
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
      } else {
        const receipt = await current.client.send(wid, route.id, original);
        if (connection !== current) return;
        if (draft.text() === original) draft.text.set("");
        patchSession(route.workspace, {
          id: route.id,
          status: receipt.state === "queued" ? "queued" : "running",
        });
      }
    } catch (error) {
      if (draftsByDevice.has(current.device.publicKey)) {
        draft.error.set(errorMessage(error, route.page === "new" ? "无法创建会话。" : "无法发送消息。"));
      }
    } finally {
      draft.sending.set(false);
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
    const warning = await current.client.setArchived(wid, id, archived);
    if (connection === current && route.archived() !== archived) {
      const data = route.data();
      if (data?.sessions.some(item => item.id === id)) {
        const sessions = data.sessions.filter(item => item.id !== id);
        route.data.set({ ...data, sessions });
        if (archived) syncWorkspaceStatus(wid, sessions, data.groups);
      }
    }
    return warning;
  }

  function patchSession(route: WorkspaceRoute, patch: Partial<Session> & { id: string }, prependIfMissing = false) {
    if (route.archived()) return;
    let synced: Session[] | null = null;
    let syncedGroups: GroupSummary[] | undefined;
    route.data.update((current) => {
      if (!current) return current;
      syncedGroups = current.groups;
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
          botId: patch.botId,
          botName: patch.botName,
          botAvatar: patch.botAvatar,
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
        && existing.queued === next.queued && existing.updatedAt === next.updatedAt && existing.error === next.error
        && existing.botId === next.botId && existing.botName === next.botName) {
        return current;
      }
      synced = current.sessions.map((item) => item.id === patch.id ? next : item);
      return { ...current, sessions: synced };
    });
    if (synced) syncWorkspaceStatus(route.entry.id, synced, syncedGroups);
  }

  function updateSession(route: WorkspaceRoute, conversation: Conversation) {
    const { id, name, agent, status, queued, updatedAt, error, botId, botName, botAvatar } = conversation;
    patchSession(route, { id, name, agent, status, queued, updatedAt, error, botId, botName, botAvatar }, true);
  }

  async function markSessionRead(route: WorkspaceRoute, id: string): Promise<string | null> {
    const current = connection;
    if (!current || !canWrite()) return null;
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

  effect(() => {
    const top = nav.routes().at(-1);
    const current = connection;
    if (lifecycle() !== "active" || !current || !top) return;
    if (top.page === "directory") {
      untracked(() => directorySync.start(!directory()));
      cleanup(directorySync.stop);
    } else if (top.page === "workspace") {
      const archived = top.archived();
      const watcher = pageSync<Workspace>(
        (sync) => current.client.workspace(top.entry.id, archived, sync),
        (updated) => {
          top.data.set(updated);
          if (!archived) syncWorkspaceStatus(updated.id, updated.sessions, updated.groups);
          selectedId.set(updated.id);
          top.error.set("");
        },
        (reason) => top.error.set(errorMessage(reason, "无法刷新工作区。")),
        top.refreshing.set,
      );
      refreshWorkspace = watcher.start;
      untracked(() => watcher.start(!top.data()));
      cleanup(() => {
        refreshWorkspace = undefined;
        watcher.stop();
      });
    }
  });

  return (
    <NavStack state={nav} style={{ flex: 1 }}>
      {(route) => {
        if (route.page === "connect") {
          return <ConnectionScreen
            pending={connecting()} error={connectionError()} canScan={canScan()}
            devices={devices()} onSelect={(item) => openConnection(async () => item)} onForget={forget}
            onPastePair={pastePair} onScan={scanPair}
          />;
        }
        if (route.page === "directory") {
          const device = connection!.device;
          return <DirectoryScreen
            name={access()?.name ?? device.name}
            role={access()?.role ?? device.role}
            online={!!access()}
            writable={canWrite()}
            projects={directory()?.projects ?? null}
            bots={directory()?.bots ?? []}
            canSchedule={directory()?.canSchedule ?? false}
            scheduleCount={directory()?.scheduleCount}
            currentId={selectedId()}
            refreshing={directoryRefreshing()}
            error={directoryError()}
            onRefresh={() => directorySync.start()}
            onDisconnect={switchDevice}
            onOpenSchedules={() => {
              if (!isTop(route)) return;
              Keyboard.dismiss();
              nav.push({ page: "schedules" });
            }}
            onOpenBotSession={(wid, wName, sessionId) => {
              if (isTop(route)) openSessionFromDirectory(wid, wName, sessionId);
            }}
            onStartBot={(botId, wid, wName, text) => startBotFromDirectory(botId, wid, wName, text)}
            onOpen={(entry, initialFilter) => { if (isTop(route)) openWorkspace(entry, initialFilter); }}
          />;
        }
        if (route.page === "schedules") {
          const current = connection!;
          return <SchedulesScreen
            writable={canWrite() && !!access()}
            load={() => current.client.schedules()}
            onAction={(id, action) => current.client.scheduleAction(id, action)}
            onBack={() => goBack(route)}
          />;
        }
        if (route.page === "workspace") {
          const current = connection!;
          return (
            <WorkspaceScreen
              writable={canWrite()} online={!!access()}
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
              }}
              onArchive={(id, archived) => setArchived(route, id, archived)}
              refreshing={route.refreshing()}
              error={route.error()}
              onRefresh={() => refreshWorkspace?.()}
              onBack={() => goBack(route)}
              onDisconnect={switchDevice}
              onOpen={(id) => {
                if (!isTop(route) || route.archived()) return;
                Keyboard.dismiss();
                nav.push({ page: "session", workspace: route, id });
              }}
              onOpenGroup={(id) => {
                if (!isTop(route) || route.archived()) return;
                Keyboard.dismiss();
                nav.push({ page: "group", workspace: route, id });
              }}
              onOpenFlowchart={() => {
                if (!isTop(route) || route.archived() || route.data()?.scratch) return;
                Keyboard.dismiss();
                nav.push({ page: "flowchart", workspace: route });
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
        if (route.page === "flowchart") {
          return <FlowchartScreen
            workspaceName={route.workspace.data()?.name ?? route.workspace.entry.name}
            writable={canWrite() && !!access()}
            load={() => current.client.flowchart(wid)}
            onStartAi={async (name, prompt) => {
              const entries = await current.client.providers();
              const chosen = entries.find((item) => item.agent === "codex") ?? entries[0];
              if (!chosen) throw new Error("请先在桌面工作台启用智能体。");
              const { id } = await current.client.create(wid, { agent: chosen.agent, name }, prompt);
              if (connection === current && isTop(route)) {
                Keyboard.dismiss();
                nav.replace({ page: "session", workspace: route.workspace, id });
              }
            }}
            onBack={() => goBack(route)}
          />;
        }
        if (route.page === "group") {
          const groupDraft = getDraft(current, wid, `group:${route.id}`);
          return <GroupScreen
            writable={canWrite()}
            online={!!access()}
            active={active}
            draft={groupDraft.text}
            setDraft={(text) => groupDraft.text.set(text)}
            bots={directory()?.bots ?? []}
            read={(sync) => current.client.group(wid, route.id, sync)}
            providers={() => current.client.providers()}
            onSend={async (text, mode, to) => {
              await current.client.sendGroup(wid, route.id, text, mode, to);
            }}
            onControl={async (req) => {
              const res = await current.client.controlGroup(wid, route.id, req);
              if (connection === current) {
                if (req.action === "read") {
                  route.workspace.data.update((ws) => {
                    if (!ws?.groups) return ws;
                    const groups = ws.groups.map((g) => g.id === route.id ? { ...g, unreadMention: false } : g);
                    syncWorkspaceStatus(wid, ws.sessions, groups);
                    return { ...ws, groups };
                  });
                } else if (req.action === "delete") {
                  route.workspace.data.update((ws) => {
                    if (!ws?.groups) return ws;
                    const groups = ws.groups.filter((g) => g.id !== route.id);
                    syncWorkspaceStatus(wid, ws.sessions, groups);
                    return { ...ws, groups };
                  });
                }
              }
              return res;
            }}
            onDeleted={() => goBack(route)}
            onBack={() => goBack(route)}
          />;
        }
        if (route.page === "config") {
          return <SessionConfigScreen writable={canWrite()} online={!!access()} active={active} onBack={() => goBack(route)}
            read={(sync) => current.client.readConfig(wid, route.id, sync)}
            connect={() => current.client.config(wid, route.id, { action: "connect" })}
            apply={(version, field, value) => current.client.config(wid, route.id, { version, field, value })}
            loadExtensionsCatalog={() => current.client.extensionsCatalog()}
            applyExtensions={(payload) => current.client.setExtensions(wid, route.id, payload)}
            onSync={(config) => patchSession(route.workspace, { id: config.id, name: config.name, agent: config.agent, status: config.status })} />;
        }
        if (route.page === "tasks") {
          return <TaskScreen writable={canWrite()} online={!!access()} active={active} onBack={() => goBack(route)}
            read={(sync) => current.client.tasks(wid, route.id, sync)}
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
            writable={canWrite()}
            workspaceName={route.workspace.data()?.name ?? route.workspace.entry.name}
            providers={current.client.providers}
            bots={directory()?.bots ?? []}
            extensionsCatalog={() => current.client.extensionsCatalog()}
            initial={draft.options}
            onChange={(options) => { draft.options = options; }}
            onRunBot={async (botId, text) => {
              const { id } = await current.client.runBot(wid, botId, text);
              if (connection === current && isTop(route)) {
                Keyboard.dismiss();
                nav.replace({ page: "session", workspace: route.workspace, id });
              }
            }}
            onCreateGroup={async (payload) => {
              const { id } = await current.client.createGroup(wid, payload);
              if (connection === current && isTop(route)) {
                Keyboard.dismiss();
                nav.replace({ page: "group", workspace: route.workspace, id });
              }
            }}
            onBack={() => goBack(route)}
          />;
        }

        const openPanel = (page: "tasks" | "config") => {
          if (!active()) return;
          Keyboard.dismiss();
          nav.push({ page, workspace: route.workspace, id: route.id });
        };
        return (
          <SessionScreen writable={canWrite()} online={!!access()}
            {...composer}
            summary={route.workspace.data()?.sessions.find((item) => item.id === route.id)}
            active={active}
            onAnswer={(submission) => current.client.answer(wid, route.id, submission)}
            onTasks={() => openPanel("tasks")}
            onConfig={() => openPanel("config")}
            read={(sync) => current.client.read(wid, route.id, sync)}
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

