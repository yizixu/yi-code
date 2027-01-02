import {
  cleanup, Clipboard, effect, Keyboard, keyboardFrame, List, platform, safeArea, Scroll, signal, Text, untracked, View,
  type ListRef,
} from "nsh";
import { Button, Input, TextView } from "nsh/base";
import type {
  BotSummary, GroupControlRequest, GroupDetail, GroupMemberSummary, GroupReply, GroupRound, GroupSendMode, Provider,
} from "./api";
import { AgentBadge, agentName, GroupAvatarStack } from "./avatars";
import { pageSync, type PageReader } from "./sync";
import { Action, Icon, Notice, Screen, Status } from "./screens";
import { color, field, layout, type } from "./styles";

function replyStatusBadge(state: string): { label: string; fg: string; bg: string } | null {
  switch (state) {
    case "running": return { label: "回复中", fg: color.accent, bg: color.accentWash };
    case "queued": return { label: "排队中", fg: color.accent, bg: color.accentWash };
    case "failed": return { label: "失败", fg: color.danger, bg: color.dangerWash };
    case "cancelled": return { label: "已停止", fg: color.secondary, bg: color.neutral };
    case "interrupted": return { label: "已中断", fg: color.warning, bg: color.warningWash };
    default: return null;
  }
}

function memberStateText(state: string): { label: string; fg: string } {
  switch (state) {
    case "awaiting_approval": return { label: "待审批", fg: color.warning };
    case "awaiting_answer": return { label: "待回答", fg: color.warning };
    case "running": return { label: "回复中", fg: color.accent };
    case "queued": return { label: "排队中", fg: color.accent };
    default: return { label: "空闲", fg: color.secondary };
  }
}

