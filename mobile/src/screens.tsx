import {
  Canvas, cleanup, Clipboard, colorScheme, effect, keyboardFrame, List, platform, safeArea, Scroll, signal, Text, untracked, View,
  type InputRef, type JSX, type ListRef, type ViewStyle,
} from "nsh";
import { Button, Input, NavPage, Select, TextView } from "nsh/base";
import type { Choice, Client, Conversation, Project, Provider, Session, SessionOptions, Workspace, WorkspaceEntry } from "./api";
import { color, field, layout, type } from "./styles";

const paths = {
  back: [[[14.5, 5], [7.5, 12], [14.5, 19]]],
  next: [[[9.5, 6], [15.5, 12], [9.5, 18]]],
  down: [[[6, 9], [12, 15], [18, 9]]],
  search: [[[15.5, 15.5], [20, 20]]],
  new: [[[5, 12], [19, 12]], [[12, 5], [12, 19]]],
  enter: [[[20, 5], [20, 13], [18, 15], [4, 15]], [[9, 10], [4, 15], [9, 20]]],
  copy: [[[15, 5], [15, 3], [3, 3], [3, 15], [5, 15]], [[9, 9], [21, 9], [21, 21], [9, 21], [9, 9]]],
  check: [[[5, 12], [10, 17], [19, 7]]],
  layers: [[[3, 7], [12, 3], [21, 7], [12, 11], [3, 7]], [[3, 12], [12, 16], [21, 12]], [[3, 17], [12, 21], [21, 17]]],
  terminal: [[[4, 6], [10, 12], [4, 18]], [[12, 18], [20, 18]]],
  latest: [[[12, 4], [12, 17]], [[6, 11], [12, 17], [18, 11]], [[5, 21], [19, 21]]],
  refresh: [[[20, 4], [20, 9], [15, 9]], [[4, 20], [4, 15], [9, 15]]],
  leave: [[[10, 4], [5, 4], [5, 20], [10, 20]], [[10, 12], [20, 12]], [[16, 8], [20, 12], [16, 16]]],
  folder: [[[3, 7], [9, 7], [11, 9], [21, 9], [21, 19], [3, 19], [3, 7]]],
  chat: [[[4, 4.5], [20, 4.5], [20, 16], [11, 16], [6, 20], [6, 16], [4, 16], [4, 4.5]], [[8, 10], [16, 10]]],
  lock: [[[6, 10], [18, 10], [18, 20], [6, 20], [6, 10]], [[9, 10], [9, 7], [10.5, 5], [13.5, 5], [15, 7], [15, 10]], [[12, 14], [12, 16]]],
  info: [[[12, 10.5], [12, 16]], [[12, 7.5], [12, 7.6]]],
};

type IconName = keyof typeof paths | "brand";

function Icon(props: { name: IconName; size?: number; tint?: string }) {
  return (
    <Canvas
      accessible={false}
      style={{ width: props.size ?? 20, height: props.size ?? 20, flexShrink: 0, pointerEvents: "none" }}
      draw={(ctx, size) => {
        ctx.scale(size.width / 24, size.height / 24);
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        ctx.strokeStyle = props.tint ?? color.ink;
        if (props.name === "brand") {
          ctx.lineWidth = 3.24;
          ctx.beginPath();
          ctx.moveTo(16.56, 5.76);
          ctx.lineTo(8.64, 18.48);
          ctx.stroke();
          ctx.fillStyle = "#A69BFF";
          ctx.beginPath();
          ctx.arc(7.92, 8.4, 2.2, 0, Math.PI * 2);
          ctx.fill();
          return;
        }
        ctx.lineWidth = 1.7;
        ctx.beginPath();
        for (const [first, ...points] of paths[props.name]) {
          ctx.moveTo(first[0], first[1]);
          for (const [x, y] of points) ctx.lineTo(x, y);
        }
        if (props.name === "refresh") {
          ctx.moveTo(19.5, 8.5);
          ctx.arc(12, 12, 8, -0.46, -2.92, true);
          ctx.moveTo(4.5, 15.5);
          ctx.arc(12, 12, 8, 2.68, 0.22, true);
        } else if (props.name === "search") {
          ctx.moveTo(17.5, 10.5);
          ctx.arc(10.5, 10.5, 7, 0, Math.PI * 2);
        } else if (props.name === "info") {
          ctx.moveTo(21.2, 12);
          ctx.arc(12, 12, 9.2, 0, Math.PI * 2);
        }
        ctx.stroke();
      }}
    />
  );
}

function Tile(props: { icon: IconName; size: number; iconSize: number }) {
  return (
    <View style={{ ...layout.center, flexShrink: 0, width: props.size, height: props.size, borderRadius: Math.round(props.size * 0.28),
      backgroundColor: props.icon === "brand" ? "#181B30" : color.accentWash,
      backgroundImage: props.icon === "brand" ? "linear-gradient(145deg, #393C55, #101325)" : undefined }}>
      <Icon name={props.icon} size={props.iconSize} tint={props.icon === "brand" ? color.white : color.accent} />
    </View>
  );
}

export function Screen(props: { title: string; children: JSX.Element; avoidKeyboard?: boolean }) {
  return (
    <NavPage title={props.title} headerVisible={false} statusBar={{ foreground: colorScheme() === "dark" ? "light" : "dark" }}>
      <View style={{
        ...layout.screen,
        paddingTop: "env(safe-area-inset-top)",
        paddingLeft: "env(safe-area-inset-left)",
        paddingRight: "env(safe-area-inset-right)",
        paddingBottom: props.avoidKeyboard ? "env(keyboard-inset-height)" : 0,
      }}>
        {props.children}
      </View>
    </NavPage>
  );
}

