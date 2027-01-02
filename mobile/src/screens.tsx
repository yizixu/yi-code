import {
  Canvas, cleanup, Clipboard, colorScheme, effect, Keyboard, keyboardFrame, List, platform, safeArea, Scroll, signal, Text, untracked, View,
  type JSX, type ListRef, type ViewStyle,
} from "nsh";
import { Button, Input, NavPage, Select, TextView } from "nsh/base";
import type {
  BotSummary, Choice, Client, ConfigField, Conversation, CreateGroupMember, ExtensionsCatalog, ExtensionSelection,
  GroupSendMode, GroupSummary, PendingQuestion, Project, Provider, QuestionAnswerSubmission,
  Session, SessionConfig, SessionExtensionsState, SessionOptions, Workspace, WorkspaceEntry, WorkspaceStatus,
} from "./api";
import { ApiError } from "./api";
import { AgentBadge, agentName, BotPixelAvatar, GroupAvatarStack, SegmentedControl } from "./avatars";
import { ExtensionPickerCard, emptyExtensions } from "./extensions";
import { createQuestionState, QuestionCard } from "./questions";
import type { Workbench } from "./channel";
import { pageSync, type PageReader } from "./sync";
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
  alert: [[[12, 7.8], [12, 12.8]], [[12, 16], [12, 16.1]]],
  checkCircle: [[[8.4, 12.2], [10.9, 14.7], [15.8, 9.6]]],
  clock: [[[12, 7.5], [12, 12], [15.2, 13.8]]],
  loader: [] as number[][][],
  archive: [[[3, 4], [21, 4], [21, 8], [3, 8], [3, 4]], [[5, 8], [5, 20], [19, 20], [19, 8]], [[10, 12], [14, 12]]],
  restore: [[[4, 9], [8, 5]], [[4, 9], [8, 13]], [[4, 9], [15, 9], [18, 10.5], [19.5, 13.5], [18, 17], [15, 18.5], [8, 18.5]]],
  more: [
    [[5, 11.7], [5.3, 12], [5, 12.3], [4.7, 12], [5, 11.7]],
    [[12, 11.7], [12.3, 12], [12, 12.3], [11.7, 12], [12, 11.7]],
    [[19, 11.7], [19.3, 12], [19, 12.3], [18.7, 12], [19, 11.7]],
  ],
  close: [[[6, 6], [18, 18]], [[18, 6], [6, 18]]],
  sliders: [
    [[4, 8], [12, 8]], [[16, 8], [20, 8]],
    [[4, 16], [8, 16]], [[12, 16], [20, 16]],
  ],
  question: [[[9.3, 9.2], [9.8, 7.6], [12, 7.1], [14.1, 7.7], [14.5, 9.5], [13.5, 11.1], [12, 12], [12, 13.7]], [[12, 16.6], [12, 16.8]]],
  branch: [[[6, 3], [6, 15]], [[18, 9], [18, 12], [15, 15], [9, 15]]],
  flow: [[[4, 6], [10, 6], [10, 11], [4, 11], [4, 6]], [[14, 13], [20, 13], [20, 18], [14, 18], [14, 13]], [[10, 8.5], [17, 8.5], [17, 13]]],
  stop: [[[7, 7], [17, 7], [17, 17], [7, 17], [7, 7]]],
  sparkles: [[[12, 3], [14, 9], [20, 11], [14, 13], [12, 19], [10, 13], [4, 11], [10, 9], [12, 3]], [[19, 4], [19, 7]], [[17.5, 5.5], [20.5, 5.5]]],
  users: [[[4, 20], [4, 17], [6, 15], [12, 15], [14, 17], [14, 20]], [[16, 15], [19, 15], [20.5, 16.5], [20.5, 20]]],
};

type IconName = keyof typeof paths | "brand";