function GroupReplyCard(props: {
  reply: GroupReply;
  member?: GroupMemberSummary;
  writable: boolean;
  onOpenOnDesktop: (slug: string) => void;
}) {
  const feedback = signal("");
  let timer: ReturnType<typeof setTimeout> | undefined;
  let disposed = false;
  cleanup(() => {
    disposed = true;
    clearTimeout(timer);
  });

  async function copy(text: string, okText = "已复制") {
    let message = okText;
    try {
      await Clipboard.writeText(text);
    } catch {
      message = "复制失败";
    }
    if (disposed) return;
    clearTimeout(timer);
    feedback.set(message);
    timer = setTimeout(() => { if (!disposed) feedback.set(""); }, 1800);
  }

  const badge = () => replyStatusBadge(props.reply.state);
  const pendingDesktop = () => props.member?.state === "awaiting_approval" || props.member?.state === "awaiting_answer";

  return (
    <View style={{
      backgroundColor: color.panel,
      borderRadius: 14,
      borderWidth: 1,
      borderColor: pendingDesktop() ? color.warningEdge : color.line,
      padding: 12,
      gap: 8,
    }}>
      <View style={{ ...layout.row, gap: 8 }}>
        <AgentBadge
          agent={props.member?.agent ?? ""}
          botAvatar={props.member?.botAvatar}
          size={26}
        />
        <Text style={{ ...type.label, fontSize: 14, flexShrink: 1, numberOfLines: 1 }}>{props.reply.name}</Text>
        {props.member?.host ? (
          <View style={{
            paddingHorizontal: 6, paddingVertical: 1, borderRadius: 6,
            backgroundColor: color.warningWash, borderWidth: 1, borderColor: color.warningEdge,
          }}>
            <Text style={{ ...type.small, fontSize: 11, color: color.warning, fontWeight: 600 }}>主持</Text>
          </View>
        ) : null}
        <View style={{ flex: 1 }} />
        {badge() ? (
          <View style={{
            paddingHorizontal: 7, paddingVertical: 2, borderRadius: 7,
            backgroundColor: badge()!.bg,
          }}>
            <Text style={{ ...type.small, fontSize: 11, color: badge()!.fg, fontWeight: 600 }}>{badge()!.label}</Text>
          </View>
        ) : null}
      </View>

      {props.reply.text ? (
        <TextView
          markdown={props.reply.text}
          selectable
          options={{ images: false, html: false, preserveLineBreaks: true }}
          codeBlockActions={[{ id: "copy", label: "复制代码" }]}
          onLinkPress={({ url }) => { void copy(url, "链接已复制"); }}
          styles={{
            root: { ...type.body, fontSize: 14, lineHeight: 21, gap: 8, minWidth: 0, color: color.ink },
            heading: { color: color.ink, fontWeight: 650 },
            code: { color: color.accent, backgroundColor: color.accentWash, borderRadius: 4, paddingHorizontal: 4, fontSize: "0.9em" },
            codeBlock: { backgroundColor: color.inset, borderWidth: 1, borderColor: color.line, borderRadius: 10 },
            codeBlockScroll: { marginRight: 32 },
            codeBlockCode: { fontSize: 12.5, lineHeight: 19, color: color.ink },
            link: { color: color.accent },
          }}
        />
      ) : props.reply.state === "running" || props.reply.state === "queued" ? (
        <Text style={type.muted}>{props.reply.state === "queued" ? "排队等待发言…" : "正在思考回复…"}</Text>
      ) : null}

      {props.reply.error ? (
        <Text style={{ ...type.small, color: color.danger }}>{props.reply.error}</Text>
      ) : null}
      {props.reply.truncated ? (
        <Text style={type.small}>内容较长，已截断显示</Text>
      ) : null}

      {pendingDesktop() && props.writable ? (
        <Action
          label={props.member?.state === "awaiting_approval" ? "在电脑端审批" : "在电脑端查看提问"}
          onPress={() => props.onOpenOnDesktop(props.reply.slug)}
          style={{ minHeight: 36, backgroundColor: color.warningWash, borderWidth: 1, borderColor: color.warningEdge }}
        />
      ) : null}

      {props.reply.text ? (
        <View style={{ ...layout.row, justifyContent: "flex-end", gap: 6 }}>
          <Button
            accessibilityLabel={`复制 ${props.reply.name} 的回复`}
            onPress={() => { void copy(props.reply.text); }}
            style={{ ...layout.row, ...layout.center, gap: 4, minHeight: 26, paddingHorizontal: 6, borderRadius: 7 }}
            activeStyle={{ backgroundColor: color.neutral }}
          >
            <Icon name={feedback() ? "check" : "copy"} size={14} tint={feedback() ? color.success : color.secondary} />
            {feedback() ? <Text style={{ ...type.small, color: color.success }}>{feedback()}</Text> : null}
          </Button>
        </View>
      ) : null}
    </View>
  );
}

function GroupRoundBlock(props: {
  round: GroupRound;
  members: GroupMemberSummary[];
  writable: boolean;
  onOpenOnDesktop: (slug: string) => void;
}) {
  const memberBySlug = (slug: string) => props.members.find((m) => m.slug === slug);
  const fromMe = () => props.round.sender === "我" || props.round.sender === "Me";

  return (
    <View style={{ ...layout.column, paddingVertical: 8, gap: 8 }}>
      {props.round.summary ? (
        <View style={{
          backgroundColor: color.accentWash,
          borderRadius: 15,
          borderWidth: 1,
          borderColor: color.accentEdge,
          padding: 13,
          gap: 6,
        }}>
          <View style={{ ...layout.row, gap: 6 }}>
            <Icon name="sparkles" size={16} tint={color.accent} />
            <Text style={{ ...type.label, fontSize: 13, color: color.accent }}>主持人汇总</Text>
          </View>
          <Text style={{ ...type.body, fontSize: 14, color: color.ink }}>{props.round.text}</Text>
        </View>
      ) : (
        <View style={{
          alignSelf: fromMe() ? "flex-end" : "stretch",
          maxWidth: fromMe() ? "88%" : undefined,
          backgroundColor: fromMe() ? color.bubble : color.infoWash,
          borderWidth: 1,
          borderColor: fromMe() ? color.accentEdge : color.infoEdge,
          borderRadius: 16,
          paddingHorizontal: 14,
          paddingVertical: 10,
          gap: 4,
        }}>
          <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
            <Text style={{ ...type.small, fontWeight: 600, color: fromMe() ? color.accent : color.info }}>
              {props.round.sender}
            </Text>
            {props.round.mentions ? (
              <View style={{
                paddingHorizontal: 6, paddingVertical: 1, borderRadius: 6,
                backgroundColor: color.glass,
              }}>
                <Text style={{ ...type.small, fontSize: 11, color: color.accent, fontWeight: 600 }}>
                  {props.round.mentions}
                </Text>
              </View>
            ) : null}
            {props.round.sequential ? (
              <Text style={{ ...type.small, fontSize: 11 }}>顺序讨论</Text>
            ) : null}
          </View>
          <Text style={{ ...type.body, color: color.ink }}>{props.round.text}</Text>
        </View>
      )}
      {props.round.replies.map((reply) => (
        <GroupReplyCard
          reply={reply}
          member={memberBySlug(reply.slug)}
          writable={props.writable}
          onOpenOnDesktop={props.onOpenOnDesktop}
        />
      ))}
    </View>
  );
}