export function Action(props: {
  label: string;
  icon?: IconName;
  onPress: () => void;
  primary?: boolean;
  danger?: boolean;
  iconOnly?: boolean;
  disabled?: boolean;
  busy?: boolean;
  style?: ViewStyle;
}) {
  const foreground = () => {
    if (props.disabled) return color.secondary;
    if (props.primary) return color.onAccent;
    if (props.danger) return color.danger;
    return props.iconOnly ? color.body : color.accent;
  };
  return (
    <Button
      accessibilityLabel={props.label}
      onPress={props.onPress}
      disabled={props.disabled}
      busy={props.busy}
      style={{
        ...layout.row, ...layout.center, minHeight: 44, minWidth: 44, flexShrink: 0, gap: 7,
        paddingHorizontal: props.iconOnly ? 0 : 16,
        backgroundColor: props.primary ? color.accent : undefined,
        boxShadow: props.primary && !props.disabled ? `0 3px 8px ${color.shadow}` : undefined,
        borderRadius: 10,
        ...props.style,
      }}
      activeStyle={{ backgroundColor: props.primary ? color.accentPressed : color.accentWash }}
      disabledStyle={layout.disabled}
      focusVisibleStyle={{ borderWidth: 2, borderColor: color.accent }}
    >
      {props.icon && <Icon name={props.icon} tint={foreground()} />}
      {!props.iconOnly && <Text style={{ ...type.label, color: foreground(), textAlign: "center", flexShrink: 1 }}>{props.label}</Text>}
    </Button>
  );
}

export function Notice(props: { message: string }) {
  return (
    <View role="alert" accessibilityLiveRegion="polite" style={{
      flexDirection: "row", alignItems: "flex-start", gap: 8,
      backgroundColor: color.neutral, borderRadius: 12, padding: 12,
    }}>
      <Icon name="info" size={18} tint={color.secondary} />
      <Text style={{ ...type.muted, color: color.ink, flex: 1 }}>{props.message}</Text>
    </View>
  );
}

function EmptyState(props: { icon: IconName; title: string; description?: string }) {
  return (
    <View style={{ alignItems: "center", gap: 10, paddingHorizontal: 12, paddingVertical: 32 }}>
      <Tile icon={props.icon} size={52} iconSize={24} />
      <Text style={{ ...type.heading, textAlign: "center" }}>{props.title}</Text>
      {props.description ? <Text style={{ ...type.muted, textAlign: "center", maxWidth: 280 }}>{props.description}</Text> : null}
    </View>
  );
}

export function ConnectionScreen(props: {
  pending: boolean;
  error: string;
  canScan: boolean;
  onConnect: (address: string, token: string) => Promise<void>;
  onPastePair: (link?: string) => Promise<void>;
  onScan: () => Promise<void>;
}) {
  const address = signal("");
  const token = signal("");
  let tokenField: InputRef | undefined;
  const canConnect = () => !props.pending && !!address().trim() && !!token().trim();
  const submit = () => { if (canConnect()) void props.onConnect(address(), token()); };

  return (
    <Screen title="连接工作台" avoidKeyboard>
      <Scroll
        style={layout.flex}
        contentStyle={{ flexGrow: 1 }}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="on-drag"
      >
        <View style={{ ...layout.formColumn, gap: 22, paddingTop: 36, paddingBottom: 24 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
          <View style={{ ...layout.row, gap: 11 }}>
            <Tile icon="brand" size={36} iconSize={30} />
            <Text style={type.wordmark}>yi-code</Text>
          </View>
          <View style={{ gap: 8 }}>
            <Text role="header" style={type.hero}>连接工作台</Text>
            <Text style={type.muted}>打开电脑端「设置 → 移动端」，生成配对二维码或链接。</Text>
          </View>
          <View style={{ gap: 16 }}>
            <View style={{ gap: 6 }}>
              {props.canScan ? <Action label="扫描配对二维码" primary disabled={props.pending} onPress={() => { void props.onScan(); }} /> : null}
              <Action label="粘贴配对链接" primary={!props.canScan} disabled={props.pending} onPress={() => { void props.onPastePair(); }} />
              {!props.canScan && <Text style={type.small}>也可以用系统相机扫码，打开网页自动连接。</Text>}
            </View>
            <View style={{ ...layout.row, gap: 12 }}>
              <View style={{ flex: 1, height: 1, backgroundColor: color.line }} />
              <Text style={type.small}>手动连接</Text>
              <View style={{ flex: 1, height: 1, backgroundColor: color.line }} />
            </View>
            <View style={{ gap: 7 }}>
              <Text style={type.label}>工作台地址</Text>
              <Input
                accessibilityLabel="工作台地址"
                testID="workspace-address"
                value={address()}
                onChange={({ value }) => {
                  if (/#pair=[A-Za-z0-9_-]{43}$/.test(value)) {
                    address.set("");
                    void props.onPastePair(value);
                  } else address.set(value);
                }}
                onSubmit={() => tokenField?.focus()}
                submitBehavior="submit"
                placeholder="https://"
                keyboardType="url"
                returnKeyType="next"
                autoCorrect={false}
                autoCapitalize="none"
                autoComplete="off"
                readonly={props.pending}
                focusStyle={layout.focus}
                style={field}
              />
            </View>
            <View style={{ gap: 7 }}>
              <Text style={type.label}>访问令牌</Text>
              <Input
                ref={(ref) => { tokenField = ref; }}
                accessibilityLabel="访问令牌"
                testID="access-token"
                value={token()}
                onChange={({ value }) => token.set(value)}
                onSubmit={submit}
                submitBehavior="submit"
                placeholder="粘贴网关生成的令牌"
                masked
                returnKeyType="go"
                autoCorrect={false}
                autoCapitalize="none"
                autoComplete="off"
                readonly={props.pending}
                focusStyle={layout.focus}
                style={field}
              />
            </View>
            {props.error ? <Notice message={props.error} /> : null}
            <Action label={props.pending ? "正在连接…" : "连接工作台"} primary disabled={!canConnect()} busy={props.pending} onPress={submit} />
            <View style={{ ...layout.row, gap: 6, justifyContent: "center" }}>
              <Icon name="lock" size={16} tint={color.secondary} />
              <Text style={{ ...type.small, flexShrink: 1 }}>本机记住 HTTPS 连接，断开连接时清除令牌。</Text>
            </View>
          </View>
        </View>
      </Scroll>
    </Screen>
  );
}

const statuses = new Map<string, string>([
  ["awaiting_approval", "待审批"], ["awaiting_answer", "待回答"], ["running", "处理中"],
  ["connecting", "连接中"], ["queued", "排队中"], ["submitted", "已发送"], ["unread", "有新回复"],
  ["ready", "就绪"], ["offline", "未连接"], ["failed", "失败"], ["archived", "已归档"],
]);

const filters = ["全部", "进行中", "待处理", "未读"] as const;
type SessionFilter = typeof filters[number];

function statusGroup(status: string): SessionFilter | undefined {
  switch (status) {
    case "running": case "connecting": case "queued": case "submitted": return "进行中";
    case "awaiting_approval": case "awaiting_answer": case "failed": return "待处理";
    case "unread": return "未读";
  }
}

function statusColor(status: string) {
  if (status === "failed") return color.danger;
  if (status === "unread" || status === "ready") return color.success;
  const group = statusGroup(status);
  if (group === "待处理") return color.warning;
  return group ? color.accent : color.secondary;
}

export function Status(props: { value: string }) {
  return (
    <View style={{ ...layout.row, gap: 5, flexShrink: 0 }}>
      <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: statusColor(props.value) }} />
      <Text style={{ ...type.small, color: statusColor(props.value) }}>
        {statuses.get(props.value) ?? "状态未知"}
      </Text>
    </View>
  );
}