export function Icon(props: { name: IconName; size?: number; tint?: string; spin?: boolean }) {
  const spinning = () => props.name === "loader" || props.spin === true;
  return (
    <Canvas
      accessible={false}
      style={{
        width: props.size ?? 20,
        height: props.size ?? 20,
        flexShrink: 0,
        pointerEvents: "none",
        animationName: spinning() ? "spin" : "none",
        animationDuration: 900,
        animationTimingFunction: "linear",
        animationIterationCount: "infinite",
      }}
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
        } else if (props.name === "info" || props.name === "alert" || props.name === "checkCircle" || props.name === "clock" || props.name === "question") {
          ctx.moveTo(21.2, 12);
          ctx.arc(12, 12, 9.2, 0, Math.PI * 2);
        } else if (props.name === "branch") {
          ctx.moveTo(8.5, 18);
          ctx.arc(6, 18, 2.5, 0, Math.PI * 2);
          ctx.moveTo(20.5, 6.5);
          ctx.arc(18, 6.5, 2.5, 0, Math.PI * 2);
        } else if (props.name === "users") {
          ctx.moveTo(12, 8);
          ctx.arc(9, 8, 3, 0, Math.PI * 2);
          ctx.moveTo(19, 8.5);
          ctx.arc(16.7, 8.5, 2.3, 0, Math.PI * 2);
        } else if (props.name === "loader") {
          ctx.lineWidth = 2.2;
          ctx.arc(12, 12, 8.2, -Math.PI * 0.5, Math.PI, false);
        } else if (props.name === "sliders") {
          ctx.moveTo(16, 8);
          ctx.arc(14, 8, 2, 0, Math.PI * 2);
          ctx.moveTo(12, 16);
          ctx.arc(10, 16, 2, 0, Math.PI * 2);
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
      {props.icon && <Icon name={props.icon} tint={foreground()} spin={props.busy && props.icon === "refresh"} />}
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

const roleNames = { viewer: "只读", operator: "可操作" };

export function ConnectionScreen(props: {
  pending: boolean;
  error: string;
  canScan: boolean;
  devices: Workbench[];
  onSelect: (device: Workbench) => Promise<void>;
  onForget: (device: Workbench) => Promise<void>;
  onPastePair: (link?: string) => Promise<void>;
  onScan: () => Promise<void>;
}) {
  const link = signal("");
  const removing = signal("");
  const submit = () => {
    if (!link().trim() || props.pending) return;
    void props.onPastePair(link());
    link.set("");
  };
  return (
    <Screen title="连接工作台" avoidKeyboard>
      <Scroll style={layout.flex} contentStyle={{ flexGrow: 1, paddingTop: safeArea().top }}
        keyboardShouldPersistTaps="handled" keyboardDismissMode="on-drag">
        <View style={{ ...layout.formColumn, gap: 22, paddingTop: 36, paddingBottom: 24 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
          <View style={{ ...layout.row, gap: 11 }}>
            <Tile icon="brand" size={36} iconSize={30} />
            <Text style={type.wordmark}>yi-code</Text>
          </View>
          <Text role="header" style={type.hero}>连接工作台</Text>
          {props.devices.length ? <View style={{ gap: 10 }}>
            <Text style={type.label}>已配对的电脑</Text>
            {props.devices.map((item) => (
              <View style={{ ...layout.card, padding: 10, gap: 8 }}>
                <View style={{ ...layout.row, gap: 8 }}>
                  <Button accessibilityLabel={"连接 " + item.name} disabled={props.pending} onPress={() => { void props.onSelect(item); }}
                    style={{ ...layout.row, flex: 1, minHeight: 48, gap: 10, paddingHorizontal: 4 }} activeStyle={{ backgroundColor: color.accentWash }}>
                    <Tile icon="terminal" size={36} iconSize={20} />
                    <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                      <Text style={{ ...type.label, numberOfLines: 1 }}>{item.name}</Text>
                      <Text style={{ ...type.small, numberOfLines: 1 }}>{roleNames[item.role] + " · " + new URL(item.origin).host}</Text>
                    </View>
                  </Button>
                  <Action label={"移除 " + item.name} icon="close" iconOnly disabled={props.pending}
                    onPress={() => removing.set(removing() === item.host ? "" : item.host)} />
                </View>
                {removing() === item.host ? <View style={{ gap: 6 }}>
                  <Text style={type.muted}>移除会清除这台电脑的本机密钥和缓存，再次连接需要重新配对。</Text>
                  <View style={{ ...layout.row, justifyContent: "flex-end" }}>
                    <Action label="取消" onPress={() => removing.set("")} />
                    <Action label="确认移除" danger disabled={props.pending} onPress={() => { removing.set(""); void props.onForget(item); }} />
                  </View>
                </View> : null}
              </View>
            ))}
          </View> : null}
          <View style={{ gap: 12 }}>
            <Text style={type.muted}>在电脑端「设置 → 多机同步」生成配对二维码或链接。</Text>
            {props.canScan ? <Action label="扫描配对二维码" primary disabled={props.pending} onPress={() => { void props.onScan(); }} /> : null}
            <Action label="粘贴配对链接" primary={!props.canScan} disabled={props.pending} onPress={() => { void props.onPastePair(); }} />
            {!props.canScan && <Text style={type.small}>也可以用系统相机扫码，打开网页自动连接。</Text>}
            <Input accessibilityLabel="配对链接" testID="pair-link" value={link()} masked
              onChange={({ value }) => link.set(value)} onSubmit={submit} submitBehavior="submit"
              placeholder="输入配对链接" keyboardType="url" returnKeyType="go"
              autoCorrect={false} autoCapitalize="none" autoComplete="off" readonly={props.pending}
              focusStyle={layout.focus} style={field} />
            {props.pending || link().trim() ? <Action label={props.pending ? "正在连接…" : "连接工作台"}
              primary disabled={props.pending} busy={props.pending} onPress={submit} /> : null}
            {props.error ? <Notice message={props.error} /> : null}
            <View style={{ ...layout.row, gap: 6 }}>
              <Icon name="lock" size={16} tint={color.secondary} />
              <Text style={{ ...type.small, flexShrink: 1 }}>端到端加密。配对密钥与最近查看的页面保存在本机。</Text>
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
  ["ready", "就绪"], ["idle", "空闲"], ["offline", "未连接"], ["failed", "失败"], ["archived", "已归档"],
]);

const filters = ["全部", "进行中", "待处理", "未读"] as const;
export type SessionFilter = typeof filters[number];

function statusGroup(status: string): SessionFilter | undefined {
  switch (status) {
    case "running": case "connecting": case "queued": case "submitted": return "进行中";
    case "awaiting_approval": case "awaiting_answer": case "failed": return "待处理";
    case "unread": return "未读";
  }
}

function statusMeta(status: string): { fg: string; bg?: string; icon?: IconName; strong?: boolean } {
  switch (status) {
    case "failed":
      return { fg: color.danger, bg: color.dangerWash, icon: "alert", strong: true };
    case "awaiting_approval":
    case "awaiting_answer":
      return { fg: color.warning, bg: color.warningWash, icon: "alert", strong: true };
    case "running":
    case "connecting":
    case "submitted":
      return { fg: color.accent, bg: color.accentWash, icon: "loader", strong: true };
    case "queued":
      return { fg: color.accent, bg: color.accentWash, icon: "clock", strong: true };
    case "unread":
      return { fg: color.success, bg: color.successWash, icon: "checkCircle", strong: true };
    default:
      return { fg: color.secondary };
  }
}

export function Status(props: { value: string }) {
  const meta = () => statusMeta(props.value);
  const label = () => statuses.get(props.value) ?? "状态未知";
  return (
    <View style={{
      ...layout.row,
      gap: 4,
      flexShrink: 0,
      paddingHorizontal: meta().bg ? 7 : 0,
      paddingVertical: meta().bg ? 2 : 0,
      borderRadius: 8,
      backgroundColor: meta().bg,
    }}>
      {meta().icon ? (
        <Icon name={meta().icon!} size={13} tint={meta().fg} />
      ) : (
        <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: meta().fg }} />
      )}
      <Text style={{ ...type.small, color: meta().fg, fontWeight: meta().strong ? 600 : 400 }}>
        {label()}
      </Text>
    </View>
  );
}

type WorkspaceStatusItem = {
  key: keyof WorkspaceStatus;
  filter: Exclude<SessionFilter, "全部">;
  label: string;
  count: number;
  icon: IconName;
  fg: string;
  bg: string;
};

function workspaceStatusItems(status?: WorkspaceStatus): WorkspaceStatusItem[] {
  if (!status) return [];
  const items: WorkspaceStatusItem[] = [];
  if (status.pending) {
    items.push({ key: "pending", filter: "待处理", label: "待处理", count: status.pending, icon: "alert", fg: color.warning, bg: color.warningWash });
  }
  if (status.running) {
    items.push({ key: "running", filter: "进行中", label: "进行中", count: status.running, icon: "loader", fg: color.accent, bg: color.accentWash });
  }
  if (status.unread) {
    items.push({ key: "unread", filter: "未读", label: "未读", count: status.unread, icon: "checkCircle", fg: color.success, bg: color.successWash });
  }
  return items;
}

function sumWorkspaceStatus(workspaces: WorkspaceEntry[]): WorkspaceStatus | undefined {
  let pending = 0;
  let running = 0;
  let unread = 0;
  for (const entry of workspaces) {
    pending += entry.status?.pending ?? 0;
    running += entry.status?.running ?? 0;
    unread += entry.status?.unread ?? 0;
  }
  if (!pending && !running && !unread) return undefined;
  return {
    ...(pending ? { pending } : {}),
    ...(running ? { running } : {}),
    ...(unread ? { unread } : {}),
  };
}

function WorkspaceStatusPills(props: {
  status?: WorkspaceStatus;
  workspaceName?: string;
  compact?: boolean;
  onSelect?: (filter: Exclude<SessionFilter, "全部">) => void;
}) {
  const items = () => workspaceStatusItems(props.status);
  if (!items().length) return null;
  return (
    <View style={{ ...layout.row, gap: 4, flexShrink: 0 }}>
      {items().map((item) => props.onSelect ? (
        <Button
          accessibilityLabel={`${props.workspaceName ?? "工作区"} · ${item.label} ${item.count}`}
          onPress={() => props.onSelect!(item.filter)}
          style={{
            ...layout.row, ...layout.center, gap: 4,
            minHeight: 26, minWidth: 34, paddingHorizontal: 7, borderRadius: 8,
            backgroundColor: item.bg,
          }}
          activeStyle={{ backgroundColor: color.accentWash }}
          focusVisibleStyle={{ borderWidth: 2, borderColor: item.fg }}
        >
          <Icon name={item.icon} size={13} tint={item.fg} />
          <Text style={{ ...type.small, color: item.fg, fontWeight: 650, lineHeight: 16 }}>{String(item.count)}</Text>
        </Button>
      ) : (
        <View style={{
          ...layout.row, ...layout.center, gap: 3,
          minHeight: props.compact ? 22 : 26,
          paddingHorizontal: props.compact ? 6 : 7,
          borderRadius: 8,
          backgroundColor: item.bg,
        }}>
          <Icon name={item.icon} size={props.compact ? 12 : 13} tint={item.fg} />
          <Text style={{ ...type.small, fontSize: props.compact ? 11 : 12, color: item.fg, fontWeight: 650, lineHeight: 15 }}>
            {String(item.count)}
          </Text>
        </View>
      ))}
    </View>
  );
}

function shortActivityTime(timestamp: string) {
  const time = new Date(timestamp);
  if (!Number.isFinite(time.getTime())) return "";
  const two = (value: number) => String(value).padStart(2, "0");
  const clock = `${two(time.getHours())}:${two(time.getMinutes())}`;
  const today = new Date();
  if (time.toDateString() === today.toDateString()) return clock;
  const yesterday = new Date(today);
  yesterday.setDate(today.getDate() - 1);
  if (time.toDateString() === yesterday.toDateString()) return "昨天";
  const year = time.getFullYear() === today.getFullYear() ? "" : `${time.getFullYear()}/`;
  return `${year}${time.getMonth() + 1}/${time.getDate()}`;
}

function filterAccent(label: SessionFilter) {
  if (label === "待处理") return color.warning;
  if (label === "未读") return color.success;
  if (label === "进行中") return color.accent;
  return color.secondary;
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

type DirectoryProject = {
  key: string;
  project: Project;
  workspaces: WorkspaceEntry[];
  occurrence: number;
  total: number;
};

function projectHeaderLabel(name: string, expanded: boolean, occurrence: number, total: number) {
  const title = name.trim() || "未命名项目";
  const suffix = total > 1 ? `（第 ${occurrence + 1} 个）` : "";
  return `${expanded ? "折叠" : "展开"}项目 ${title}${suffix}`;
}

export function DirectoryScreen(props: {
  name: string; role: Workbench["role"]; online: boolean;
  writable: boolean;
  projects: Project[] | null;
  bots: BotSummary[];
  canSchedule: boolean;
  scheduleCount?: number;
  currentId: string | null;
  refreshing: boolean;
  error: string;
  onRefresh: () => void;
  onDisconnect: () => void;
  onOpenSchedules: () => void;
  onOpenBotSession: (workspaceId: string, workspaceName: string, sessionId: string) => void;
  onStartBot: (botId: string, workspaceId: string, workspaceName: string, text?: string) => Promise<void>;
  onOpen: (entry: WorkspaceEntry, initialFilter?: SessionFilter) => void;
}) {
  const query = signal("");
  const statusFilter = signal<SessionFilter>("全部");
  const collapsed = signal<Set<string>>(new Set());
  const botsCollapsed = signal(false);
  const selectedBot = signal<BotSummary | null>(null);
  const botTargetWs = signal("");
  const botPrompt = signal("");
  const startingBot = signal(false);
  const botError = signal("");
  const filtering = () => !!query().trim() || statusFilter() !== "全部";

  const allWorkspaceOptions = () => {
    const list: { id: string; label: string; name: string; scratch: boolean }[] = [];
    for (const project of props.projects ?? []) {
      for (const entry of project.workspaces) {
        const scratch = entry.scratch === true || project.name === "未关联项目";
        list.push({
          id: entry.id,
          name: entry.name,
          label: scratch ? `对话 · ${entry.name}` : `${project.name} / ${entry.name}`,
          scratch,
        });
      }
    }
    return list.sort((a, b) => Number(b.scratch) - Number(a.scratch));
  };

  function openBotSheet(bot: BotSummary) {
    selectedBot.set(bot);
    botError.set("");
    botPrompt.set("");
    const options = allWorkspaceOptions();
    const preferred = options.find((w) => w.scratch) ?? options[0];
    botTargetWs.set(preferred?.id ?? "");
  }

  async function launchBot() {
    const bot = selectedBot();
    const ws = allWorkspaceOptions().find((w) => w.id === botTargetWs());
    if (!bot || !ws || startingBot()) return;
    startingBot.set(true);
    botError.set("");
    try {
      await props.onStartBot(bot.id, ws.id, ws.name, botPrompt().trim() || undefined);
      selectedBot.set(null);
      botPrompt.set("");
    } catch (reason) {
      botError.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法启动 Bot 会话。");
    } finally {
      startingBot.set(false);
    }
  }

  function botDotColor(status?: string) {
    switch (status) {
      case "awaiting_approval":
      case "awaiting_answer": return color.warning;
      case "failed": return color.danger;
      case "running":
      case "connecting":
      case "queued":
      case "submitted": return color.accent;
      case "unread": return color.success;
      default: return undefined;
    }
  }

  function botSubtitle(bot: BotSummary) {
    if (bot.status && statuses.has(bot.status)) return statuses.get(bot.status)!;
    return agentName(bot.agent);
  }

  const matchedBots = () => {
    const term = query().trim().toLowerCase();
    return props.bots.filter((bot) => {
      if (statusFilter() !== "全部" && (!bot.status || statusGroup(bot.status) !== statusFilter())) return false;
      if (!term) return true;
      return bot.name.toLowerCase().includes(term) || agentName(bot.agent).toLowerCase().includes(term);
    });
  };

  function toggleProject(key: string) {
    if (filtering()) return;
    collapsed.update((previous) => {
      const next = new Set(previous);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  function workspaceMatchesFilter(entry: WorkspaceEntry, active: SessionFilter) {
    if (active === "全部") return true;
    if (active === "进行中") return (entry.status?.running ?? 0) > 0;
    if (active === "待处理") return (entry.status?.pending ?? 0) > 0;
    return (entry.status?.unread ?? 0) > 0;
  }

  const directoryTotals = () => {
    const allWorkspaces = (props.projects ?? []).flatMap((project) => project.workspaces);
    return sumWorkspaceStatus(allWorkspaces);
  };

  const showStatusFilters = () => !!directoryTotals() || statusFilter() !== "全部";

  const filterCount = (label: SessionFilter) => {
    const totals = directoryTotals();
    if (label === "进行中") return totals?.running ?? 0;
    if (label === "待处理") return totals?.pending ?? 0;
    if (label === "未读") return totals?.unread ?? 0;
    return 0;
  };

  const indexed = (): DirectoryProject[] => {
    const projects = (props.projects ?? []).filter((project) => project.name !== "未关联项目");
    const totals = new Map<string, number>();
    for (const project of projects) totals.set(project.name, (totals.get(project.name) ?? 0) + 1);
    const seen = new Map<string, number>();
    return projects.map((project) => {
      const occurrence = seen.get(project.name) ?? 0;
      seen.set(project.name, occurrence + 1);
      return {
        key: `${project.name}\0${occurrence}`,
        project,
        workspaces: project.workspaces,
        occurrence,
        total: totals.get(project.name) ?? 1,
      };
    });
  };

  const scratchEntries = () => {
    const term = query().trim().toLowerCase();
    const activeFilter = statusFilter();
    return (props.projects ?? [])
      .filter((project) => project.name === "未关联项目")
      .flatMap((project) => project.workspaces)
      .filter((entry) =>
        workspaceMatchesFilter(entry, activeFilter) &&
        (!term || "随手对话".includes(term) || entry.name.toLowerCase().includes(term)),
      );
  };

  const filtered = () => {
    const term = query().trim().toLowerCase();
    const activeFilter = statusFilter();
    const items = indexed();
    if (!term && activeFilter === "全部") return items;
    return items.flatMap((item) => {
      const projectMatches = !!term && item.project.name.toLowerCase().includes(term);
      const workspaces = item.workspaces.filter((workspace) =>
        workspaceMatchesFilter(workspace, activeFilter) &&
        (!term || projectMatches || workspace.name.toLowerCase().includes(term)),
      );
      if (workspaces.length) return [{ ...item, workspaces }];
      if (activeFilter === "全部" && projectMatches) return [item];
      return [];
    });
  };

  return (
    <Screen title="项目与工作区" avoidKeyboard>
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 60, paddingRight: 6 }}>
          <Tile icon="brand" size={29} iconSize={24} />
          <View style={{ flex: 1, marginLeft: 10, minWidth: 0 }}>
            <Text role="header" style={type.heading}>项目与工作区</Text>
            <View style={{ ...layout.row, gap: 4, minWidth: 0 }}>
              <Text style={{ ...type.small, flexShrink: 1, minWidth: 0, numberOfLines: 1 }}>{props.name}</Text>
              <Text style={{ ...type.small, flexShrink: 0 }}>{props.online ? "· " + roleNames[props.role] : "· 离线 · 只读缓存"}</Text>
            </View>
          </View>
          {props.canSchedule ? (
            <Action
              label={props.scheduleCount ? `定时任务（${props.scheduleCount}）` : "定时任务"}
              icon="clock"
              iconOnly
              onPress={props.onOpenSchedules}
            />
          ) : null}
          <Action label={props.refreshing ? "正在刷新" : "刷新目录"} icon="refresh" iconOnly disabled={props.refreshing} busy={props.refreshing} onPress={props.onRefresh} />
          <Action label="切换工作台" icon="leave" iconOnly onPress={props.onDisconnect} />
        </View>
        <View style={{ ...layout.column, gap: 8, paddingBottom: 12 }}>
          <SearchField id="workspace-search" label="搜索项目或工作区" value={query()} onChange={(value) => query.set(value)} />
          {showStatusFilters() ? (
            <View style={{ ...layout.row, gap: 2, backgroundColor: color.neutral, borderRadius: 12, padding: 3 }}>
              {filters.map((label) => {
                const count = filterCount(label);
                const selected = statusFilter() === label;
                return (
                  <Button
                    accessibilityLabel={label}
                    selected={selected}
                    onPress={() => statusFilter.set(label)}
                    style={{
                      ...layout.row, ...layout.center, gap: 4, minHeight: 38, flex: 1, borderRadius: 9,
                      backgroundColor: selected ? color.selected : undefined,
                      boxShadow: selected ? `0 2px 5px ${color.shadow}` : undefined,
                    }}
                    activeStyle={{ backgroundColor: color.accentWash }}
                  >
                    <Text style={{
                      ...type.label, fontSize: 13, fontWeight: selected ? 600 : 400,
                      color: selected ? color.ink : color.secondary,
                    }}>{label}</Text>
                    {count > 0 ? (
                      <Text style={{ ...type.small, fontSize: 12, fontWeight: 650, color: filterAccent(label) }}>
                        {String(count)}
                      </Text>
                    ) : null}
                  </Button>
                );
              })}
            </View>
          ) : null}
          {props.error ? <Notice message={`加载失败 · ${props.error}`} /> : null}
        </View>
      </View>
      <List
        style={layout.flex}
        each={filtered()}
        keyExtractor={(item) => item.key}
        estimatedItemSize={140}
        refreshing={props.refreshing}
        onRefresh={props.onRefresh}
        contentStyle={{ paddingTop: 12, paddingBottom: 16 + safeArea().bottom }}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="on-drag"
        header={() => (
          <View>
            {(matchedBots().length > 0 || scratchEntries().length > 0) ? (
              <View style={{ ...layout.column, gap: 12, paddingBottom: 12 }}>
            {matchedBots().length > 0 ? (
              <View style={{ gap: 6 }}>
                <Button
                  accessibilityLabel={`${botsCollapsed() && !filtering() ? "展开" : "折叠"} Bots`}
                  expanded={filtering() || !botsCollapsed()}
                  disabled={filtering()}
                  onPress={() => botsCollapsed.update((v) => !v)}
                  style={{ ...layout.row, gap: 6, minHeight: 32, paddingHorizontal: 4, borderRadius: 8 }}
                  activeStyle={{ backgroundColor: color.accentWash }}
                >
                  <Icon name={!filtering() && botsCollapsed() ? "next" : "down"} size={13} tint={color.secondary} />
                  <Text style={{ ...type.small, fontWeight: 700, color: color.secondary }}>Bots</Text>
                  <Text style={{ ...type.small, fontSize: 11 }}>{String(matchedBots().length)}</Text>
                </Button>
                {filtering() || !botsCollapsed() ? (
                  <View style={{ ...layout.row, flexWrap: "wrap", gap: 8 }}>
                    {matchedBots().map((bot) => (
                      <Button
                        accessibilityLabel={`Bot ${bot.name}`}
                        onPress={() => openBotSheet(bot)}
                        style={{
                          ...layout.row,
                          gap: 8,
                          width: "48%",
                          flexGrow: 1,
                          minWidth: 132,
                          minHeight: 52,
                          paddingHorizontal: 10,
                          paddingVertical: 8,
                          borderRadius: 12,
                          backgroundColor: color.panel,
                          borderWidth: 1,
                          borderColor: color.line,
                        }}
                        activeStyle={{ backgroundColor: color.accentWash }}
                        focusVisibleStyle={layout.focus}
                      >
                        <BotPixelAvatar
                          avatar={bot.avatar}
                          size={30}
                          radius={8}
                          dotColor={botDotColor(bot.status)}
                          ringColor={color.page}
                        />
                        <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                          <Text style={{ ...type.label, fontSize: 13.5, lineHeight: 18, numberOfLines: 1 }}>{bot.name}</Text>
                          <Text style={{
                            ...type.small, fontSize: 11, lineHeight: 15, numberOfLines: 1,
                            color: botDotColor(bot.status) ?? color.secondary,
                          }}>{botSubtitle(bot)}</Text>
                        </View>
                      </Button>
                    ))}
                  </View>
                ) : null}
              </View>
            ) : null}

            {scratchEntries().length > 0 ? (
              <View style={{ gap: 4 }}>
                <Text style={{ ...type.small, fontWeight: 700, paddingHorizontal: 4 }}>随手对话</Text>
                <View style={{ ...layout.card, paddingVertical: 4, paddingHorizontal: 6, gap: 2 }}>
                  {scratchEntries().map((entry) => {
                    const current = props.currentId === entry.id;
                    return (
                      <View style={{
                        ...layout.row,
                        gap: 6,
                        minHeight: 48,
                        paddingRight: 8,
                        borderRadius: 10,
                        backgroundColor: current ? color.accentWash : undefined,
                      }}>
                        <Button
                          onPress={() => props.onOpen(entry, statusFilter())}
                          accessibilityLabel={`${entry.name}${current ? "，当前工作区" : ""}`}
                          style={{ ...layout.row, flex: 1, minWidth: 0, gap: 9, minHeight: 48, paddingLeft: 8, paddingRight: 4, paddingVertical: 8, borderRadius: 10 }}
                          activeStyle={{ backgroundColor: color.accentWash }}
                        >
                          <Icon name="chat" size={18} tint={current ? color.accent : color.secondary} />
                          <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                            <Text style={{ ...type.body, color: color.ink, fontWeight: current ? 600 : 500, numberOfLines: 1 }}>{entry.name}</Text>
                            <View style={{ ...layout.row, gap: 6 }}>
                              {current ? <Text style={{ ...type.small, fontSize: 11, color: color.accent }}>当前工作区</Text> : null}
                              {(entry.groups ?? 0) > 0 ? <Text style={{ ...type.small, fontSize: 11, color: color.info }}>{`${entry.groups} 个群聊`}</Text> : null}
                            </View>
                          </View>
                        </Button>
                        <WorkspaceStatusPills
                          status={entry.status}
                          workspaceName={entry.name}
                          onSelect={(selected) => props.onOpen(entry, selected)}
                        />
                        <Icon name="next" size={16} tint={color.secondary} />
                      </View>
                    );
                  })}
                </View>
              </View>
            ) : null}
              </View>
            ) : null}
          </View>
        )}
        empty={() => (matchedBots().length > 0 || scratchEntries().length > 0) ? <View style={{ height: 0 }} /> : (
          <View style={layout.column}>
            <EmptyState icon="folder" title={props.projects === null
              ? props.error ? "暂时无法加载项目与工作区" : "正在加载项目与工作区…"
              : filtering() ? "没有匹配的项目或工作区" : "还没有项目"} />
            {props.projects && props.projects.length > 0 && filtering() ? (
              <Action label="清除筛选" onPress={() => {
                query.set("");
                statusFilter.set("全部");
              }} />
            ) : null}
          </View>
        )}
      >
        {(item) => {
          const expanded = () => filtering() || !collapsed().has(item().key);
          const hasCurrent = () => item().workspaces.some((entry) => entry.id === props.currentId);
          const projectStatus = () => sumWorkspaceStatus(item().workspaces);
          return (
            <View style={{ ...layout.column, paddingBottom: 10 }}>
              <Button
                onPress={() => toggleProject(item().key)}
                disabled={filtering()}
                expanded={expanded()}
                accessibilityLabel={filtering() ? item().project.name : projectHeaderLabel(item().project.name, expanded(), item().occurrence, item().total)}
                style={{ ...layout.row, gap: 8, minHeight: 44, paddingHorizontal: 6, borderRadius: 10 }}
                activeStyle={{ backgroundColor: color.accentWash }}
                focusVisibleStyle={layout.focus}
              >
                <Icon name={expanded() ? "down" : "next"} size={15} tint={color.secondary} />
                <Icon name="folder" size={20} tint={hasCurrent() && !expanded() ? color.accent : color.body} />
                <Text role="header" style={{ ...type.label, fontSize: 16, flex: 1, minWidth: 0, numberOfLines: 2 }}>
                  {item().project.name || "未命名项目"}
                </Text>
                {!expanded() ? (
                  <View style={{ ...layout.row, gap: 6, flexShrink: 0 }}>
                    <WorkspaceStatusPills status={projectStatus()} compact />
                    <Text style={{ ...type.small, flexShrink: 0, color: hasCurrent() ? color.accent : color.secondary }}>
                      {`${item().workspaces.length} 个工作区`}
                    </Text>
                  </View>
                ) : null}
              </Button>
              {expanded() ? (
                <View style={{ marginLeft: 16, paddingLeft: 10, borderLeftWidth: 1, borderColor: color.line, gap: 3 }}>
                  {item().workspaces.length === 0 ? (
                    <Text style={{ ...type.muted, padding: 12 }}>暂无工作区</Text>
                  ) : item().workspaces.map((entry) => {
                    const current = props.currentId === entry.id;
                    const activeFilter = statusFilter();
                    return (
                      <View style={{
                        ...layout.row,
                        gap: 6,
                        minHeight: 48,
                        paddingRight: 8,
                        borderRadius: 10,
                        borderWidth: 1,
                        borderColor: current ? color.accentEdge : "transparent",
                        backgroundColor: current ? color.accentWash : undefined,
                      }}>
                        <Button
                          onPress={() => props.onOpen(entry, activeFilter)}
                          accessibilityLabel={`${entry.name}${current ? "，当前工作区" : ""}`}
                          style={{ ...layout.row, flex: 1, minWidth: 0, gap: 9, minHeight: 48, paddingLeft: 9, paddingRight: 4, paddingVertical: 8, borderRadius: 10 }}
                          activeStyle={{ backgroundColor: color.accentWash }} focusVisibleStyle={layout.focus}
                        >
                          <Icon name={entry.worktree ? "branch" : "layers"} size={18} tint={current ? color.accent : entry.worktree ? color.info : color.secondary} />
                          <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
                            <Text style={{ ...type.body, numberOfLines: 2, fontWeight: current ? 600 : 400 }}>{entry.name}</Text>
                            {(current || entry.worktree || (entry.groups ?? 0) > 0) ? (
                              <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
                                {current ? <Text style={{ ...type.small, fontSize: 11, lineHeight: 15, color: color.accent }}>当前工作区</Text> : null}
                                {entry.worktree ? <Text style={{ ...type.small, fontSize: 11, lineHeight: 15, color: color.info }}>工作树</Text> : null}
                                {(entry.groups ?? 0) > 0 ? <Text style={{ ...type.small, fontSize: 11, lineHeight: 15, color: color.secondary }}>{`${entry.groups} 个群聊`}</Text> : null}
                              </View>
                            ) : null}
                          </View>
                        </Button>
                        <WorkspaceStatusPills
                          status={entry.status}
                          workspaceName={entry.name}
                          onSelect={(selected) => props.onOpen(entry, selected)}
                        />
                        <Icon name="next" size={16} tint={color.secondary} />
                      </View>
                    );
                  })}
                </View>
              ) : null}
            </View>
          );
        }}
      </List>
      {selectedBot() ? (
        <View style={{
          ...layout.dock,
          backgroundColor: color.floating,
          borderTopWidth: 1,
          borderColor: color.accentEdge,
          boxShadow: `0 -6px 20px ${color.shadow}`,
        }}>
          <View style={{
            ...layout.column,
            gap: 10,
            paddingTop: 12,
            paddingBottom: 12 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom),
          }}>
            <View style={{ ...layout.row, gap: 10 }}>
              <BotPixelAvatar avatar={selectedBot()!.avatar} size={40} radius={11} dotColor={botDotColor(selectedBot()!.status)} ringColor={color.floating} />
              <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                <Text style={{ ...type.heading, fontSize: 16, numberOfLines: 1 }}>{selectedBot()!.name}</Text>
                <Text style={type.small}>{agentName(selectedBot()!.agent)}</Text>
              </View>
              <Action label="关闭 Bot 面板" icon="close" iconOnly onPress={() => selectedBot.set(null)} />
            </View>
            {botError() ? <Notice message={botError()} /> : null}
            {selectedBot()!.latestSession ? (
              <Button
                accessibilityLabel={`打开最近话题 ${selectedBot()!.latestSession!.name}`}
                onPress={() => {
                  const latest = selectedBot()!.latestSession!;
                  selectedBot.set(null);
                  props.onOpenBotSession(latest.workspaceId, latest.workspaceName, latest.sessionId);
                }}
                style={{
                  ...layout.row, gap: 8, minHeight: 46, paddingHorizontal: 12, borderRadius: 11,
                  backgroundColor: color.accentWash, borderWidth: 1, borderColor: color.accentEdge,
                }}
                activeStyle={{ backgroundColor: color.selected }}
              >
                <Icon name="chat" size={16} tint={color.accent} />
                <View style={{ flex: 1, minWidth: 0 }}>
                  <Text style={{ ...type.label, fontSize: 13.5, numberOfLines: 1 }}>{`继续：${selectedBot()!.latestSession!.name}`}</Text>
                  <Text style={{ ...type.small, fontSize: 11 }}>{selectedBot()!.latestSession!.workspaceName}</Text>
                </View>
                <Status value={selectedBot()!.latestSession!.status} />
              </Button>
            ) : null}
            {props.writable && allWorkspaceOptions().length > 0 ? (
              <View style={{ gap: 8 }}>
                <Select
                  accessibilityLabel="目标工作区"
                  items={allWorkspaceOptions().map((w) => ({ value: w.id, title: w.label }))}
                  value={botTargetWs()}
                  onChange={({ value }) => { if (value) botTargetWs.set(value); }}
                  popupStyle={{ ...layout.card, backgroundColor: color.floating, padding: 8 }}
                  backdropStyle={{ backgroundColor: "#0B0E1F66" }}
                  itemStyle={{ ...type.body, minHeight: 44, paddingHorizontal: 12, borderRadius: 10 }}
                  trigger={
                    <View style={{
                      ...layout.row, justifyContent: "space-between", minHeight: 42,
                      paddingHorizontal: 12, borderRadius: 10, backgroundColor: color.inset,
                      borderWidth: 1, borderColor: color.line,
                    }}>
                      <Text style={{ ...type.small, flexShrink: 0 }}>目标工作区</Text>
                      <Text style={{ ...type.body, fontSize: 13.5, color: color.accent, numberOfLines: 1 }}>
                        {allWorkspaceOptions().find((w) => w.id === botTargetWs())?.label ?? "选择工作区"}
                      </Text>
                    </View>
                  }
                />
                <Input
                  accessibilityLabel="补充指令"
                  placeholder="补充指令（选填，留空直接按 Bot 提示启动）"
                  value={botPrompt()}
                  onChange={({ value }) => botPrompt.set(value)}
                  style={{ ...field, minHeight: 42, paddingVertical: 9, fontSize: 14 }}
                />
                <Action
                  label={startingBot() ? "正在启动…" : "发起新 Bot 对话"}
                  primary
                  disabled={startingBot() || !botTargetWs()}
                  busy={startingBot()}
                  onPress={() => { void launchBot(); }}
                />
              </View>
            ) : null}
          </View>
        </View>
      ) : null}
    </Screen>
  );
}

function CopySessionIdButton(props: { busy: boolean; feedback: string; onPress: () => void }) {
  const failed = () => props.feedback === "复制失败";
  return (
    <Button
      accessibilityLabel="复制会话 ID"
      disabled={props.busy}
      onPress={props.onPress}
      style={{ ...layout.row, gap: 10, minHeight: 44, paddingHorizontal: 12, borderRadius: 10, backgroundColor: color.neutral }}
      activeStyle={{ backgroundColor: color.accentWash }}
      disabledStyle={layout.disabled}
      focusVisibleStyle={{ borderWidth: 2, borderColor: color.accent }}
    >
      <Icon
        name={props.feedback ? (failed() ? "info" : "check") : "copy"}
        size={18}
        tint={props.feedback ? (failed() ? color.danger : color.success) : color.body}
      />
      <Text style={{ ...type.label, flex: 1, color: color.ink }}>复制会话 ID</Text>
      {props.feedback ? (
        <Text accessibilityLiveRegion="polite" style={{ ...type.small, color: failed() ? color.danger : color.success }}>
          {props.feedback}
        </Text>
      ) : null}
    </Button>
  );
}

function SessionActionPanel(props: {
  writable: boolean;
  session: Session | null;
  archived: boolean;
  hasDraft: boolean;
  confirming: boolean;
  busy: boolean;
  error: string;
  copyFeedback: string;
  onClose: () => void;
  onCopyId: () => void;
  onRequestArchive: () => void;
  onConfirmArchive: () => void;
  onRestore: () => void;
}) {
  const title = () => props.session?.name || "未命名会话";

  return (
    <View
      role="region"
      accessibilityLabel={props.archived ? "已归档会话操作" : props.confirming ? "确认归档会话" : "会话更多操作"}
      style={{
        ...layout.dock,
        backgroundColor: color.floating,
        borderTopWidth: 1,
        borderColor: color.accentEdge,
        boxShadow: `0 -6px 20px ${color.shadow}`,
      }}
    >
      <View style={{
        ...layout.column,
        gap: 10,
        paddingTop: 12,
        paddingBottom: 12 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom),
      }}>
        <View style={{ ...layout.row, gap: 8 }}>
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <Text style={{ ...type.label, numberOfLines: 1 }}>{title()}</Text>
            <Text style={{ ...type.small, numberOfLines: 1 }}>{agentName(props.session?.agent ?? "")}</Text>
          </View>
          <Action label="关闭会话操作" icon="close" iconOnly disabled={props.busy} onPress={props.onClose} />
        </View>
        {props.error ? <Notice message={props.error} /> : null}
        {!props.writable ? (
          <CopySessionIdButton busy={props.busy} feedback={props.copyFeedback} onPress={props.onCopyId} />
        ) : props.archived ? (
          <View style={{ gap: 8 }}>
            {props.session?.helper && <Text style={type.small}>此协助会话恢复后将变为普通会话。</Text>}
            <CopySessionIdButton busy={props.busy} feedback={props.copyFeedback} onPress={props.onCopyId} />
            <Action
              label={props.busy ? "正在恢复…" : "恢复会话"}
              icon="restore"
              primary
              disabled={props.busy}
              busy={props.busy}
              onPress={props.onRestore}
              style={{ width: "100%" }}
            />
          </View>
        ) : props.confirming ? (
          <View style={{ gap: 10 }}>
            <View style={{ gap: 4 }}>
              <Text style={{ ...type.label, numberOfLines: 2 }}>{`确认归档「${title()}」？`}</Text>
              <Text style={type.small}>归档后可在「已归档」中恢复。</Text>
              {props.hasDraft ? (
                <Text style={{ ...type.small, color: color.warning }}>有手机草稿或正在发送，暂不可归档。</Text>
              ) : null}
            </View>
            <View style={{ ...layout.row, justifyContent: "flex-end", gap: 8 }}>
              <Action label="取消" disabled={props.busy} onPress={props.onClose} style={{ backgroundColor: color.neutral }} />
              <Action
                label={props.busy ? "正在归档…" : "确认归档"}
                primary
                disabled={props.busy || props.hasDraft}
                busy={props.busy}
                onPress={props.onConfirmArchive}
              />
            </View>
          </View>
        ) : (
          <View style={{ gap: 8 }}>
            <CopySessionIdButton busy={props.busy} feedback={props.copyFeedback} onPress={props.onCopyId} />
            <Button
              accessibilityLabel="归档会话"
              disabled={props.busy || props.hasDraft}
              onPress={props.onRequestArchive}
              style={{ ...layout.row, gap: 10, minHeight: 44, paddingHorizontal: 12, borderRadius: 10, backgroundColor: color.neutral }}
              activeStyle={{ backgroundColor: color.accentWash }}
              disabledStyle={layout.disabled}
              focusVisibleStyle={{ borderWidth: 2, borderColor: color.accent }}
            >
              <Icon name="archive" size={18} tint={props.busy || props.hasDraft ? color.secondary : color.body} />
              <Text style={{ ...type.label, flex: 1, color: props.busy || props.hasDraft ? color.secondary : color.ink }}>归档会话</Text>
            </Button>
            {props.hasDraft ? (
              <Text style={{ ...type.small, color: color.warning }}>有手机草稿或正在发送，暂不可归档。</Text>
            ) : null}
          </View>
        )}
      </View>
    </View>
  );
}

export function WorkspaceScreen(props: {
  writable: boolean; online: boolean;
  name: string;
  workspace: Workspace | null;
  initialFilter?: SessionFilter;
  refreshing: boolean;
  error: string;
  archived: boolean;
  onArchivedChange: (value: boolean) => void;
  onArchive: (id: string, archived: boolean) => Promise<string | undefined>;
  hasDraft: (id: string) => boolean;
  onRefresh: () => void;
  onBack: () => void;
  onDisconnect: () => void;
  onOpen: (id: string) => void;
  onOpenGroup: (id: string) => void;
  onOpenFlowchart?: () => void;
  onNew: () => void;
}) {
  const query = signal("");
  const filter = signal<SessionFilter>(props.initialFilter ?? "全部");
  const menuSession = signal<Session | null>(null);
  const confirmingArchive = signal(false);
  const archiving = signal(false);
  const actionError = signal("");
  const restoreWarning = signal("");
  const copyFeedback = signal("");
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;

  cleanup(() => {
    disposed = true;
    clearTimeout(copyTimer);
  });

  function closePanel() {
    clearTimeout(copyTimer);
    menuSession.set(null);
    confirmingArchive.set(false);
    actionError.set("");
    copyFeedback.set("");
  }

  function openMenu(session: Session, toggle = false) {
    if (archiving()) return;
    if (toggle && menuSession()?.id === session.id && !actionError()) {
      closePanel();
      return;
    }
    Keyboard.dismiss();
    closePanel();
    menuSession.set(session);
  }

  effect(() => {
    props.archived;
    query();
    filter();
    untracked(closePanel);
  });

  async function copySessionId(id: string) {
    let message = "已复制";
    try {
      await Clipboard.writeText(id);
    } catch {
      message = "复制失败";
    }
    if (disposed || menuSession()?.id !== id) return;
    clearTimeout(copyTimer);
    copyFeedback.set(message);
    copyTimer = setTimeout(() => {
      if (!disposed) copyFeedback.set("");
    }, 1800);
  }

  async function runArchive(id: string, targetArchived: boolean) {
    if (archiving()) return;
    if (targetArchived && props.hasDraft(id)) return;
    archiving.set(true);
    actionError.set("");
    restoreWarning.set("");
    try {
      const warning = await props.onArchive(id, targetArchived);
      if (!disposed) {
        closePanel();
        restoreWarning.set(warning ?? "");
      }
    } catch (reason) {
      if (!disposed) {
        actionError.set(
          reason instanceof Error && reason.message.trim()
            ? reason.message
            : targetArchived ? "无法归档会话。" : "无法恢复会话。",
        );
      }
    } finally {
      if (!disposed) archiving.set(false);
    }
  }

  const groups = () => props.archived ? [] : (props.workspace?.groups ?? []);
  const hasGroups = () => groups().length > 0;
  const hasSessions = () => !!props.workspace?.sessions.length;
  const hasItems = () => hasSessions() || hasGroups();
  const showSearch = () => hasItems() || !!query() || (!props.archived && filter() !== "全部");
  const currentTarget = () => {
    const target = menuSession();
    if (!target) return null;
    return props.workspace?.sessions.find((item) => item.id === target.id) ?? (actionError() || archiving() ? target : null);
  };
  const targetHasDraft = () => {
    const target = currentTarget();
    return !!target && !props.archived && props.hasDraft(target.id);
  };
  const emptyTitle = () => {
    if (!props.workspace) {
      if (props.archived) return props.error ? "暂时无法加载已归档会话" : "正在加载已归档会话…";
      return props.error ? "暂时无法加载工作区" : "正在加载工作区…";
    }
    if (props.archived) return hasSessions() ? "没有匹配的已归档会话" : "暂无已归档会话";
    return hasItems() ? "没有匹配的会话" : "还没有会话";
  };
  const groupMatchesFilter = (group: GroupSummary, label: SessionFilter) => {
    if (label === "全部") return true;
    if (label === "未读") return group.unreadMention || statusGroup(group.status) === "未读";
    return statusGroup(group.status) === label;
  };
  const filterCount = (label: SessionFilter) => {
    if (label === "全部" || props.archived) return 0;
    const sessionCount = (props.workspace?.sessions ?? []).filter((session) => statusGroup(session.status) === label).length;
    const groupCount = groups().filter((group) => groupMatchesFilter(group, label)).length;
    return sessionCount + groupCount;
  };
  const filteredGroups = () => {
    if (props.archived) return [];
    const term = query().trim().toLowerCase();
    return groups().filter((group) =>
      groupMatchesFilter(group, filter()) &&
      (!term || group.name.toLowerCase().includes(term) || "群聊".includes(term) ||
        group.members.some((m) => m.name.toLowerCase().includes(term) || agentName(m.agent).toLowerCase().includes(term))));
  };
  const filtered = () => {
    const term = query().trim().toLowerCase();
    return (props.workspace?.sessions ?? []).filter((session) =>
      (props.archived || filter() === "全部" || statusGroup(session.status) === filter()) &&
      (!term || session.name.toLowerCase().includes(term) || session.agent.toLowerCase().includes(term) ||
        (session.botName?.toLowerCase().includes(term) ?? false)));
  };

  return (
    <Screen title="工作区" avoidKeyboard>
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 64, paddingRight: 6, paddingVertical: 6 }}>
          <View style={{ flex: 1, minWidth: 0, gap: 2, marginRight: 8 }}>
            <Text role="header" style={{ ...type.heading, lineHeight: 23, numberOfLines: 2 }}>{props.workspace?.name ?? props.name}</Text>
            <View style={{ ...layout.row, gap: 4 }}>
              <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>{props.online ? props.workspace?.project ?? "工作区" : "离线 · 只读缓存"}</Text>
              {props.workspace && (
                <Text style={type.small}>
                  {`· ${props.workspace.sessions.length} ${props.archived ? "个已归档" : "个会话"}${!props.archived && hasGroups() ? ` · ${groups().length} 个群聊` : ""}`}
                </Text>
              )}
            </View>
          </View>
          <Action label="切换工作区" onPress={props.onBack} style={{ paddingHorizontal: 8, backgroundColor: color.neutral }} />
          <Action label={props.refreshing ? "正在刷新" : "刷新工作区"} icon="refresh" iconOnly disabled={props.refreshing} busy={props.refreshing} onPress={props.onRefresh} />
          <Action label="切换工作台" icon="leave" iconOnly onPress={props.onDisconnect} />
        </View>
        <View style={{ ...layout.column, gap: 8, paddingBottom: 10 }}>
          <View style={{ ...layout.row, gap: 8 }}>
            <View style={{ ...layout.row, flex: 1, minWidth: 0, gap: 2, backgroundColor: color.neutral, borderRadius: 12, padding: 3 }}>
              {[false, true].map((archived) => {
                const selected = () => props.archived === archived;
                const label = archived ? "已归档" : "当前会话";
                return (
                  <Button
                    accessibilityLabel={label}
                    selected={selected()}
                    disabled={archiving()}
                    onPress={() => { if (!selected()) props.onArchivedChange(archived); }}
                    style={{
                      ...layout.row, ...layout.center, gap: 6, minHeight: 40, flex: 1, borderRadius: 9,
                      backgroundColor: selected() ? color.selected : undefined,
                      boxShadow: selected() ? `0 2px 5px ${color.shadow}` : undefined,
                    }}
                    activeStyle={{ backgroundColor: color.accentWash }}
                    focusVisibleStyle={layout.focus}
                  >
                    <Icon name={archived ? "archive" : "chat"} size={15} tint={selected() ? color.accent : color.secondary} />
                    <Text style={{
                      ...type.label, fontSize: 14, fontWeight: selected() ? 600 : 400,
                      color: selected() ? color.ink : color.secondary,
                    }}>{label}</Text>
                  </Button>
                );
              })}
            </View>
            {!props.archived && props.workspace && !props.workspace.scratch && props.onOpenFlowchart ? (
              <Action
                label="流程图"
                icon="flow"
                onPress={props.onOpenFlowchart}
                style={{
                  minHeight: 46,
                  paddingHorizontal: 11,
                  borderRadius: 12,
                  gap: 5,
                  backgroundColor: color.accentWash,
                  borderWidth: 1,
                  borderColor: color.accentEdge,
                }}
              />
            ) : null}
          </View>
          {showSearch() ? (
            <SearchField
              id="session-search"
              label={props.archived ? "搜索已归档会话" : "搜索会话或智能体"}
              value={query()}
              onChange={(value) => query.set(value)}
            />
          ) : null}
          {!props.archived && showSearch() ? (
            <View style={{ ...layout.row, gap: 2, backgroundColor: color.neutral, borderRadius: 12, padding: 3 }}>
              {filters.map((label) => {
                const count = filterCount(label);
                const selected = filter() === label;
                return (
                  <Button accessibilityLabel={label} selected={selected} onPress={() => filter.set(label)}
                    style={{ ...layout.row, ...layout.center, gap: 4, minHeight: 40, flex: 1, borderRadius: 9,
                      backgroundColor: selected ? color.selected : undefined,
                      boxShadow: selected ? `0 2px 5px ${color.shadow}` : undefined }}
                    activeStyle={{ backgroundColor: color.accentWash }}>
                    <Text style={{ ...type.label, fontSize: 13, fontWeight: selected ? 600 : 400,
                      color: selected ? color.ink : color.secondary }}>{label}</Text>
                    {count > 0 ? (
                      <Text style={{ ...type.small, fontSize: 12, fontWeight: 650, color: filterAccent(label) }}>
                        {String(count)}
                      </Text>
                    ) : null}
                  </Button>
                );
              })}
            </View>
          ) : null}
        </View>
        {restoreWarning() ? <View style={{ ...layout.column, paddingBottom: 8 }}>
          <Notice message={restoreWarning()} />
        </View> : null}
        {props.error ? <View style={{ ...layout.column, paddingBottom: 8 }}>
          <Notice message={`${props.workspace ? "刷新失败" : "加载失败"} · ${props.error}`} />
        </View> : null}
      </View>
      <List
        style={layout.flex}
        each={filtered()}
        keyExtractor={(session) => session.id}
        estimatedItemSize={72}
        refreshing={props.refreshing}
        onRefresh={props.onRefresh}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="on-drag"
        header={() => (
          <View>
            {filteredGroups().length > 0 ? (
              <View style={{ ...layout.column, gap: 6, paddingTop: 6, paddingBottom: 8 }}>
            <Text style={{ ...type.small, fontWeight: 700, paddingHorizontal: 4 }}>协作群聊</Text>
            {filteredGroups().map((group) => {
              const meta = () => statusMeta(group.status);
              return (
                <Button
                  accessibilityLabel={`群聊 ${group.name}，${group.memberCount} 人${group.unreadMention ? "，有未读 @我" : ""}`}
                  onPress={() => {
                    closePanel();
                    props.onOpenGroup(group.id);
                  }}
                  style={{
                    ...layout.row,
                    gap: 10,
                    minHeight: 62,
                    paddingHorizontal: 12,
                    paddingVertical: 10,
                    borderRadius: 12,
                    backgroundColor: group.unreadMention ? color.infoWash : color.panel,
                    borderWidth: 1,
                    borderColor: group.unreadMention ? color.infoEdge : color.line,
                  }}
                  activeStyle={{ backgroundColor: color.accentWash }}
                  focusVisibleStyle={layout.focus}
                >
                  <GroupAvatarStack members={group.members} size={34} />
                  <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                    <View style={{ ...layout.row, gap: 6 }}>
                      <Text style={{ ...type.label, flexShrink: 1, numberOfLines: 1, fontWeight: group.unreadMention ? 700 : 600 }}>
                        {group.name}
                      </Text>
                      {group.unreadMention ? (
                        <View style={{
                          paddingHorizontal: 6, paddingVertical: 1, borderRadius: 6,
                          backgroundColor: color.info,
                        }}>
                          <Text style={{ ...type.small, fontSize: 11, lineHeight: 14, color: color.white, fontWeight: 700 }}>@我</Text>
                        </View>
                      ) : null}
                    </View>
                    <Text style={{ ...type.small, numberOfLines: 1 }}>
                      {`群聊 · ${group.memberCount} 人${group.hostName ? ` · 主持：${group.hostName}` : ""}`}
                    </Text>
                  </View>
                  {group.status && group.status !== "idle" && group.status !== "ready" ? (
                    <Status value={group.status} />
                  ) : (
                    <View style={{ ...layout.row, gap: 4, flexShrink: 0 }}>
                      <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: meta().fg }} />
                      <Text style={{ ...type.small, color: meta().fg }}>空闲</Text>
                    </View>
                  )}
                  <Icon name="next" size={16} tint={color.secondary} />
                </Button>
              );
            })}
              </View>
            ) : null}
          </View>
        )}
        empty={() => filteredGroups().length > 0 ? <View style={{ height: 0 }} /> : (
          <View style={layout.column}>
            <EmptyState icon={props.archived ? "archive" : "chat"} title={emptyTitle()} />
            {hasItems() || (!props.archived && filter() !== "全部") ? (
              <Action label={props.archived ? "清除搜索" : "清除筛选"} onPress={() => {
                query.set("");
                if (!props.archived) filter.set("全部");
              }} />
            ) : null}
          </View>
        )}
        contentStyle={{ paddingTop: 4, paddingBottom: 4 + (props.archived && !currentTarget() ? safeArea().bottom : 0) }}
      >
        {(session) => {
          const title = () => session().name || "未命名会话";
          const draft = () => !props.archived && props.hasDraft(session().id);
          const selected = () => currentTarget()?.id === session().id;
          const statusValue = () => props.archived ? "archived" : session().status;
          const meta = () => statusMeta(statusValue());
          const statusText = () => props.archived ? "已归档" : statuses.get(session().status) ?? "状态未知";
          const rowLabel = () => `${title()}，${agentName(session().agent)}，${statusText()}${draft() ? "，有手机草稿" : ""}`;
          const updatedLabel = () => session().updatedAt ? shortActivityTime(session().updatedAt!) : "";
          const tileBg = () => props.archived ? color.neutral : meta().bg ?? color.accentWash;
          const tileTint = () => props.archived ? color.secondary : meta().bg ? meta().fg : color.accent;
          return (
            <View style={{ ...layout.column, paddingHorizontal: 8 }}>
              <View style={{
                ...layout.row,
                alignItems: "stretch",
                borderRadius: 10,
                backgroundColor: selected() ? color.accentWash : undefined,
                borderBottomWidth: 1,
                borderColor: color.line,
              }}>
                <Button
                  disabled={archiving()}
                  onPress={() => {
                    if (props.archived) {
                      openMenu(session());
                    } else {
                      closePanel();
                      props.onOpen(session().id);
                    }
                  }}
                  accessibilityLabel={rowLabel()}
                  style={{ ...layout.row, flex: 1, minWidth: 0, gap: 10, minHeight: 66, paddingLeft: 10, paddingRight: 4, paddingVertical: 10, borderRadius: 10 }}
                  activeStyle={{ backgroundColor: color.accentWash }}
                  focusVisibleStyle={{ backgroundColor: color.neutral }}
                >
                  {props.archived ? (
                    <View style={{
                      ...layout.center,
                      backgroundColor: tileBg(),
                      width: 34, height: 34, borderRadius: 10, flexShrink: 0,
                    }}>
                      <Icon name="archive" size={18} tint={tileTint()} />
                    </View>
                  ) : (
                    <AgentBadge
                      agent={session().agent}
                      botAvatar={session().botAvatar}
                      size={34}
                      background={tileBg()}
                      tint={tileTint()}
                      dotColor={session().botAvatar && statusValue() !== "ready" && statusValue() !== "offline" ? meta().fg : undefined}
                    />
                  )}
                  <View style={{ ...layout.row, flex: 1, minWidth: 0, gap: 8 }}>
                    <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
                      <Text style={{
                        ...type.label,
                        color: props.archived ? color.body : color.ink,
                        fontWeight: !props.archived && session().status === "unread" ? 650 : 500,
                        numberOfLines: 2,
                      }}>{title()}</Text>
                      <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
                        <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>
                          {session().botName && session().botName !== agentName(session().agent)
                            ? `${session().botName} · ${agentName(session().agent)}`
                            : agentName(session().agent)}
                        </Text>
                        {updatedLabel() ? <Text style={type.small}>{updatedLabel()}</Text> : null}
                        {!props.archived && session().queued ? (
                          <Text style={{ ...type.small, color: color.accent }}>{`待发 ${session().queued}`}</Text>
                        ) : null}
                        {draft() ? (
                          <View style={{
                            backgroundColor: color.accentWash,
                            borderWidth: 1,
                            borderColor: color.accentEdge,
                            borderRadius: 6,
                            paddingHorizontal: 5,
                            paddingVertical: 1,
                          }}>
                            <Text style={{ ...type.small, fontSize: 11, lineHeight: 15, fontWeight: 600, color: color.accent }}>手机草稿</Text>
                          </View>
                        ) : null}
                      </View>
                      {!props.archived && session().status === "failed" && session().error ? (
                        <Text style={{ ...type.small, color: color.danger, numberOfLines: 1 }}>{session().error}</Text>
                      ) : null}
                    </View>
                    <Status value={statusValue()} />
                  </View>
                </Button>
                <Button
                  accessibilityLabel={`更多操作 · ${title()}`}
                  hasPopup
                  expanded={selected()}
                  disabled={archiving()}
                  onPress={() => openMenu(session(), true)}
                  style={{ ...layout.center, minWidth: 44, minHeight: 44, alignSelf: "center", borderRadius: 10, flexShrink: 0 }}
                  activeStyle={{ backgroundColor: color.accentWash }}
                  focusVisibleStyle={{ borderWidth: 2, borderColor: color.accent }}
                >
                  <Icon name="more" size={18} tint={selected() ? color.accent : color.secondary} />
                </Button>
              </View>
            </View>
          );
        }}
      </List>
      {currentTarget() ? (
        <SessionActionPanel
          writable={props.writable}
          session={currentTarget()}
          archived={props.archived}
          hasDraft={targetHasDraft()}
          confirming={confirmingArchive()}
          busy={archiving()}
          error={actionError()}
          copyFeedback={copyFeedback()}
          onClose={closePanel}
          onCopyId={() => {
            const target = currentTarget();
            if (target) void copySessionId(target.id);
          }}
          onRequestArchive={() => {
            actionError.set("");
            confirmingArchive.set(true);
          }}
          onConfirmArchive={() => {
            const target = currentTarget();
            if (target) void runArchive(target.id, true);
          }}
          onRestore={() => {
            const target = currentTarget();
            if (target) void runArchive(target.id, false);
          }}
        />
      ) : props.writable && !props.archived ? (
        <View style={layout.dock}>
          <View style={{ ...layout.column, paddingTop: 10, paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
            <Action label="新建会话" icon="new" primary disabled={!props.workspace} onPress={props.onNew}
              style={{ alignSelf: "flex-end", paddingHorizontal: 18, borderRadius: 13, minHeight: 48 }} />
          </View>
        </View>
      ) : null}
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
  title: string; subtitle: string; status?: string;
  agent?: string; botAvatar?: Session["botAvatar"];
  onBack: () => void; onRefresh?: () => void; busy?: boolean;
  onConfig?: () => void; onTasks?: () => void; queued?: number;
}) {
  return (
    <View style={layout.header}>
      <View style={{ ...layout.column, ...layout.row, minHeight: 58, gap: 6, paddingHorizontal: 8, paddingVertical: 6 }}>
        <Action label="返回会话列表" icon="back" iconOnly onPress={props.onBack} />
        {(props.agent || props.botAvatar) ? (
          <AgentBadge agent={props.agent ?? ""} botAvatar={props.botAvatar} size={32} />
        ) : null}
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <Text role="header" style={{ ...type.heading, fontSize: 16, lineHeight: 22, numberOfLines: 2 }}>{props.title}</Text>
          <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
            <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>{props.subtitle}</Text>
            {props.status ? <Status value={props.status} /> : null}
          </View>
        </View>
        {props.onRefresh && (
          <Action label={props.busy ? "正在刷新" : "刷新会话"} icon="refresh" iconOnly disabled={props.busy} onPress={props.onRefresh} />
        )}
      </View>
      {(props.onConfig || props.onTasks) ? (
        <View style={{ ...layout.column, ...layout.row, gap: 8, paddingHorizontal: 12, paddingBottom: 8 }}>
          {props.onConfig && (
            <Action
              label="会话配置"
              icon="sliders"
              onPress={props.onConfig}
              style={{
                flex: 1,
                minWidth: 0,
                minHeight: 40,
                paddingHorizontal: 10,
                borderRadius: 10,
                backgroundColor: color.accentWash,
                borderWidth: 1,
                borderColor: color.accentEdge,
              }}
            />
          )}
          {props.onTasks && (
            <Action
              label={props.queued ? `待发 ${props.queued}` : "任务"}
              icon={props.status === "awaiting_approval" || props.status === "awaiting_answer" ? "alert" : undefined}
              onPress={props.onTasks}
              style={{
                flex: 1,
                minWidth: 0,
                minHeight: 40,
                paddingHorizontal: 10,
                borderRadius: 10,
                backgroundColor: props.status === "awaiting_approval" || props.status === "awaiting_answer"
                  ? color.warningWash
                  : props.queued ? color.accentWash : color.neutral,
                borderWidth: 1,
                borderColor: props.status === "awaiting_approval" || props.status === "awaiting_answer"
                  ? color.warningEdge
                  : props.queued ? color.accentEdge : color.line,
              }}
            />
          )}
        </View>
      ) : null}
    </View>
  );
}