export function GroupScreen(props: {
  writable: boolean;
  online: boolean;
  active: () => boolean;
  draft: () => string;
  setDraft: (value: string) => void;
  bots: BotSummary[];
  read: PageReader<GroupDetail>;
  providers: () => Promise<Provider[]>;
  onSend: (text: string, mode: GroupSendMode, to?: string) => Promise<void>;
  onControl: (req: GroupControlRequest) => Promise<{ memberId?: string }>;
  onDeleted: () => void;
  onBack: () => void;
}) {
  const detail = signal<GroupDetail | null>(null);
  const error = signal("");
  const notice = signal("");
  const refreshing = signal(false);
  const sending = signal(false);
  const following = signal(true);
  const hasNew = signal(false);
  const routeMode = signal<GroupSendMode>("auto");
  const targetSlug = signal<string | undefined>(undefined);
  const showMembers = signal(false);
  const availableProviders = signal<Provider[]>([]);
  const loadingProviders = signal(false);
  const renameText = signal("");
  const confirmingDelete = signal(false);
  const memberBusy = signal(false);
  const copyFeedback = signal("");
  let list: ListRef | undefined;
  let clearedMention = false;
  let disposed = false;
  cleanup(() => { disposed = true; });

  const watcher = pageSync(
    props.read,
    (next) => {
      const prevRounds = detail()?.rounds.length ?? 0;
      const prevLastLen = detail()?.rounds.at(-1)?.replies.reduce((sum, r) => sum + r.text.length, 0) ?? 0;
      const nextLastLen = next.rounds.at(-1)?.replies.reduce((sum, r) => sum + r.text.length, 0) ?? 0;
      if (!following() && (next.rounds.length > prevRounds || nextLastLen > prevLastLen)) {
        hasNew.set(true);
      }
      detail.set(next);
      error.set("");
      if (!renameText()) renameText.set(next.name);
      if (targetSlug() && !next.members.some((m) => m.slug === targetSlug())) {
        targetSlug.set(undefined);
      }
    },
    (reason) => error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法加载群聊。"),
    refreshing.set,
  );

  effect(() => {
    if (!props.active()) return;
    untracked(() => watcher.start(!detail()));
    cleanup(watcher.stop);
  });

  effect(() => {
    const current = detail();
    if (props.writable && props.online && props.active() && following() && current?.unreadMention && !clearedMention) {
      clearedMention = true;
      void props.onControl({ action: "read" }).then(() => {
        if (!disposed) detail.update((item) => item ? { ...item, unreadMention: false } : item);
      }).catch(() => {
        clearedMention = false;
      });
    }
    if (current && !current.unreadMention) clearedMention = false;
  });

  const busy = () => {
    const s = detail()?.status;
    return s === "running" || s === "queued" || s === "awaiting_approval" || s === "awaiting_answer";
  };

  async function submit() {
    const text = props.draft().trim();
    if (!text || !props.writable || sending()) return;
    sending.set(true);
    notice.set("");
    try {
      await props.onSend(text, targetSlug() ? "auto" : routeMode(), targetSlug());
      if (!disposed) {
        props.setDraft("");
        watcher.start(false);
      }
    } catch (reason) {
      if (!disposed) notice.set(reason instanceof Error ? reason.message : "发送失败，请重试。");
    } finally {
      if (!disposed) sending.set(false);
    }
  }

  async function runControl(req: GroupControlRequest, successText = "") {
    if (!props.writable || memberBusy()) return;
    memberBusy.set(true);
    notice.set("");
    try {
      await props.onControl(req);
      if (disposed) return;
      if (req.action === "delete") {
        props.onDeleted();
        return;
      }
      if (successText) notice.set(successText);
      watcher.start(false);
    } catch (reason) {
      if (!disposed) notice.set(reason instanceof Error ? reason.message : "操作失败，请刷新确认。");
    } finally {
      if (!disposed) memberBusy.set(false);
    }
  }

  async function openMembers() {
    showMembers.set(true);
    confirmingDelete.set(false);
    renameText.set(detail()?.name ?? "");
    if (props.writable && availableProviders().length === 0 && !loadingProviders()) {
      loadingProviders.set(true);
      try {
        availableProviders.set(await props.providers());
      } catch {
        // Optional when only managing existing members.
      } finally {
        if (!disposed) loadingProviders.set(false);
      }
    }
  }

  async function copyGroupId() {
    const id = detail()?.id;
    if (!id) return;
    try {
      await Clipboard.writeText(id);
      if (!disposed) copyFeedback.set("已复制");
    } catch {
      if (!disposed) copyFeedback.set("复制失败");
    }
    setTimeout(() => { if (!disposed) copyFeedback.set(""); }, 1800);
  }

  const hostMember = () => detail()?.members.find((m) => m.host);
  const subtitle = () => {
    const current = detail();
    if (!current) return "协作群聊";
    return current.host
      ? `${current.members.length} 位成员 · 主持：${hostMember()?.name ?? ""}`
      : `${current.members.length} 位成员`;
  };

  return (
    <Screen title="协作群聊" avoidKeyboard>
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 58, gap: 6, paddingHorizontal: 8, paddingVertical: 6 }}>
          <Action label="返回会话列表" icon="back" iconOnly onPress={props.onBack} />
          {detail() ? <GroupAvatarStack members={detail()!.members} size={30} /> : null}
          <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
            <Text role="header" style={{ ...type.heading, fontSize: 16, lineHeight: 22, numberOfLines: 1 }}>
              {detail()?.name || "协作群聊"}
            </Text>
            <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
              <Text style={{ ...type.small, flexShrink: 1, numberOfLines: 1 }}>{subtitle()}</Text>
              {detail() ? <Status value={detail()!.status} /> : null}
            </View>
          </View>
          {props.writable && busy() ? (
            <Action label="停止当前轮" icon="stop" iconOnly danger disabled={memberBusy()}
              onPress={() => { void runControl({ action: "stop" }, "已请求停止本轮讨论。"); }} />
          ) : null}
          <Action label="群成员与设置" icon="users" iconOnly onPress={() => { void openMembers(); }} />
          <Action label={refreshing() ? "正在刷新" : "刷新群聊"} icon="refresh" iconOnly disabled={refreshing()}
            onPress={() => watcher.start()} />
        </View>
      </View>

      {error() ? (
        <View style={{ ...layout.column, paddingTop: 10 }}>
          <Notice message={`加载失败 · ${error()}`} />
        </View>
      ) : null}
      {notice() ? (
        <View style={{ ...layout.column, paddingTop: 8 }}>
          <Notice message={notice()} />
        </View>
      ) : null}

      <View style={layout.flex}>
        <List
          ref={(ref) => { list = ref; }}
          each={detail()?.rounds ?? []}
          keyExtractor={(round) => round.id}
          initialScrollAtEnd
          estimatedItemSize={150}
          maintainVisibleContentPosition={{ autoscrollToBottomThreshold: 56 }}
          style={layout.flex}
          contentStyle={{ paddingTop: 8, paddingBottom: 12 }}
          keyboardDismissMode="interactive"
          keyboardShouldPersistTaps="handled"
          scrollEventThrottle={100}
          onScroll={(event) => {
            const atBottom = event.offset.y + event.size.height >= event.contentSize.height - 56;
            following.set(atBottom);
            if (atBottom) hasNew.set(false);
          }}
          empty={() => (
            <View style={{ ...layout.column, alignItems: "center", paddingVertical: 40, gap: 8 }}>
              <Icon name="users" size={28} tint={color.info} />
              <Text style={type.heading}>{detail() ? "还没有讨论记录" : error() ? "暂时无法加载群聊" : "正在加载群聊…"}</Text>
              {detail() ? <Text style={{ ...type.muted, textAlign: "center" }}>点下方快捷标签 @全体 或 @讨论，发起多智能体协作。</Text> : null}
            </View>
          )}
        >
          {(round) => (
            <GroupRoundBlock
              round={round()}
              members={detail()?.members ?? []}
              writable={props.writable}
              onOpenOnDesktop={(slug) => { void runControl({ action: "open-member", member: slug }, "已在电脑端打开该成员会话。"); }}
            />
          )}
        </List>
        {(detail()?.rounds.length ?? 0) > 0 && !following() ? (
          <Action
            label={hasNew() ? "有新回复" : "最新讨论"}
            icon="latest"
            onPress={() => list?.scrollToEnd({ animated: true })}
            style={{ position: "absolute", bottom: 8, alignSelf: "center", ...layout.glass }}
          />
        ) : null}
      </View>

      {showMembers() && detail() ? (
        <View style={{
          ...layout.dock,
          backgroundColor: color.floating,
          borderTopWidth: 1,
          borderColor: color.accentEdge,
          boxShadow: `0 -6px 20px ${color.shadow}`,
          maxHeight: 380,
        }}>
          <View style={{
            ...layout.column,
            gap: 10,
            paddingTop: 12,
            paddingBottom: 12 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom),
          }}>
            <View style={{ ...layout.row, justifyContent: "space-between", gap: 8 }}>
              <Text style={type.heading}>群成员与设置</Text>
              <Action label="关闭群设置" icon="close" iconOnly onPress={() => showMembers.set(false)} />
            </View>
            <Scroll style={{ maxHeight: 280 }} contentStyle={{ gap: 10, paddingBottom: 4 }}>
              <View style={{ gap: 6 }}>
                {detail()!.members.map((member) => {
                  const st = memberStateText(member.state);
                  return (
                    <View style={{
                      ...layout.row, gap: 8, padding: 10, borderRadius: 11,
                      backgroundColor: color.inset, borderWidth: 1, borderColor: color.line,
                    }}>
                      <AgentBadge agent={member.agent} botAvatar={member.botAvatar} size={30} />
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <View style={{ ...layout.row, gap: 5 }}>
                          <Text style={{ ...type.label, fontSize: 14, numberOfLines: 1 }}>{member.name}</Text>
                          {member.host ? <Text style={{ ...type.small, color: color.warning, fontWeight: 650 }}>主持</Text> : null}
                        </View>
                        <Text style={{ ...type.small, color: st.fg }}>{`${agentName(member.agent)} · ${st.label}`}</Text>
                      </View>
                      {props.writable ? (
                        <View style={{ ...layout.row, gap: 4 }}>
                          <Action
                            label={member.host ? "取消主持" : "设为主持"}
                            disabled={memberBusy()}
                            onPress={() => {
                              void runControl(member.host ? { action: "host", clear: true } : { action: "host", member: member.slug });
                            }}
                            style={{ minHeight: 32, paddingHorizontal: 8, backgroundColor: color.neutral }}
                          />
                          {detail()!.members.length > 1 ? (
                            <Action
                              label={`移除 ${member.name}`}
                              icon="close"
                              iconOnly
                              danger
                              disabled={memberBusy() || member.state !== "idle"}
                              onPress={() => { void runControl({ action: "remove-member", member: member.slug }); }}
                              style={{ minWidth: 32, minHeight: 32 }}
                            />
                          ) : null}
                        </View>
                      ) : null}
                    </View>
                  );
                })}
              </View>

              {props.writable && (availableProviders().length > 0 || props.bots.length > 0) ? (
                <View style={{ gap: 6 }}>
                  <Text style={type.label}>添加成员</Text>
                  <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
                    {availableProviders().map((provider) => (
                      <Action
                        label={`+ ${provider.name}`}
                        disabled={memberBusy()}
                        onPress={() => { void runControl({ action: "add-member", agent: provider.agent }, `已添加 ${provider.name}`); }}
                        style={{ minHeight: 34, paddingHorizontal: 10, backgroundColor: color.accentWash, borderWidth: 1, borderColor: color.accentEdge }}
                      />
                    ))}
                    {props.bots.map((bot) => (
                      <Action
                        label={`+ ${bot.name}`}
                        disabled={memberBusy()}
                        onPress={() => { void runControl({ action: "add-member", botId: bot.id }, `已添加 Bot「${bot.name}」`); }}
                        style={{ minHeight: 34, paddingHorizontal: 10, backgroundColor: color.infoWash, borderWidth: 1, borderColor: color.infoEdge }}
                      />
                    ))}
                  </View>
                </View>
              ) : null}

              {props.writable ? (
                <View style={{ gap: 6 }}>
                  <Text style={type.label}>重命名群聊</Text>
                  <View style={{ ...layout.row, gap: 8 }}>
                    <Input
                      accessibilityLabel="群聊名称"
                      value={renameText()}
                      onChange={({ value }) => renameText.set(value)}
                      style={{ ...field, flex: 1, minHeight: 40, paddingVertical: 8 }}
                    />
                    <Action
                      label="保存"
                      primary
                      disabled={memberBusy() || !renameText().trim() || renameText().trim() === detail()!.name}
                      onPress={() => { void runControl({ action: "rename", name: renameText().trim() }, "群聊已重命名"); }}
                      style={{ minHeight: 40, paddingHorizontal: 14 }}
                    />
                  </View>
                </View>
              ) : null}

              <View style={{ ...layout.row, justifyContent: "space-between", gap: 8, paddingTop: 4 }}>
                <Action
                  label={copyFeedback() || "复制群聊 ID"}
                  icon={copyFeedback() === "已复制" ? "check" : "copy"}
                  onPress={() => { void copyGroupId(); }}
                  style={{ minHeight: 36, paddingHorizontal: 12, backgroundColor: color.neutral }}
                />
                {props.writable ? (
                  confirmingDelete() ? (
                    <View style={{ ...layout.row, gap: 6 }}>
                      <Action label="取消" onPress={() => confirmingDelete.set(false)} style={{ minHeight: 36, paddingHorizontal: 10 }} />
                      <Action
                        label="确认删除"
                        danger
                        disabled={memberBusy()}
                        onPress={() => { void runControl({ action: "delete" }); }}
                        style={{ minHeight: 36, paddingHorizontal: 12, backgroundColor: color.dangerWash }}
                      />
                    </View>
                  ) : (
                    <Action
                      label="删除群聊"
                      danger
                      disabled={memberBusy() || busy()}
                      onPress={() => confirmingDelete.set(true)}
                      style={{ minHeight: 36, paddingHorizontal: 12, backgroundColor: color.neutral }}
                    />
                  )
                ) : null}
              </View>
            </Scroll>
          </View>
        </View>
      ) : props.writable && props.online ? (
        <View style={layout.dock}>
          <View style={{ ...layout.column, gap: 6, paddingTop: 4, paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom) }}>
            <Scroll horizontal scrollbar={false} keyboardShouldPersistTaps="handled"
              contentStyle={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
              {([
                ["auto", "自动"],
                ["all", "@全体"],
                ["discuss", "@讨论"],
              ] as const).map(([mode, label]) => {
                const selected = () => !targetSlug() && routeMode() === mode;
                return (
                  <Button
                    accessibilityLabel={label}
                    selected={selected()}
                    onPress={() => {
                      targetSlug.set(undefined);
                      routeMode.set(mode);
                    }}
                    style={{
                      minHeight: 30, paddingHorizontal: 11, borderRadius: 999, borderWidth: 1,
                      borderColor: selected() ? color.accentEdge : color.line,
                      backgroundColor: selected() ? color.accentWash : color.panel,
                    }}
                    activeStyle={{ backgroundColor: color.accentWash }}
                  >
                    <Text style={{
                      ...type.small, fontSize: 12, fontWeight: selected() ? 650 : 500,
                      color: selected() ? color.accent : color.secondary,
                    }}>{label}</Text>
                  </Button>
                );
              })}
              {(detail()?.members ?? []).map((member) => {
                const selected = () => targetSlug() === member.slug;
                return (
                  <Button
                    accessibilityLabel={`@${member.name}`}
                    selected={selected()}
                    onPress={() => targetSlug.set(selected() ? undefined : member.slug)}
                    style={{
                      ...layout.row, gap: 4, minHeight: 30, paddingHorizontal: 10, borderRadius: 999, borderWidth: 1,
                      borderColor: selected() ? color.infoEdge : color.line,
                      backgroundColor: selected() ? color.infoWash : color.panel,
                    }}
                    activeStyle={{ backgroundColor: color.infoWash }}
                  >
                    <Text style={{
                      ...type.small, fontSize: 12, fontWeight: selected() ? 650 : 500,
                      color: selected() ? color.info : color.secondary,
                    }}>{`@${member.name}`}</Text>
                  </Button>
                );
              })}
            </Scroll>
            <View style={{
              ...layout.glass, ...layout.row, alignItems: "flex-end", gap: 8,
              paddingLeft: 14, paddingRight: 6, paddingVertical: 6,
            }} focusWithinStyle={layout.focus}>
              <Input
                testID="group-message-input"
                accessibilityLabel="群聊消息"
                value={props.draft()}
                onChange={({ value }) => props.setDraft(value)}
                onSubmit={() => { void submit(); }}
                multiline
                submitBehavior={platform.desktop ? "submit" : "newline"}
                placeholder={
                  targetSlug()
                    ? `发给 @${detail()?.members.find((m) => m.slug === targetSlug())?.name ?? "成员"}…`
                    : routeMode() === "all"
                      ? "广播给全体成员…"
                      : routeMode() === "discuss"
                        ? "输入议题，成员将轮流讨论…"
                        : "输入消息…"
                }
                style={{
                  ...field, flex: 1, minWidth: 0, minHeight: 42,
                  borderWidth: 0, borderRadius: 0, backgroundColor: "transparent",
                  paddingHorizontal: 0, paddingVertical: 9,
                }}
              />
              <Action
                label={sending() ? "正在发送…" : "发送群消息"}
                icon="enter"
                iconOnly
                primary
                disabled={sending() || !props.draft().trim()}
                busy={sending()}
                onPress={() => { void submit(); }}
                style={{ width: 46, minHeight: 42, borderRadius: 11 }}
              />
            </View>
          </View>
        </View>
      ) : (
        <View style={{ ...layout.column, paddingVertical: 12, paddingBottom: 12 + safeArea().bottom }}>
          <Text style={{ ...type.muted, textAlign: "center" }}>{props.online ? "当前设备仅有查看权限" : "离线 · 只读缓存"}</Text>
        </View>
      )}
    </Screen>
  );
}