function agentName(agent: string) {
  return agent.toLowerCase() === "codex" ? "Codex" : agent.trim() || "助手";
}

function SearchField(props: { id: string; label: string; value: string; onChange: (value: string) => void }) {
  return (
    <View style={{ justifyContent: "center" }}>
      <Input testID={props.id} accessibilityLabel={props.label} placeholder={props.label}
        value={props.value} onChange={({ value }) => props.onChange(value)} returnKeyType="search" autoCorrect={false}
        style={{ ...field, minHeight: 44, paddingVertical: 10, paddingLeft: 40 }}
        focusStyle={{ ...layout.focus, backgroundColor: color.glass }} />
      <View style={{ position: "absolute", left: 12, pointerEvents: "none" }}>
        <Icon name="search" tint={color.secondary} />
      </View>
    </View>
  );
}

export function DirectoryScreen(props: {
  projects: Project[] | null;
  currentId: string | null;
  refreshing: boolean;
  error: string;
  onRefresh: () => void;
  onDisconnect: () => void;
  onOpen: (entry: WorkspaceEntry) => void;
}) {
  const query = signal("");
  const filtered = () => {
    const term = query().trim().toLowerCase();
    const projects = props.projects ?? [];
    if (!term) return projects;
    return projects.flatMap((project) => {
      if (project.name.toLowerCase().includes(term)) return [project];
      const workspaces = project.workspaces.filter((item) => item.name.toLowerCase().includes(term));
      return workspaces.length ? [{ ...project, workspaces }] : [];
    });
  };

  return (
    <Screen title="项目与工作区" avoidKeyboard>
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 60, paddingRight: 6 }}>
          <Tile icon="brand" size={29} iconSize={24} />
          <Text role="header" style={{ ...type.heading, flex: 1, marginLeft: 10 }}>项目与工作区</Text>
          <Action label={props.refreshing ? "正在刷新" : "刷新目录"} icon="refresh" iconOnly disabled={props.refreshing} onPress={props.onRefresh} />
          <Action label="断开连接" icon="leave" iconOnly onPress={props.onDisconnect} />
        </View>
        <View style={{ ...layout.column, gap: 8, paddingBottom: 12 }}>
          <SearchField id="workspace-search" label="搜索项目或工作区" value={query()} onChange={(value) => query.set(value)} />
          {props.error ? <Notice message={`加载失败 · ${props.error}`} /> : null}
        </View>
      </View>
      <List
        style={layout.flex}
        each={filtered()}
        keyExtractor={(project, index) => `${project.name}:${index}`}
        estimatedItemSize={140}
        contentStyle={{ paddingTop: 12, paddingBottom: 16 + safeArea().bottom }}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="on-drag"
        empty={() => (
          <View style={layout.column}>
            <EmptyState icon="folder" title={props.projects === null
              ? props.error ? "暂时无法加载项目与工作区" : "正在加载项目与工作区…"
              : query().trim() ? "没有匹配的项目或工作区" : "还没有项目"} />
          </View>
        )}
      >
        {(project) => (
          <View style={{ ...layout.column, paddingBottom: 12 }}>
            <View style={{ ...layout.row, gap: 9, minHeight: 40 }}>
              <Icon name="folder" size={22} tint={color.body} />
              <Text role="header" style={{ ...type.label, fontSize: 16, flex: 1 }}>{project().name}</Text>
            </View>
            <View style={{ marginLeft: 10, paddingLeft: 9, borderLeftWidth: 1, borderColor: color.line, gap: 2 }}>
              {project().workspaces.length === 0 ? (
                <Text style={{ ...type.muted, padding: 12 }}>暂无工作区</Text>
              ) : project().workspaces.map((entry) => (
                <Button
                  onPress={() => props.onOpen(entry)}
                  accessibilityLabel={`${entry.name}${props.currentId === entry.id ? "，当前工作区" : ""}`}
                  style={{ ...layout.row, gap: 9, minHeight: 48, padding: 9, borderRadius: 10, borderWidth: 1,
                    borderColor: props.currentId === entry.id ? color.accentEdge : "transparent",
                    backgroundColor: props.currentId === entry.id ? color.accentWash : undefined }}
                  activeStyle={{ backgroundColor: color.accentWash }} focusVisibleStyle={layout.focus}
                >
                  <Icon name="layers" size={18} tint={props.currentId === entry.id ? color.accent : color.secondary} />
                  <Text style={{ ...type.body, flex: 1, numberOfLines: 2, fontWeight: props.currentId === entry.id ? 600 : 400 }}>{entry.name}</Text>
                  {props.currentId === entry.id ? <Text style={{ ...type.small, color: color.accent }}>当前工作区</Text> : null}
                  <Icon name="next" size={16} tint={color.secondary} />
                </Button>
              ))}
            </View>
          </View>
        )}
      </List>
    </Screen>
  );
}