function SessionSelect(props: {
  label: string; items: Choice[]; value?: string; emptyText?: string; disabled: boolean; onChange: (value: string) => void;
}) {
  const value = () => props.value ?? "";
  const title = () => props.items.find((item) => item.value === value())?.title ?? (value() || props.emptyText || "");
  return (
    <Select
      accessibilityLabel={props.label}
      items={props.items}
      value={value()}
      disabled={props.disabled}
      onChange={({ value }) => props.onChange(value ?? "")}
      searchable={props.items.length > 8}
      searchPlaceholder={`搜索${props.label}`}
      searchAccessibilityLabel={`搜索${props.label}`}
      searchStyle={field}
      popupStyle={{ ...layout.card, backgroundColor: color.floating, padding: 8 }}
      backdropStyle={{ backgroundColor: "#0B0E1F66" }}
      itemStyle={{ ...type.body, minHeight: 46, paddingHorizontal: 12, paddingVertical: 11, borderRadius: 10 }}
      itemClass="focus:bg-violet-100 dark:focus:bg-violet-900 selected:font-semibold"
      trigger={
        <View style={{ ...layout.row, paddingHorizontal: 14, paddingVertical: 14, minHeight: 56, gap: 12 }}>
          <Text style={{ ...type.label, flexShrink: 0 }}>{props.label}</Text>
          <Text style={{
            ...type.body,
            flex: 1,
            minWidth: 0,
            textAlign: "right",
            numberOfLines: 2,
            color: props.value ? (props.disabled ? color.body : color.accent) : color.secondary,
          }}>{title()}</Text>
          <Icon name="down" size={17} tint={props.disabled ? color.line : color.secondary} />
        </View>
      }
    />
  );
}

