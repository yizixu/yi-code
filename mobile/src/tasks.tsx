import { cleanup, effect, List, safeArea, signal, Text, untracked, View } from "nsh";
import type { QueueEntry, TaskAction, TaskState } from "./api";
import { Action, Notice, Screen, Status } from "./screens";
import { color, layout, type } from "./styles";

const receipts: Record<TaskAction, string> = {
  cancel: "已请求中断当前轮。",
  resume: "已请求继续发送。",
  open: "已在电脑端打开会话。",
  dequeue: "已移出队列。",
  "move-to-front": "已移到队首。",
  steer: "已提交插话请求。",
};

type Confirmation = { action: "cancel" | "dequeue" | "steer"; item?: QueueEntry };

export function TaskScreen(props: {
  active: () => boolean;
  onBack: () => void;
  read: () => Promise<TaskState>;
  control: (version: string, action: TaskAction, message?: string) => Promise<void>;
  onSync?: (state: TaskState) => void;
}) {
  const state = signal<TaskState | null>(null);
  const loading = signal(false);
  const submitting = signal(false);
  const confirm = signal<Confirmation | null>(null);
  const error = signal("");
  const notice = signal("");
  const pending = () => state()?.status === "awaiting_approval" || state()?.status === "awaiting_answer";
  const running = () => state()?.status === "running";
  const canSteer = () => running() && state()?.canSteer && !!state()?.activeTurnId;
  const disabled = () => loading() || submitting() || !!error() || !!confirm();
  let disposed = false;
  cleanup(() => { disposed = true; });

  async function refresh() {
    if (!props.active() || loading() || submitting() || confirm()) return;
    loading.set(true);
    try {
      const next = await props.read();
      if (disposed) return;
      if (state()?.version !== next.version || state()?.name !== next.name) state.set(next);
      props.onSync?.(next);
      error.set("");
    } catch (reason) {
      if (!disposed) error.set(reason instanceof Error ? reason.message : "无法获取任务状态。");
    } finally {
      if (!disposed) loading.set(false);
    }
  }

  effect(() => {
    if (!props.active()) return;
    confirm.set(null);
    untracked(() => { void refresh(); });
    const timer = setInterval(refresh, 5000);
    cleanup(() => clearInterval(timer));
  });

  async function submit(action: TaskAction, item?: QueueEntry) {
    const current = state();
    if (!current || !props.active() || loading() || submitting() || error()) return;
    submitting.set(true);
    confirm.set(null);
    notice.set("");
    try {
      await props.control(current.version, action, item?.id);
      if (!disposed) notice.set(receipts[action]);
    } catch (reason) {
      if (!disposed) notice.set(reason instanceof Error ? reason.message : "操作结果未知，请刷新后确认。");
    } finally {
      if (!disposed) {
        submitting.set(false);
        void refresh();
      }
    }
  }

  return (
    <Screen title="任务与队列">
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, paddingHorizontal: 6, minHeight: 60, gap: 6 }}>
          <Action label="返回会话" icon="back" iconOnly onPress={props.onBack} />
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text role="header" style={type.heading}>任务与队列</Text>
            <Text style={{ ...type.small, numberOfLines: 1 }}>{state()?.name || "当前会话"}</Text>
          </View>
          <Action label="刷新任务" icon="refresh" iconOnly disabled={loading() || submitting() || !!confirm()}
            onPress={() => { notice.set(""); void refresh(); }} />
        </View>
      </View>
      <List style={layout.flex} each={state()?.queue ?? []} keyExtractor={(item) => item.id}
        estimatedItemSize={138} contentStyle={{ paddingTop: 16, paddingBottom: 16 + safeArea().bottom }}
        header={() => (
          <View style={{ ...layout.column, gap: 12, paddingBottom: 12 }}>
            {error() ? <Notice message={error()} /> : null}
            {notice() ? <Notice message={notice()} /> : null}
            {state() ? (
              <View style={{ ...layout.glass, gap: 12, padding: 14 }}>
                <View style={{ ...layout.row, justifyContent: "space-between" }}>
                  <Text style={type.label}>当前任务</Text>
                  <Status value={state()!.status} />
                </View>
                {state()!.approvals.map((title) => <Text style={type.body}>{title}</Text>)}
                {pending() ? <Text style={type.muted}>{state()!.status === "awaiting_approval"
                  ? "在电脑端查看操作详情并确认或拒绝。" : "在电脑端填写智能体的提问表单。"}</Text> : null}
                {pending() ? <Action label="在电脑打开" primary disabled={disabled()} onPress={() => { void submit("open"); }} /> : null}
                {running() || pending() ? <Action label="中断当前轮" danger disabled={disabled()}
                  style={{ backgroundColor: color.neutral }} onPress={() => confirm.set({ action: "cancel" })} /> : null}
              </View>
            ) : null}
            {state() ? <View style={{ ...layout.row, justifyContent: "space-between" }}>
              <Text style={type.label}>{`待发消息 · ${state()!.queue.length}`}</Text>
              {state()!.queue.length && !pending() && !running() && state()!.status !== "connecting" ? (
                <Action label="继续发送" disabled={disabled()} onPress={() => { void submit("resume"); }} />
              ) : null}
            </View> : null}
          </View>
        )}
        empty={() => <View style={{ ...layout.column, alignItems: "center", paddingTop: 16 }}>
          <Text style={type.muted}>{state() ? "暂无待发消息" : error() ? "请刷新重试" : "正在读取任务…"}</Text>
        </View>}>
        {(item, index) => (
          <View style={{ ...layout.column, paddingBottom: 10 }}>
            <View style={{ ...layout.card, padding: 14, gap: 8 }}>
              <Text style={type.small}>{`${index() + 1} · ${item().notification ? "协作通知" : "待发送"}`}</Text>
              {item().text ? <Text class="select-text" style={type.body}>{item().text}</Text> : null}
              {item().attachments ? <Text style={type.small}>{`${item().attachments} 个附件`}</Text> : null}
              {!item().notification ? <View style={{ ...layout.row, justifyContent: "flex-end", flexWrap: "wrap", gap: 4, borderTopWidth: 1, borderColor: color.line }}>
                {index() > 0 ? <Action label="移到队首" style={{ paddingHorizontal: 6 }} disabled={disabled()}
                  onPress={() => { void submit("move-to-front", item()); }} /> : null}
                {canSteer() ? <Action label="插入当前轮" style={{ paddingHorizontal: 6 }} disabled={disabled()}
                  onPress={() => confirm.set({ action: "steer", item: item() })} /> : null}
                <Action label="移除" danger style={{ paddingHorizontal: 6 }} disabled={disabled()}
                  onPress={() => confirm.set({ action: "dequeue", item: item() })} />
              </View> : null}
            </View>
          </View>
        )}
      </List>
      {confirm() ? <View style={{ ...layout.dock, backgroundColor: color.floating, borderTopWidth: 1, borderColor: color.line }}>
        <View style={{ ...layout.column, paddingTop: 14, gap: 8, paddingBottom: 12 + safeArea().bottom }}>
          <Text style={type.label}>{confirm()!.action === "cancel" ? "中断当前轮？待发消息会保留。"
            : confirm()!.action === "steer" ? "将这条消息插入当前轮？" : "从队列移除这条消息？"}</Text>
          {confirm()!.item ? <Text style={{ ...type.muted, numberOfLines: 3 }}>{confirm()!.item!.text || "附件消息"}</Text> : null}
          <View style={{ ...layout.row, justifyContent: "flex-end", gap: 8 }}>
            <Action label="取消" onPress={() => confirm.set(null)} />
            <Action label="确认" primary onPress={() => {
              const request = confirm();
              if (request) void submit(request.action, request.item);
            }} />
          </View>
        </View>
      </View> : null}
    </Screen>
  );
}