export function WorkspaceScreen(props: {
  name: string;
  workspace: Workspace | null;
  refreshing: boolean;
  error: string;
  onRefresh: () => void;
  onBack: () => void;
  onDisconnect: () => void;
  onOpen: (id: string) => void;
  onNew: () => void;
}) {
  const query = signal("");
  const filter = signal<SessionFilter>("全部");
  const hasSessions = () => !!props.workspace?.sessions.length;
  const emptyTitle = () => {
    if (!props.workspace) return props.error ? "暂时无法加载工作区" : "正在加载工作区…";
    return hasSessions() ? "没有匹配的会话" : "还没有会话";
  };
  const filtered = () => {
    const term = query().trim().toLowerCase();
    return (props.workspace?.sessions ?? []).filter((session) =>
      (filter() === "全部" || statusGroup(session.status) === filter()) &&
      (!term || session.name.toLowerCase().includes(term) || session.agent.toLowerCase().includes(term)));
  };
  return (
    <Screen title="工作区" avoidKeyboard>
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 64, paddingRight: 6, paddingVertical: 6 }}>
          <View style={{ flex: 1, minWidth: 0, gap: 2, marginRight: 8 }}>
            <Text role="header" style={{ ...type.heading, lineHeight: 23, numberOfLines: 2 }}>{props.workspace?.name ?? props.name}</Text>
            <View style={{ ...layout.row, gap: 4 }}>
              <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>{props.workspace?.project ?? "工作区"}</Text>
              {props.workspace && <Text style={type.small}>{`· ${props.workspace.sessions.length} 个会话`}</Text>}
            </View>
          </View>
          <Action label="切换工作区" onPress={props.onBack} style={{ paddingHorizontal: 8, backgroundColor: color.neutral }} />
          <Action label={props.refreshing ? "正在刷新" : "刷新工作区"} icon="refresh" iconOnly disabled={props.refreshing} onPress={props.onRefresh} />
          <Action label="断开连接" icon="leave" iconOnly onPress={props.onDisconnect} />
        </View>
        {hasSessions() || query() || filter() !== "全部" ? (
          <View style={{ ...layout.column, gap: 8, paddingBottom: 10 }}>
            <SearchField id="session-search" label="搜索会话或智能体" value={query()} onChange={(value) => query.set(value)} />
            <View style={{ ...layout.row, gap: 2, backgroundColor: color.neutral, borderRadius: 12, padding: 3 }}>
              {filters.map((label) => (
                <Button accessibilityLabel={label} selected={filter() === label} onPress={() => filter.set(label)}
                  style={{ ...layout.center, minHeight: 40, flex: 1, borderRadius: 9,
                    backgroundColor: filter() === label ? color.selected : undefined,
                    boxShadow: filter() === label ? `0 2px 5px ${color.shadow}` : undefined }}
                  activeStyle={{ backgroundColor: color.accentWash }}>
                  <Text style={{ ...type.label, fontSize: 14, fontWeight: filter() === label ? 600 : 400,
                    color: filter() === label ? color.ink : color.secondary }}>{label}</Text>
                </Button>
              ))}
            </View>
          </View>
        ) : null}
        {props.error ? <View style={{ ...layout.column, paddingBottom: 8 }}>
          <Notice message={`${props.workspace ? "刷新失败" : "加载失败"} · ${props.error}`} />
        </View> : null}
      </View>
      <List
        style={layout.flex}
        each={filtered()}
        keyExtractor={(session) => session.id}
        estimatedItemSize={67}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="on-drag"
        empty={() => (
          <View style={layout.column}>
            <EmptyState icon="chat" title={emptyTitle()} />
            {hasSessions() ? (
              <Action label="清除筛选" onPress={() => {
                query.set("");
                filter.set("全部");
              }} />
            ) : null}
          </View>
        )}
        contentStyle={{ paddingVertical: 4 }}
      >
        {(session) => (
          <View style={{ ...layout.column, paddingHorizontal: 8 }}>
            <Button
              onPress={() => props.onOpen(session().id)}
              accessibilityLabel={`${session().name || "未命名会话"}，${agentName(session().agent)}，${statuses.get(session().status) ?? "状态未知"}`}
              style={{ ...layout.row, gap: 11, minHeight: 66, paddingHorizontal: 10, borderRadius: 10 }}
              activeStyle={{ backgroundColor: color.accentWash }}
              focusVisibleStyle={{ backgroundColor: color.neutral }}
            >
              <View style={{ ...layout.center, backgroundColor: color.accentWash, width: 32, height: 32, borderRadius: 10 }}>
                <Icon name={session().agent.toLowerCase() === "codex" ? "terminal" : "chat"} size={18} tint={color.accent} />
              </View>
              <View style={{ ...layout.row, flex: 1, minWidth: 0, gap: 10, paddingVertical: 12, borderBottomWidth: 1, borderColor: color.line }}>
                <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                  <Text style={{ ...type.label, fontWeight: session().status === "unread" ? 650 : 500, numberOfLines: 2 }}>{session().name || "未命名会话"}</Text>
                  <View style={{ ...layout.row, gap: 8 }}>
                    <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>{agentName(session().agent)}</Text>
                    {session().queued ? <Text style={{ ...type.small, color: color.accent }}>{`待发 ${session().queued}`}</Text> : null}
                  </View>
                </View>
                <Status value={session().status} />
              </View>
            </Button>
          </View>
        )}
      </List>
      <View style={layout.dock}>
        <View style={{ ...layout.column, paddingTop: 10, paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
          <Action label="新建会话" icon="new" primary disabled={!props.workspace} onPress={props.onNew}
            style={{ alignSelf: "flex-end", paddingHorizontal: 18, borderRadius: 13, minHeight: 48 }} />
        </View>
      </View>
    </Screen>
  );
}