const parameters = [ ["model", "模型"], ["effort", "思考强度"], ["speed", "速度"] ] as const;

export function NewSessionScreen(props: Omit<ComposerProps, "onSend"> & {
  writable: boolean;
  workspaceName: string;
  providers: Client["providers"];
  bots: BotSummary[];
  extensionsCatalog: Client["extensionsCatalog"];
  initial?: SessionOptions;
  onChange: (options: SessionOptions) => void;
  onSend: (options: SessionOptions) => void;
  onRunBot: (botId: string, text?: string) => Promise<void>;
  onCreateGroup: (payload: { name: string; members: CreateGroupMember[]; text?: string; mode?: GroupSendMode }) => Promise<void>;
  onBack: () => void;
}) {
  const providers = signal<Provider[]>([]);
  const loading = signal(false);
  const error = signal("");
  const options = signal<SessionOptions>(props.initial ?? { agent: "" });
  const createKind = signal<"session" | "group">("session");
  const sessionMode = signal<"agent" | "bot">("agent");
  const extDraft = signal<ExtensionSelection>(untracked(() => ({
    skills: [...(props.initial?.extensions?.skills ?? [])],
    mcpServers: [...(props.initial?.extensions?.mcpServers ?? [])],
    tools: [...(props.initial?.extensions?.tools ?? [])],
  })));
  const selectedBotId = signal(untracked(() => props.bots[0]?.id ?? ""));
  const activeBotId = () => props.bots.some((b) => b.id === selectedBotId()) ? selectedBotId() : (props.bots[0]?.id ?? "");
  const botPrompt = signal("");
  const botSubmitting = signal(false);
  const botError = signal("");
  const groupName = signal("");
  const groupMembers = signal<CreateGroupMember[]>([]);
  const groupMode = signal<GroupSendMode>("auto");
  const groupText = signal("");
  const groupSubmitting = signal(false);
  const groupError = signal("");
  const selected = () => providers().find((item) => item.agent === options().agent);
  let disposed = false;
  cleanup(() => { disposed = true; });

  function update(next: SessionOptions) {
    options.set(next);
    props.onChange(next);
  }

  function hasExtensions(sel: ExtensionSelection) {
    return sel.skills.length > 0 || sel.mcpServers.length > 0 || sel.tools.length > 0;
  }

  function buildSubmitOptions(): SessionOptions {
    const ext = extDraft();
    return hasExtensions(ext) ? { ...options(), extensions: ext } : { ...options(), extensions: undefined };
  }

  function toggleGroupMember(member: CreateGroupMember) {
    groupError.set("");
    const list = groupMembers();
    const matchIndex = list.findIndex((item) =>
      member.botId ? item.botId === member.botId : (!item.botId && item.agent === member.agent));
    if (matchIndex >= 0) {
      groupMembers.set(list.filter((_, idx) => idx !== matchIndex));
      return;
    }
    if (list.length >= 8) {
      groupError.set("单个群聊最多支持 8 位成员。");
      return;
    }
    groupMembers.set([...list, member]);
  }

  function toggleGroupHost(index: number) {
    groupMembers.update((list) => list.map((item, idx) => ({
      ...item,
      host: idx === index ? !item.host : false,
    })));
  }

  async function submitBot() {
    const botId = activeBotId();
    if (!props.writable || !botId || botSubmitting()) return;
    botSubmitting.set(true);
    botError.set("");
    try {
      await props.onRunBot(botId, botPrompt().trim() || undefined);
    } catch (reason) {
      if (!disposed) botError.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法发起 Bot 对话。");
    } finally {
      if (!disposed) botSubmitting.set(false);
    }
  }

  async function submitGroup() {
    if (!props.writable || groupSubmitting()) return;
    const members = groupMembers();
    if (!members.length) {
      groupError.set("请至少选择 1 位群成员。");
      return;
    }
    groupSubmitting.set(true);
    groupError.set("");
    try {
      const text = groupText().trim() || undefined;
      await props.onCreateGroup({
        name: groupName().trim(),
        members,
        text,
        mode: text ? groupMode() : undefined,
      });
    } catch (reason) {
      if (!disposed) groupError.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法创建群聊。");
    } finally {
      if (!disposed) groupSubmitting.set(false);
    }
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

  const headerTitle = () => createKind() === "group" ? "新建协作群聊" : "新建会话";

  return (
    <Screen title={headerTitle()} avoidKeyboard>
      <RoomHeader title={headerTitle()} subtitle={props.workspaceName} onBack={props.onBack} />
      <Scroll style={layout.flex} keyboardShouldPersistTaps="handled" keyboardDismissMode="on-drag">
        <View style={{ ...layout.column, gap: 10, paddingVertical: 14 }}>
          {props.writable ? (
            <SegmentedControl
              options={[
                { value: "session" as const, label: "单聊会话" },
                { value: "group" as const, label: "协作群聊" },
              ]}
              value={createKind()}
              onChange={(next) => createKind.set(next)}
              disabled={props.sending() || botSubmitting() || groupSubmitting()}
            />
          ) : null}

          {createKind() === "session" ? (
            <View style={{ gap: 8 }}>
              {props.bots.length > 0 ? (
                <SegmentedControl
                  options={[
                    { value: "agent" as const, label: "智能体" },
                    { value: "bot" as const, label: "Bot", badge: props.bots.length },
                  ]}
                  value={sessionMode()}
                  onChange={(next) => {
                    sessionMode.set(next);
                    if (next === "bot" && !props.bots.some((b) => b.id === selectedBotId())) {
                      selectedBotId.set(props.bots[0]?.id ?? "");
                    }
                  }}
                  disabled={props.sending() || botSubmitting()}
                />
              ) : null}

              {sessionMode() === "agent" || props.bots.length === 0 ? (
                <View style={{ gap: 8 }}>
                  <Text style={type.label}>会话名称</Text>
                  <Input testID="session-name" accessibilityLabel="会话名称" placeholder="新会话（选填）" style={field} focusStyle={layout.focus}
                    value={options().name ?? ""} maxLength={80} disabled={props.sending()}
                    onChange={({ value }) => update({ ...options(), name: value || undefined })} />
                  <View style={{ ...layout.row, justifyContent: "space-between", marginTop: 4 }}>
                    <Text style={type.label}>会话配置</Text>
                    <Action label={loading() ? "加载中…" : "刷新选项"} icon="refresh" style={{ paddingHorizontal: 4, gap: 4 }} disabled={loading() || props.sending()} busy={loading()} onPress={() => { void load(); }} />
                  </View>
                  {error() ? <Notice message={error()} /> : !props.writable ? <Notice message="工作台离线，点刷新选项重新连接。" /> : null}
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
                  <ExtensionPickerCard
                    title="扩展能力（选填）"
                    current={extDraft()}
                    writable={props.writable}
                    disabled={props.sending()}
                    loadCatalog={props.extensionsCatalog}
                    onDraftChange={(next) => extDraft.set(next)}
                  />
                </View>
              ) : (
                <View style={{ gap: 10 }}>
                  {botError() ? <Notice message={botError()} /> : null}
                  <Text style={type.label}>选择一个 Bot</Text>
                  <View style={{ gap: 8 }}>
                    {props.bots.map((bot) => {
                      const active = () => activeBotId() === bot.id;
                      return (
                        <Button
                          accessibilityLabel={`选择 Bot ${bot.name}`}
                          selected={active()}
                          disabled={botSubmitting()}
                          onPress={() => selectedBotId.set(bot.id)}
                          style={{
                            ...layout.row,
                            gap: 10,
                            minHeight: 58,
                            paddingHorizontal: 12,
                            paddingVertical: 10,
                            borderRadius: 12,
                            borderWidth: 1,
                            borderColor: active() ? color.accent : color.line,
                            backgroundColor: active() ? color.accentWash : color.panel,
                          }}
                          activeStyle={{ backgroundColor: color.accentWash }}
                        >
                          <BotPixelAvatar avatar={bot.avatar} size={36} radius={10} />
                          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                            <Text style={{ ...type.label, numberOfLines: 1 }}>{bot.name}</Text>
                            <Text style={type.small}>{agentName(bot.agent)}</Text>
                          </View>
                          {active() ? <Icon name="check" size={18} tint={color.accent} /> : null}
                        </Button>
                      );
                    })}
                  </View>
                  <Input
                    accessibilityLabel="补充指令"
                    placeholder="补充指令（选填，留空直接按 Bot 配置启动）"
                    value={botPrompt()}
                    disabled={botSubmitting()}
                    onChange={({ value }) => botPrompt.set(value)}
                    style={{ ...field, minHeight: 46 }}
                    focusStyle={layout.focus}
                  />
                </View>
              )}
            </View>
          ) : (
            <View style={{ gap: 10 }}>
              {groupError() ? <Notice message={groupError()} /> : null}
              <Text style={type.label}>群聊名称</Text>
              <Input
                testID="group-name"
                accessibilityLabel="群聊名称"
                placeholder="协作群聊名称（选填）"
                value={groupName()}
                maxLength={80}
                disabled={groupSubmitting()}
                onChange={({ value }) => groupName.set(value)}
                style={field}
                focusStyle={layout.focus}
              />
              <View style={{ ...layout.row, justifyContent: "space-between", marginTop: 2 }}>
                <Text style={type.label}>{`选择成员（已选 ${groupMembers().length}/8）`}</Text>
                <Text style={type.small}>可点选 1–8 位</Text>
              </View>
              {providers().length > 0 ? (
                <View style={{ gap: 6 }}>
                  <Text style={type.small}>智能体</Text>
                  <View style={{ ...layout.row, flexWrap: "wrap", gap: 8 }}>
                    {providers().map((provider) => {
                      const picked = () => groupMembers().some((m) => !m.botId && m.agent === provider.agent);
                      return (
                        <Button
                          accessibilityLabel={`成员 ${provider.name}`}
                          selected={picked()}
                          disabled={groupSubmitting()}
                          onPress={() => toggleGroupMember({ agent: provider.agent, name: provider.name })}
                          style={{
                            ...layout.row, gap: 7, minHeight: 40, paddingHorizontal: 11, borderRadius: 11,
                            borderWidth: 1,
                            borderColor: picked() ? color.accent : color.line,
                            backgroundColor: picked() ? color.accentWash : color.panel,
                          }}
                          activeStyle={{ backgroundColor: color.accentWash }}
                        >
                          <AgentBadge agent={provider.agent} size={22} />
                          <Text style={{ ...type.label, fontSize: 13.5, color: picked() ? color.accent : color.ink }}>{provider.name}</Text>
                          {picked() ? <Icon name="check" size={14} tint={color.accent} /> : null}
                        </Button>
                      );
                    })}
                  </View>
                </View>
              ) : null}
              {props.bots.length > 0 ? (
                <View style={{ gap: 6 }}>
                  <Text style={type.small}>Bots</Text>
                  <View style={{ ...layout.row, flexWrap: "wrap", gap: 8 }}>
                    {props.bots.map((bot) => {
                      const picked = () => groupMembers().some((m) => m.botId === bot.id);
                      return (
                        <Button
                          accessibilityLabel={`Bot 成员 ${bot.name}`}
                          selected={picked()}
                          disabled={groupSubmitting()}
                          onPress={() => toggleGroupMember({ botId: bot.id, name: bot.name })}
                          style={{
                            ...layout.row, gap: 7, minHeight: 40, paddingHorizontal: 11, borderRadius: 11,
                            borderWidth: 1,
                            borderColor: picked() ? color.info : color.line,
                            backgroundColor: picked() ? color.infoWash : color.panel,
                          }}
                          activeStyle={{ backgroundColor: color.infoWash }}
                        >
                          <BotPixelAvatar avatar={bot.avatar} size={22} radius={6} />
                          <Text style={{ ...type.label, fontSize: 13.5, color: picked() ? color.info : color.ink }}>{bot.name}</Text>
                          {picked() ? <Icon name="check" size={14} tint={color.info} /> : null}
                        </Button>
                      );
                    })}
                  </View>
                </View>
              ) : null}
              {groupMembers().length > 0 ? (
                <View style={{ ...layout.card, padding: 12, gap: 8 }}>
                  <Text style={type.small}>点击成员可设为/取消主持人</Text>
                  <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
                    {groupMembers().map((member, index) => (
                      <Button
                        accessibilityLabel={`${member.name}${member.host ? "，主持人" : "，设为主持人"}`}
                        disabled={groupSubmitting()}
                        onPress={() => toggleGroupHost(index)}
                        style={{
                          ...layout.row, gap: 5, minHeight: 32, paddingHorizontal: 10, borderRadius: 999,
                          borderWidth: 1,
                          borderColor: member.host ? color.warningEdge : color.line,
                          backgroundColor: member.host ? color.warningWash : color.inset,
                        }}
                      >
                        <Text style={{ ...type.small, fontSize: 12, color: member.host ? color.warning : color.ink, fontWeight: member.host ? 650 : 500 }}>
                          {member.host ? `主持 · ${member.name}` : member.name}
                        </Text>
                      </Button>
                    ))}
                  </View>
                </View>
              ) : null}
              <Text style={type.label}>开场消息（选填）</Text>
              <Input
                testID="group-initial-message"
                accessibilityLabel="开场消息"
                placeholder="输入首轮讨论议题（选填）"
                multiline
                value={groupText()}
                disabled={groupSubmitting()}
                onChange={({ value }) => groupText.set(value)}
                style={{ ...field, minHeight: 56 }}
                focusStyle={layout.focus}
              />
              {groupText().trim() ? (
                <SegmentedControl
                  options={[
                    { value: "auto" as const, label: "自动" },
                    { value: "all" as const, label: "@全体" },
                    { value: "discuss" as const, label: "@讨论" },
                  ]}
                  value={groupMode()}
                  onChange={(next) => groupMode.set(next)}
                  disabled={groupSubmitting()}
                />
              ) : null}
            </View>
          )}
        </View>
      </Scroll>
      {createKind() === "group" ? (
        <View style={layout.dock}>
          <View style={{ ...layout.column, paddingTop: 10, paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
            <Action
              label={groupSubmitting() ? "正在创建…" : groupText().trim() ? "创建并开聊" : "创建群聊"}
              primary
              disabled={!props.writable || groupSubmitting() || groupMembers().length === 0}
              busy={groupSubmitting()}
              onPress={() => { void submitGroup(); }}
              style={{ width: "100%", minHeight: 46, borderRadius: 12 }}
            />
          </View>
        </View>
      ) : sessionMode() === "bot" && props.bots.length > 0 ? (
        <View style={layout.dock}>
          <View style={{ ...layout.column, paddingTop: 10, paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
            <Action
              label={botSubmitting() ? "正在启动…" : "发起 Bot 对话"}
              primary
              disabled={!props.writable || botSubmitting() || !activeBotId()}
              busy={botSubmitting()}
              onPress={() => { void submitBot(); }}
              style={{ width: "100%", minHeight: 46, borderRadius: 12 }}
            />
          </View>
        </View>
      ) : (
        <Composer {...props} creating onSend={() => props.onSend(buildSubmitOptions())} disabled={!props.writable || !selected() || loading() || !!error()} />
      )}
    </Screen>
  );
}

type Message = Conversation["messages"][number];

function messageTime(timestamp: string) {
  const time = new Date(timestamp);
  const two = (value: number) => String(value).padStart(2, "0");
  const clock = `${two(time.getHours())}:${two(time.getMinutes())}`;
  const today = new Date();
  if (time.toDateString() === today.toDateString()) return clock;
  const year = time.getFullYear() === today.getFullYear() ? "" : `${time.getFullYear()}/`;
  return `${year}${time.getMonth() + 1}/${time.getDate()} ${clock}`;
}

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
        <View style={{ ...layout.row, flexDirection: user() ? "row-reverse" : "row", alignSelf: user() ? "flex-end" : "flex-start", gap: 6 }}>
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
          {props.message.timestamp && <Text class="select-none" style={type.small}>{messageTime(props.message.timestamp)}</Text>}
        </View>
      </View>
    </View>
  );
}

function sameMessage(first: Message, second: Message) {
  return first.role === second.role && first.text === second.text && first.truncated === second.truncated && first.timestamp === second.timestamp;
}

type MessageRowData = { key: string; message: Message };

// The host sends a bounded tail with no message IDs. Keep the keys of the overlapping rows.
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
  writable: boolean; online: boolean;
  summary?: Session;
  active: () => boolean;
  read: PageReader<Conversation>;
  onAnswer: (submission: QuestionAnswerSubmission) => Promise<void>;
  onConfig: () => void;
  onTasks: () => void;
  onRead: (conversation: Conversation) => void;
  onMarkRead: () => Promise<string | null>;
  onBack: () => void;
}) {
  const summary = signal<Session | null>(null);
  const rows = signal<MessageRowData[]>([]);
  const readError = signal("");
  const refreshing = signal(false);
  const following = signal(true);
  const hasNewMessages = signal(false);
  const pendingQuestion = signal<PendingQuestion | undefined>(undefined);
  const pendingQuestionCount = signal(0);
  const questionState = createQuestionState();
  let list: ListRef | undefined;
  let rowKey = 0;
  let markingRead = false;
  let stateRevision = 0;
  let disposed = false;
  const latestSummary = () => summary() ?? props.summary;
  const status = () => latestSummary()?.status;
  const liveActivityText = () => {
    switch (status()) {
      case "running": return "智能体正在处理…";
      case "connecting": return "正在连接智能体…";
      case "queued": return "消息排队中，等待执行…";
      case "submitted": return "消息已发送，等待响应…";
      default: return "";
    }
  };

  function triggerMarkRead() {
    if (markingRead || disposed) return;
    markingRead = true;
    const rev = ++stateRevision;
    void props.onMarkRead().then((nextStatus) => {
      if (disposed || !nextStatus || rev !== stateRevision) return;
      summary.update((item) => item ? { ...item, status: nextStatus } : item);
    }).finally(() => {
      markingRead = false;
    });
  }

  const cached = signal(true);
  const watcher = pageSync(props.read,
    (conversation, isCached) => {
      cached.set(isCached);
      const { messages, question, pendingQuestions, ...session } = conversation;
      const previous = rows();
      const next = updateRows(previous, messages, () => String(++rowKey));
      const last = previous.at(-1)?.message;
      const latest = next.at(-1)?.message;
      if (!following() && last && latest && (next.length > previous.length ||
        (next.length === previous.length && (last.role !== latest.role || last.text !== latest.text)))) {
        hasNewMessages.set(true);
      }
      rows.set(next);
      readError.set("");
      stateRevision++;
      summary.set(session);
      pendingQuestion.set(question);
      pendingQuestionCount.set(pendingQuestions ?? (question ? 1 : 0));
      props.onRead(conversation);
    },
    (error) => {
      if (!props.online) cached.set(true);
      readError.set(error instanceof Error && error.message.trim() ? error.message : "无法加载会话。");
    },
    refreshing.set,
  );

  async function handleAnswer(submission: QuestionAnswerSubmission) {
    if (questionState.submitting() || disposed) return;
    questionState.submitting.set(true);
    questionState.submitError.set("");
    try {
      await props.onAnswer(submission);
      if (disposed) return;
      const remaining = Math.max(0, pendingQuestionCount() - 1);
      pendingQuestionCount.set(remaining);
      if (remaining === 0) {
        pendingQuestion.set(undefined);
        summary.update((item) => item ? { ...item, status: "running" } : item);
      }
      watcher.start(false);
    } catch (error) {
      if (disposed) return;
      const msg = error instanceof Error && error.message.trim() ? error.message : "提交失败，请重试。";
      questionState.submitError.set(msg);
      if (error instanceof ApiError && error.code === "conflict") {
        watcher.start(false);
      }
    } finally {
      if (!disposed) questionState.submitting.set(false);
    }
  }

  effect(() => {
    const activeQuestion = props.writable && !cached() ? pendingQuestion() : undefined;
    untracked(() => questionState.sync(activeQuestion));
  });
  effect(() => {
    if (!props.active()) return;
    untracked(() => watcher.start(!summary()));
    cleanup(watcher.stop);
  });
  effect(() => {
    if (props.writable && !cached() && props.active() && following() && summary()?.status === "unread") {
      untracked(triggerMarkRead);
    }
  });
  cleanup(() => {
    disposed = true;
  });

  const showQuestionCard = () => props.writable && !cached() && !!pendingQuestion();
  const showComposer = () => props.writable && !cached() && (!pendingQuestion() || questionState.collapsed());

  return (
    <Screen title="会话" avoidKeyboard>
      <RoomHeader
        title={latestSummary()?.name || "会话"}
        subtitle={agentName(latestSummary()?.agent ?? "")}
        status={status()}
        agent={latestSummary()?.agent}
        botAvatar={latestSummary()?.botAvatar}
        onConfig={props.onConfig}
        onTasks={props.onTasks}
        queued={latestSummary()?.queued}
        onBack={props.onBack}
        onRefresh={() => watcher.start()}
        busy={refreshing()}
      />
      {readError() ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message={`加载失败 · ${readError()}`} />
        </View>
      ) : status() === "awaiting_approval" ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message="请在电脑端确认待审批操作。" />
        </View>
      ) : status() === "awaiting_answer" && !pendingQuestion() ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message={props.writable && !cached() ? "正在加载智能体提问…" : "请在电脑端回答智能体的提问。"} />
        </View>
      ) : status() === "failed" ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message={latestSummary()?.error || "会话执行失败，请在电脑端检查或重试发送。"} />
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
            onScroll={(event) => {
              const atBottom = event.offset.y + event.size.height >= event.contentSize.height - 56;
              following.set(atBottom);
              if (atBottom) hasNewMessages.set(false);
            }}
            footer={() => {
              const hint = liveActivityText();
              if (!hint) return <View style={{ height: 0 }} />;
              return (
                <View style={{ ...layout.column, paddingTop: 4, paddingBottom: 8 }}>
                  <View style={{
                    ...layout.row,
                    alignSelf: "flex-start",
                    gap: 6,
                    paddingHorizontal: 10,
                    paddingVertical: 5,
                    borderRadius: 10,
                    backgroundColor: color.accentWash,
                  }}>
                    <Icon name={status() === "queued" ? "clock" : "loader"} size={14} tint={color.accent} />
                    <Text style={{ ...type.small, color: color.accent, fontWeight: 500 }}>{hint}</Text>
                  </View>
                </View>
              );
            }}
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
            label={hasNewMessages() ? "有新消息" : "最新消息"}
            icon="latest"
            onPress={() => list?.scrollToEnd({ animated: true })}
            style={{ position: "absolute", bottom: 8, alignSelf: "center", ...layout.glass }}
          />
        )}
      </View>
      {showQuestionCard() ? (
        <QuestionCard
          question={pendingQuestion()!}
          pendingCount={Math.max(1, pendingQuestionCount())}
          state={questionState}
          onSubmit={handleAnswer}
        />
      ) : null}
      {showComposer() ? (
        <Composer {...props} />
      ) : !showQuestionCard() ? (
        <View style={{ ...layout.column, paddingVertical: 12, paddingBottom: 12 + safeArea().bottom }}>
          <Text style={{ ...type.muted, textAlign: "center" }}>{props.online && !cached() ? "当前设备仅有查看权限" : "离线 · 只读缓存"}</Text>
        </View>
      ) : null}
    </Screen>
  );
}

