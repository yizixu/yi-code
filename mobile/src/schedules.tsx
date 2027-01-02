import { cleanup, safeArea, Scroll, signal, Text, View } from "nsh";
import type { ScheduleItem } from "./api";
import { Action, Icon, Notice, Screen } from "./screens";
import { color, layout, type } from "./styles";

function formatRunTime(raw?: string) {
  if (!raw) return "";
  const date = new Date(raw);
  if (!Number.isFinite(date.getTime())) return raw;
  const two = (n: number) => String(n).padStart(2, "0");
  return `${date.getMonth() + 1}/${date.getDate()} ${two(date.getHours())}:${two(date.getMinutes())}`;
}

export function SchedulesScreen(props: {
  writable: boolean;
  load: () => Promise<ScheduleItem[]>;
  onAction: (id: string, action: "enable" | "disable" | "run") => Promise<{ accepted: boolean; enabled?: boolean; runId?: string }>;
  onBack: () => void;
}) {
  const items = signal<ScheduleItem[] | null>(null);
  const loading = signal(false);
  const busyId = signal<string | null>(null);
  const error = signal("");
  const notice = signal("");
  let disposed = false;
  cleanup(() => { disposed = true; });

  async function refresh() {
    if (loading()) return;
    loading.set(true);
    error.set("");
    try {
      const list = await props.load();
      if (!disposed) items.set(list);
    } catch (reason) {
      if (!disposed) error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法读取定时任务。");
    } finally {
      if (!disposed) loading.set(false);
    }
  }
  void refresh();

  async function act(item: ScheduleItem, action: "enable" | "disable" | "run") {
    if (!props.writable || busyId()) return;
    busyId.set(item.id);
    error.set("");
    notice.set("");
    try {
      await props.onAction(item.id, action);
      if (disposed) return;
      if (action === "run") {
        notice.set(`已触发「${item.name}」立即执行。`);
      } else {
        const nextEnabled = action === "enable";
        items.update((list) => list?.map((entry) => entry.id === item.id ? { ...entry, enabled: nextEnabled } : entry) ?? null);
        notice.set(`已${nextEnabled ? "启用" : "暂停"}「${item.name}」。`);
      }
    } catch (reason) {
      if (!disposed) error.set(reason instanceof Error && reason.message.trim() ? reason.message : "操作失败，请重试。");
    } finally {
      if (!disposed) busyId.set(null);
    }
  }

  return (
    <Screen title="定时任务">
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 58, gap: 6, paddingHorizontal: 8 }}>
          <Action label="返回目录" icon="back" iconOnly onPress={props.onBack} />
          <Text role="header" style={{ ...type.heading, flex: 1 }}>定时任务</Text>
          <Action label="刷新定时任务" icon="refresh" iconOnly disabled={loading()} busy={loading()}
            onPress={() => { void refresh(); }} />
        </View>
      </View>

      <Scroll style={layout.flex} contentStyle={{ paddingTop: 14, paddingBottom: 18 + safeArea().bottom }}>
        <View style={{ ...layout.column, gap: 10 }}>
          {error() ? <Notice message={error()} /> : null}
          {notice() ? <Notice message={notice()} /> : null}
          {items() === null ? (
            <Text style={{ ...type.muted, textAlign: "center", paddingVertical: 32 }}>
              {error() ? "暂时无法加载定时任务" : "正在读取定时任务…"}
            </Text>
          ) : items()!.length === 0 ? (
            <View style={{ ...layout.card, padding: 22, gap: 8, alignItems: "center" }}>
              <Icon name="clock" size={28} tint={color.accent} />
              <Text style={type.heading}>暂无定时任务</Text>
              <Text style={{ ...type.muted, textAlign: "center" }}>可在电脑端创建 Cron、每日、每周或间隔执行的任务，并在手机上随时启停或触发。</Text>
            </View>
          ) : items()!.map((item) => (
            <View style={{ ...layout.card, padding: 14, gap: 8 }}>
              <View style={{ ...layout.row, justifyContent: "space-between", gap: 8 }}>
                <Text style={{ ...type.label, flex: 1, minWidth: 0, numberOfLines: 2 }}>{item.name}</Text>
                <View style={{
                  paddingHorizontal: 8, paddingVertical: 2, borderRadius: 8,
                  backgroundColor: item.enabled ? color.successWash : color.neutral,
                }}>
                  <Text style={{
                    ...type.small, fontSize: 11, fontWeight: 650,
                    color: item.enabled ? color.success : color.secondary,
                  }}>{item.enabled ? "已启用" : "已暂停"}</Text>
                </View>
              </View>
              <Text style={{ ...type.muted, fontSize: 13 }}>{`周期：${item.triggerSummary}`}</Text>
              <Text style={{ ...type.small, numberOfLines: 2 }}>{`目标：${item.targetSummary}`}</Text>
              <View style={{ ...layout.row, flexWrap: "wrap", gap: 10 }}>
                {item.nextRunAt && item.enabled ? (
                  <Text style={type.small}>{`下次：${formatRunTime(item.nextRunAt)}`}</Text>
                ) : null}
                {item.lastRunAt ? (
                  <Text style={{
                    ...type.small,
                    color: item.lastStatus === "failed" ? color.danger : color.secondary,
                  }}>
                    {`上次：${formatRunTime(item.lastRunAt)}${item.lastStatus ? ` (${item.lastStatus})` : ""}`}
                  </Text>
                ) : null}
              </View>
              {props.writable ? (
                <View style={{ ...layout.row, justifyContent: "flex-end", gap: 8, paddingTop: 4, borderTopWidth: 1, borderColor: color.line }}>
                  <Action
                    label={item.enabled ? "暂停" : "启用"}
                    disabled={busyId() !== null}
                    onPress={() => { void act(item, item.enabled ? "disable" : "enable"); }}
                    style={{ minHeight: 36, paddingHorizontal: 12, backgroundColor: color.neutral }}
                  />
                  <Action
                    label="立即执行"
                    primary
                    disabled={busyId() !== null}
                    busy={busyId() === item.id}
                    onPress={() => { void act(item, "run"); }}
                    style={{ minHeight: 36, paddingHorizontal: 14 }}
                  />
                </View>
              ) : null}
            </View>
          ))}
        </View>
      </Scroll>
    </Screen>
  );
}