type ComposerProps = {
  draft: () => string;
  setDraft: (value: string) => void;
  sending: () => boolean;
  error: () => string;
  onSend: () => void;
};

function Composer(props: ComposerProps & { creating?: boolean; disabled?: boolean }) {
  const textHeight = signal(field.lineHeight);
  const singleHeight = 44;
  const padding = (singleHeight - field.lineHeight) / 2;
  const composing = signal(false);
  const canSend = () => !props.disabled && !props.sending() && !composing() && (props.creating || !!props.draft().trim());
  const send = () => { if (canSend()) props.onSend(); };
  const label = () => {
    if (!props.creating) return props.sending() ? "正在发送…" : "发送消息";
    if (props.sending()) return "正在创建…";
    return props.draft().trim() ? "创建并发送" : "创建会话";
  };

  return (
    <View style={layout.dock}>
      <View style={{ ...layout.column, gap: 8, paddingTop: 6, paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
        {props.error() ? <Notice message={`${props.creating ? "创建失败" : "发送失败"} · ${props.error()}`} /> : null}
        <View
          style={{
            ...layout.glass,
            ...layout.row,
            alignItems: "flex-end",
            gap: 8,
            borderCurve: "continuous",
            paddingLeft: 14,
            paddingRight: 6,
            paddingVertical: 6,
          }}
          focusWithinStyle={layout.focus}
        >
          <Input
            testID="message-input"
            accessibilityLabel={props.creating ? "第一条消息" : "消息"}
            value={props.draft()}
            onChange={({ value }) => props.setDraft(value)}
            onSubmit={send}
            onCompositionChange={({ composing: active }) => composing.set(active)}
            multiline
            submitBehavior={platform.desktop ? "submit" : "newline"}
            placeholder={props.creating ? "首条消息（选填）" : "输入消息"}
            onContentSizeChange={({ size }) => textHeight.set(Math.min(field.lineHeight * 5, Math.ceil(size.height)))}
            style={{
              ...field,
              flex: 1,
              minWidth: 0,
              minHeight: singleHeight,
              height: props.draft() ? textHeight() + padding * 2 : singleHeight,
              borderWidth: 0,
              borderRadius: 0,
              backgroundColor: "transparent",
              paddingHorizontal: 0,
              paddingVertical: padding,
            }}
          />
          <Action
            label={label()}
            icon={props.creating ? undefined : "enter"}
            iconOnly={!props.creating}
            style={{ width: props.creating ? 100 : 48, minHeight: singleHeight, paddingHorizontal: 8, borderRadius: 11 }}
            primary
            disabled={!canSend()}
            busy={props.sending()}
            onPress={send}
          />
        </View>
      </View>
    </View>
  );
}

function RoomHeader(props: {
  title: string; subtitle: string; status?: string; onBack: () => void; onRefresh?: () => void; busy?: boolean;
  onTasks?: () => void; queued?: number;
}) {
  return (
    <View style={layout.header}>
      <View style={{ ...layout.column, ...layout.row, minHeight: 58, gap: 6, paddingHorizontal: 8, paddingVertical: 6 }}>
        <Action label="返回会话列表" icon="back" iconOnly onPress={props.onBack} />
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text role="header" style={{ ...type.heading, fontSize: 16, lineHeight: 22, numberOfLines: 2 }}>{props.title}</Text>
          <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
            <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>{props.subtitle}</Text>
            {props.status ? <Status value={props.status} /> : null}
          </View>
        </View>
        {props.onTasks && (
          <Action
            label={props.queued ? `待发 ${props.queued}` : "任务"}
            onPress={props.onTasks}
            style={{
              paddingHorizontal: 11,
              borderRadius: 10,
              backgroundColor: props.queued ? color.accentWash : color.neutral,
              borderWidth: 1,
              borderColor: props.queued ? color.accentEdge : color.line,
            }}
          />
        )}
        {props.onRefresh && (
          <Action label={props.busy ? "正在刷新" : "刷新会话"} icon="refresh" iconOnly disabled={props.busy} onPress={props.onRefresh} />
        )}
      </View>
    </View>
  );
}

function SessionSelect(props: {
  label: string; items: Choice[]; value?: string; disabled: boolean; onChange: (value: string) => void;
}) {
  const value = () => props.value ?? "";
  const title = () => props.items.find((item) => item.value === value())?.title;
  return (
    <Select
      accessibilityLabel={props.label}
      items={props.items}
      value={value()}
      disabled={props.disabled}
      onChange={({ value }) => props.onChange(value ?? "")}
      searchable={props.items.length > 8}
      searchPlaceholder={`搜索${props.label}`}
      searchStyle={field}
      popupStyle={{ ...layout.card, backgroundColor: color.floating, padding: 8 }}
      backdropStyle={{ backgroundColor: "#0B0E1F66" }}
      itemStyle={{ ...type.body, minHeight: 46, paddingHorizontal: 12, paddingVertical: 11, borderRadius: 10 }}
      itemClass="focus:bg-violet-100 dark:focus:bg-violet-900 selected:font-semibold"
      trigger={
        <View style={{ ...layout.row, paddingHorizontal: 14, paddingVertical: 14, minHeight: 56, gap: 12 }}>
          <Text style={type.label}>{props.label}</Text>
          <Text style={{ ...type.body, flex: 1, textAlign: "right", color: props.value ? color.accent : color.secondary }}>{title()}</Text>
          <Icon name="down" size={17} tint={color.secondary} />
        </View>
      }
    />
  );
}

const parameters = [ ["model", "模型"], ["effort", "思考强度"], ["speed", "速度"] ] as const;

export function NewSessionScreen(props: Omit<ComposerProps, "onSend"> & {
  workspaceName: string; providers: Client["providers"]; initial?: SessionOptions;
  onChange: (options: SessionOptions) => void; onSend: (options: SessionOptions) => void; onBack: () => void;
}) {
  const providers = signal<Provider[]>([]);
  const loading = signal(false);
  const error = signal("");
  const options = signal<SessionOptions>(props.initial ?? { agent: "" });
  const selected = () => providers().find((item) => item.agent === options().agent);
  let disposed = false;
  cleanup(() => { disposed = true; });

  function update(next: SessionOptions) {
    options.set(next);
    props.onChange(next);
  }

  async function load() {
    if (loading()) return;
    loading.set(true);
    error.set("");
    try {
      const entries = await props.providers();
      if (disposed) return;
      providers.set(entries);
      if (!entries.length) throw new Error("请先在桌面工作台启用智能体。");
      const previous = options();
      const agent = selected() ?? entries.find((item) => item.agent === "codex") ?? entries[0];
      const next: SessionOptions = { agent: agent.agent, name: previous.name };
      for (const [key] of parameters) {
        if (agent.agent === previous.agent && agent[key].some((item) => item.value === previous[key])) next[key] = previous[key];
      }
      update(next);
    } catch (reason) {
      if (!disposed) error.set(reason instanceof Error ? reason.message : "无法加载智能体。");
    } finally {
      if (!disposed) loading.set(false);
    }
  }
  void load();

  return (
    <Screen title="新建会话" avoidKeyboard>
      <RoomHeader title="新建会话" subtitle={props.workspaceName} onBack={props.onBack} />
      <Scroll style={layout.flex} keyboardShouldPersistTaps="handled" keyboardDismissMode="on-drag">
        <View style={{ ...layout.column, gap: 8, paddingVertical: 16 }}>
          <Text style={type.label}>会话名称</Text>
          <Input testID="session-name" accessibilityLabel="会话名称" placeholder="新会话（选填）" style={field} focusStyle={layout.focus}
            value={options().name ?? ""} maxLength={80} disabled={props.sending()}
            onChange={({ value }) => update({ ...options(), name: value || undefined })} />
          <View style={{ ...layout.row, justifyContent: "space-between", marginTop: 4 }}>
            <Text style={type.label}>会话配置</Text>
            <Action label={loading() ? "加载中…" : "刷新选项"} icon="refresh" style={{ paddingHorizontal: 4, gap: 4 }} disabled={loading() || props.sending()} onPress={() => { void load(); }} />
          </View>
          {error() ? <Notice message={error()} /> : null}
          {selected() ? (
            <View style={layout.card}>
              <SessionSelect label="智能体" items={providers().map((item) => ({ value: item.agent, title: item.name }))}
                value={options().agent} disabled={loading() || props.sending()}
                onChange={(agent) => { if (agent && agent !== options().agent) update({ agent, name: options().name }); }} />
              {parameters.map(([key, label]) => selected()?.[key].length ? (
                <View style={{ borderTopWidth: 1, borderColor: color.line }}>
                  <SessionSelect label={label} value={options()[key]} disabled={loading() || props.sending()}
                    items={[{ value: "", title: "工作台默认" }, ...selected()![key]]}
                    onChange={(value) => update({ ...options(), [key]: value || undefined })} />
                </View>
              ) : null)}
            </View>
          ) : null}
          {selected() && !selected()!.model.length ? <Text style={type.muted}>工作台暂未提供模型列表，将使用默认模型。</Text> : null}
        </View>
      </Scroll>
      <Composer {...props} creating onSend={() => props.onSend(options())} disabled={!selected() || loading() || !!error()} />
    </Screen>
  );
}

type Message = Conversation["messages"][number];

function MessageRow(props: { message: Message }) {
  const user = () => props.message.role === "user";
  const feedback = signal("");
  const copyFailed = () => feedback() === "复制失败";
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  cleanup(() => {
    disposed = true;
    clearTimeout(timer);
  });

  async function copy(text: string, success: string) {
    let message = success;
    try {
      await Clipboard.writeText(text);
    } catch {
      message = "复制失败";
    }
    if (disposed) return;
    clearTimeout(timer);
    feedback.set(message);
    timer = setTimeout(() => feedback.set(""), 1800);
  }

  return (
    <View style={{ ...layout.column, paddingTop: user() ? 6 : 4, paddingBottom: user() ? 6 : 14 }}>
      <View style={{
        alignSelf: user() ? "flex-end" : "stretch",
        alignItems: user() ? "flex-end" : "stretch",
        maxWidth: user() ? "88%" : undefined,
        minWidth: 0,
        gap: 4,
      }}>
        {user() ? (
          <View style={{
            backgroundColor: color.bubble,
            borderWidth: 1,
            borderColor: color.accentEdge,
            borderTopLeftRadius: 18,
            borderTopRightRadius: 18,
            borderBottomLeftRadius: 18,
            borderBottomRightRadius: 5,
            borderCurve: "continuous",
            paddingHorizontal: 15,
            paddingVertical: 10,
            gap: 6,
          }}>
            <Text style={{ ...type.body, color: color.ink }}>{props.message.text}</Text>
            {props.message.truncated && <Text class="select-none" style={type.small}>内容已由工作台截断</Text>}
          </View>
        ) : (
          <View style={{ minWidth: 0, gap: 8 }}>
            <TextView
              markdown={props.message.text}
              selectable
              options={{ images: false, html: false, preserveLineBreaks: true }}
              codeBlockActions={[{ id: "copy", label: "复制代码" }]}
              onLinkPress={({ url }) => { void copy(url, "链接已复制"); }}
              styles={{
                root: { ...type.body, gap: 10, minWidth: 0, color: color.ink },
                heading: { color: color.ink, fontWeight: 650 },
                heading1: { fontSize: 20, lineHeight: 27 },
                heading2: { fontSize: 18, lineHeight: 25 },
                heading3: { fontSize: 16, lineHeight: 23 },
                code: { color: color.accent, backgroundColor: color.accentWash, borderRadius: 5, paddingHorizontal: 5, fontSize: "0.9em" },
                blockquote: {
                  borderLeftWidth: 3,
                  borderLeftColor: color.accent,
                  backgroundColor: color.accentWash,
                  borderTopRightRadius: 8,
                  borderBottomRightRadius: 8,
                  paddingVertical: 6,
                  paddingHorizontal: 12,
                },
                listMarker: { color: color.accent },
                codeBlock: { backgroundColor: color.inset, borderWidth: 1, borderColor: color.line, borderRadius: 12 },
                codeBlockScroll: { marginRight: 36 },
                codeBlockCode: { fontSize: 13, lineHeight: 20, color: color.ink },
                tableGrid: { borderColor: color.line },
                tableHead: { backgroundColor: color.accentWash },
                tableCell: { borderColor: color.line, color: color.ink },
                tableHeaderCell: { borderColor: color.line, color: color.ink, fontWeight: 650 },
                rule: { borderColor: color.line },
                link: { color: color.accent },
              }}
            />
            {props.message.truncated && <Text class="select-none" style={type.small}>内容已由工作台截断</Text>}
          </View>
        )}
        <View style={{ ...layout.row, alignSelf: user() ? "flex-end" : "flex-start", gap: 6 }}>
          <Button
            accessibilityLabel={user() ? "复制消息" : "复制回复"}
            hitSlop={8}
            onPress={() => { void copy(props.message.text, "已复制"); }}
            style={{
              ...layout.row,
              ...layout.center,
              gap: 5,
              minHeight: 28,
              minWidth: 28,
              paddingHorizontal: 6,
              marginLeft: user() ? 0 : -6,
              marginRight: user() ? -6 : 0,
              borderRadius: 8,
            }}
            activeStyle={{ backgroundColor: color.neutral }}
            focusVisibleStyle={{ borderWidth: 2, borderColor: color.accent }}
          >
            <Icon
              name={feedback() ? (copyFailed() ? "info" : "check") : "copy"}
              size={15}
              tint={feedback() ? (copyFailed() ? color.danger : color.success) : color.secondary}
            />
            {feedback() ? (
              <Text
                class="select-none"
                accessibilityLiveRegion="polite"
                style={{ ...type.small, color: copyFailed() ? color.danger : color.success }}
              >
                {feedback()}
              </Text>
            ) : null}
          </Button>
        </View>
      </View>
    </View>
  );
}

function sameMessage(first: Message, second: Message) {
  return first.role === second.role && first.text === second.text && first.truncated === second.truncated;
}

type MessageRowData = { key: string; message: Message };

// The gateway sends a bounded tail with no message IDs. Keep the keys of the overlapping rows.
function updateRows(previous: MessageRowData[], next: Message[], key: () => string): MessageRowData[] {
  for (let removed = 0; removed < previous.length; removed++) {
    const remaining = previous.length - removed;
    if (remaining > next.length) continue;
    if (previous.slice(removed).every((row, index) => sameMessage(row.message, next[index]))) {
      if (removed === 0 && remaining === next.length) return previous;
      return [...previous.slice(removed), ...next.slice(remaining).map((message) => ({ key: key(), message }))];
    }
  }
  let unchanged = 0;
  while (unchanged < previous.length && unchanged < next.length && sameMessage(previous[unchanged].message, next[unchanged])) {
    unchanged++;
  }
  return [...previous.slice(0, unchanged), ...next.slice(unchanged).map((message) => ({ key: key(), message }))];
}

export function SessionScreen(props: ComposerProps & {
  id: string;
  summary?: Session;
  receipt: () => { state: string } | null;
  active: () => boolean;
  read: () => Promise<Conversation>;
  onTasks: () => void;
  onRead: (conversation: Conversation) => void;
  onBack: () => void;
}) {
  const summary = signal<Session | null>(null);
  const rows = signal<MessageRowData[]>([]);
  const readError = signal("");
  const refreshing = signal(false);
  const following = signal(true);
  const confirmed = signal<ReturnType<typeof props.receipt>>(null);
  let list: ListRef | undefined;
  let rowKey = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let inFlight = false;
  let readAgain = false;
  let disposed = false;
  const current = () => !disposed && props.active();
  const latestSummary = () => summary() ?? props.summary;
  const status = () => props.receipt() !== confirmed() ? props.receipt()?.state : latestSummary()?.status;

  async function refresh(force = false) {
    if (!current()) return;
    clearTimeout(timer);
    if (force) refreshing.set(true);
    if (inFlight) {
      if (force) readAgain = true;
      return;
    }
    inFlight = true;
    const receipt = props.receipt();
    try {
      const conversation = await props.read();
      if (!current() || readAgain) return;
      if (conversation.id !== props.id) throw new Error("工作台返回了不同的会话。");
      const { messages, ...session } = conversation;
      summary.set(session);
      rows.update((previous) => updateRows(previous, messages, () => String(++rowKey)));
      confirmed.set(receipt);
      readError.set("");
      props.onRead(conversation);
    } catch (error) {
      if (current() && !readAgain) {
        readError.set(error instanceof Error && error.message.trim() ? error.message : "无法加载会话。");
      }
    } finally {
      inFlight = false;
      if (current()) {
        if (readAgain) {
          readAgain = false;
          void refresh();
        } else {
          refreshing.set(false);
          timer = setTimeout(refresh, readError() ? 5_000 : 2_500);
        }
      }
    }
  }

  effect(() => {
    const active = props.active();
    props.receipt();
    if (active) untracked(() => { void refresh(true); });
    else clearTimeout(timer);
  });
  cleanup(() => {
    disposed = true;
    clearTimeout(timer);
  });

  return (
    <Screen title="会话" avoidKeyboard>
      <RoomHeader
        title={latestSummary()?.name || "会话"}
        subtitle={agentName(latestSummary()?.agent ?? "")}
        status={status()}
        onTasks={props.onTasks}
        queued={latestSummary()?.queued}
        onBack={props.onBack}
        onRefresh={() => { void refresh(true); }}
        busy={refreshing()}
      />
      {readError() ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message={`加载失败 · ${readError()}`} />
        </View>
      ) : status() === "awaiting_approval" || status() === "awaiting_answer" ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message={status() === "awaiting_approval" ? "请在电脑端确认待审批操作。" : "请在电脑端回答智能体的提问。"} />
        </View>
      ) : null}
      <View style={layout.flex}>
        <View selectable style={layout.flex}>
          <List
            ref={(ref) => { list = ref; }}
            testID="message-list"
            each={rows()}
            keyExtractor={(row) => row.key}
            initialScrollAtEnd
            estimatedItemSize={120}
            maintainVisibleContentPosition={{ autoscrollToBottomThreshold: 56 }}
            style={layout.flex}
            contentStyle={{ paddingTop: 10, paddingBottom: 14 }}
            keyboardDismissMode="interactive"
            keyboardShouldPersistTaps="handled"
            scrollEventThrottle={100}
            onScroll={(event) => following.set(event.offset.y + event.size.height >= event.contentSize.height - 56)}
            empty={() => (
              <View style={layout.column}>
                <EmptyState
                  icon="chat"
                  title={summary() ? "还没有消息" : readError() ? "暂时无法加载消息" : "正在加载消息…"}
                  description={summary() ? "发送一条消息，继续这个会话。" : undefined}
                />
              </View>
            )}
          >
            {(row) => <MessageRow message={row().message} />}
          </List>
        </View>
        {rows().length > 0 && !following() && (
          <Action
            label="最新消息"
            icon="latest"
            onPress={() => list?.scrollToEnd({ animated: true })}
            style={{ position: "absolute", bottom: 8, alignSelf: "center", ...layout.glass }}
          />
        )}
      </View>
      <Composer {...props} />
    </Screen>
  );
}