function configStatusHint(current: SessionConfig) {
  switch (current.status) {
    case "offline": return "连接会话后可查看并调整模型参数。";
    case "connecting": return "正在连接，连接后会自动更新配置。";
    case "queued":
    case "running": return "任务结束后即可调整参数。";
    case "awaiting_approval": return "请先在电脑端完成审批。";
    case "awaiting_answer": return "请先返回会话回答智能体的提问。";
    case "failed": return "会话异常，请在电脑端检查后刷新。";
  }
  if (!current.fields.length) return "当前智能体没有提供可配置的选项。";
  return current.editable ? "选择后立即应用到当前会话。" : "当前会话仅支持查看配置。";
}

export function SessionConfigScreen(props: {
  writable: boolean; online: boolean;
  active: () => boolean;
  onBack: () => void;
  read: PageReader<SessionConfig>;
  apply: (version: string, field: ConfigField, value: string) => Promise<SessionConfig>;
  connect: () => Promise<SessionConfig>;
  loadExtensionsCatalog: Client["extensionsCatalog"];
  applyExtensions: (payload: { action: "reset" } | ({ action: "set" } & ExtensionSelection)) => Promise<SessionExtensionsState>;
  onSync?: (config: SessionConfig) => void;
}) {
  const config = signal<SessionConfig | null>(null);
  const extState = signal<SessionExtensionsState>(emptyExtensions());
  const pending = signal("");
  const error = signal("");
  const notice = signal("");
  let revision = 0;
  let catalogCache: Promise<ExtensionsCatalog> | null = null;
  const loadCatalogOnce = () => {
    if (!catalogCache) {
      catalogCache = props.loadExtensionsCatalog().catch((reason) => {
        catalogCache = null;
        throw reason;
      });
    }
    return catalogCache;
  };
  const busy = () => !!pending();
  const hasConfig = () => config() !== null;
  const visibleFields = () => parameters.flatMap(([key, label]) => {
    const entry = config()?.fields.find((item) => item.field === key);
    return entry ? [{ ...entry, label }] : [];
  });

  const watcher = pageSync(props.read, (next) => {
    config.set(next);
    extState.set(next.extensions ?? emptyExtensions());
    props.onSync?.(next);
    error.set("");
  }, (reason) => error.set(reason instanceof Error ? reason.message : "无法获取会话配置。"),
  (loading) => pending.set(loading ? "正在刷新配置…" : ""));

  async function load(operation: () => Promise<SessionConfig>, progress: string, success = "") {
    if (!props.active() || busy()) return;
    const request = ++revision;
    watcher.stop();
    pending.set(progress);
    error.set("");
    notice.set("");
    try {
      const next = await operation();
      if (request !== revision) return;
      config.update((prev) => ({
        ...next,
        botId: next.botId ?? prev?.botId,
        botName: next.botName ?? prev?.botName,
        botAvatar: next.botAvatar ?? prev?.botAvatar,
        extensions: next.extensions ?? prev?.extensions,
      }));
      props.onSync?.(config() ?? next);
      notice.set(success);
    } catch (reason) {
      if (request === revision) error.set(reason instanceof Error ? reason.message : "操作失败，请刷新配置。");
    } finally {
      if (request === revision) {
        pending.set("");
        if (!error()) watcher.start(false);
      }
    }
  }

  function refresh() {
    notice.set("");
    watcher.start();
  }

  effect(() => {
    if (!props.active()) return;
    untracked(() => watcher.start(!config()));
    cleanup(() => {
      revision++;
      watcher.stop();
    });
  });

  return (
    <Screen title="会话配置">
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, paddingHorizontal: 6, minHeight: 60, gap: 6 }}>
          <Action label="返回会话" icon="back" iconOnly onPress={props.onBack} />
          <Text role="header" style={{ ...type.heading, flex: 1 }}>会话配置</Text>
          <Action label="刷新配置" icon="refresh" iconOnly disabled={busy()} busy={busy()} onPress={refresh} />
        </View>
      </View>
      <Scroll
        style={layout.flex}
        contentStyle={{ paddingTop: 16, paddingBottom: 16 + safeArea().bottom }}
      >
        <View style={{ ...layout.column, gap: 12 }}>
          {error() ? <Notice message={error()} /> : null}
          {hasConfig() ? (
            <View style={{ gap: 12 }}>
              <View style={{ ...layout.glass, gap: 10, padding: 14 }}>
                <View style={{ ...layout.row, justifyContent: "space-between", gap: 10 }}>
                  <AgentBadge agent={config()!.agent} botAvatar={config()!.botAvatar} size={34} />
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <Text style={{ ...type.label, numberOfLines: 1 }}>{config()!.name || "未命名会话"}</Text>
                    <Text style={{ ...type.small, numberOfLines: 1 }}>
                      {config()!.botName && config()!.botName !== agentName(config()!.agent)
                        ? `${config()!.botName} · ${agentName(config()!.agent)}`
                        : agentName(config()!.agent)}
                    </Text>
                  </View>
                  <Status value={config()!.status} />
                </View>
                <Text style={type.muted}>{props.writable ? configStatusHint(config()!) : props.online ? "当前设备仅有查看权限" : "离线 · 只读缓存"}</Text>
                {props.writable && config()!.status === "offline" ? (
                  <Action
                    label="连接会话"
                    primary
                    disabled={busy()}
                    busy={busy()}
                    onPress={() => { void load(props.connect, "正在连接会话…"); }}
                  />
                ) : null}
              </View>
              {visibleFields().length ? (
                <View style={layout.card}>
                  {visibleFields().map((entry, index) => (
                    <View style={index > 0 ? { borderTopWidth: 1, borderColor: color.line } : undefined}>
                      <SessionSelect
                        label={entry.label}
                        items={entry.options}
                        value={entry.current}
                        emptyText="未设置"
                        disabled={!props.writable || busy() || !!error() || !config()?.editable}
                        onChange={(value) => {
                          const current = config();
                          if (!current?.editable || value === entry.current || !value) return;
                          void load(() => props.apply(current.version, entry.field, value),
                            `正在更新${entry.label}…`, `已更新${entry.label}`);
                        }}
                      />
                    </View>
                  ))}
                </View>
              ) : null}
              <ExtensionPickerCard
                title="扩展能力"
                current={extState()}
                hasBot={extState().hasBot || !!config()?.botId}
                custom={extState().custom}
                writable={props.writable}
                disabled={busy() || !props.online}
                loadCatalog={loadCatalogOnce}
                onApply={async (selection) => {
                  const next = await props.applyExtensions({ action: "set", ...selection });
                  extState.set(next);
                }}
                onReset={async () => {
                  const next = await props.applyExtensions({ action: "reset" });
                  extState.set(next);
                }}
              />
              {pending() || notice() ? (
                <Text accessibilityLiveRegion="polite" style={{ ...type.muted, color: busy() ? color.accent : color.success }}>
                  {pending() || notice()}
                </Text>
              ) : null}
            </View>
          ) : (
            <EmptyState
              icon="sliders"
              title={error() ? "暂时无法加载会话配置" : "正在读取会话配置…"}
              description={error() ? "请点击右上角刷新配置重试。" : undefined}
            />
          )}
        </View>
      </Scroll>
    </Screen>
  );
}
