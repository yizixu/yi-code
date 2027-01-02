import { cleanup, Clipboard, safeArea, Scroll, signal, Text, View } from "nsh";
import { Button } from "nsh/base";
import type { FlowchartSnapshot, FlowNode, FlowPage } from "./api";
import { SegmentedControl } from "./avatars";
import { Action, Icon, Notice, Screen } from "./screens";
import { color, layout, type } from "./styles";

type ViewTab = "nodes" | "diff" | "mermaid";

function nodeKindMeta(kind: FlowNode["kind"]): { label: string; fg: string; bg: string; edge: string; radius: number } {
  switch (kind) {
    case "terminal":
      return { label: "起止", fg: color.success, bg: color.successWash, edge: color.successEdge, radius: 18 };
    case "decision":
      return { label: "判断", fg: color.warning, bg: color.warningWash, edge: color.warningEdge, radius: 12 };
    default:
      return { label: "步骤", fg: color.accent, bg: color.accentWash, edge: color.accentEdge, radius: 12 };
  }
}

export function FlowchartScreen(props: {
  workspaceName: string;
  writable: boolean;
  load: () => Promise<FlowchartSnapshot>;
  onStartAi: (name: string, prompt: string) => Promise<void>;
  onBack: () => void;
}) {
  const snapshot = signal<FlowchartSnapshot | null>(null);
  const loading = signal(false);
  const startingAi = signal(false);
  const error = signal("");
  const activeIndex = signal(0);
  const viewTab = signal<ViewTab>("nodes");
  const highlightedId = signal("");
  const copyFeedback = signal("");
  let disposed = false;
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  cleanup(() => {
    disposed = true;
    clearTimeout(copyTimer);
  });

  async function refresh() {
    if (loading()) return;
    loading.set(true);
    error.set("");
    try {
      const next = await props.load();
      if (disposed) return;
      snapshot.set(next);
      const defaultIdx = Math.max(0, next.pages.findIndex((p) => p.active));
      activeIndex.set(defaultIdx);
      if (viewTab() === "diff" && !next.pages[defaultIdx]?.diff) viewTab.set("nodes");
    } catch (reason) {
      if (!disposed) error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法读取系统流程图。");
    } finally {
      if (!disposed) loading.set(false);
    }
  }
  void refresh();

  const currentPage = (): FlowPage | undefined => {
    const pages = snapshot()?.pages ?? [];
    return pages[Math.min(activeIndex(), Math.max(0, pages.length - 1))];
  };

  async function startAi(name: string, prompt: string) {
    if (!props.writable || startingAi()) return;
    startingAi.set(true);
    error.set("");
    try {
      await props.onStartAi(name, prompt);
    } catch (reason) {
      if (!disposed) error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法发起 AI 会话。");
    } finally {
      if (!disposed) startingAi.set(false);
    }
  }

  async function copyMermaid() {
    const text = currentPage()?.mermaid;
    if (!text) return;
    try {
      await Clipboard.writeText(text);
      if (!disposed) copyFeedback.set("已复制源码");
    } catch {
      if (!disposed) copyFeedback.set("复制失败");
    }
    clearTimeout(copyTimer);
    copyTimer = setTimeout(() => { if (!disposed) copyFeedback.set(""); }, 1800);
  }

  return (
    <Screen title="系统流程图">
      <View style={layout.header}>
        <View style={{ ...layout.column, ...layout.row, minHeight: 58, gap: 6, paddingHorizontal: 8 }}>
          <Action label="返回工作区" icon="back" iconOnly onPress={props.onBack} />
          <View style={{ flex: 1, minWidth: 0 }}>
            <Text role="header" style={type.heading}>系统流程图</Text>
            <Text style={{ ...type.small, numberOfLines: 1 }}>{props.workspaceName}</Text>
          </View>
          {currentPage() ? (
            <Action
              label={copyFeedback() || "复制源码"}
              icon={copyFeedback() === "已复制源码" ? "check" : "copy"}
              iconOnly
              onPress={() => { void copyMermaid(); }}
            />
          ) : null}
          <Action label="刷新流程图" icon="refresh" iconOnly disabled={loading()} busy={loading()}
            onPress={() => { void refresh(); }} />
        </View>
        {(snapshot()?.pages.length ?? 0) > 1 ? (
          <View style={{ ...layout.column, paddingBottom: 8 }}>
            <Scroll horizontal scrollbar={false} contentStyle={{ flexDirection: "row", gap: 6 }}>
              {snapshot()!.pages.map((page, index) => {
                const selected = () => index === activeIndex();
                return (
                  <Button
                    accessibilityLabel={page.name}
                    selected={selected()}
                    onPress={() => {
                      activeIndex.set(index);
                      highlightedId.set("");
                    }}
                    style={{
                      ...layout.row, gap: 5, minHeight: 34, paddingHorizontal: 12, borderRadius: 9,
                      borderWidth: 1,
                      borderColor: selected() ? color.accentEdge : color.line,
                      backgroundColor: selected() ? color.accentWash : color.panel,
                    }}
                    activeStyle={{ backgroundColor: color.accentWash }}
                  >
                    <Text style={{
                      ...type.small, fontSize: 13, fontWeight: selected() ? 650 : 500,
                      color: selected() ? color.accent : color.secondary,
                    }}>{page.name}</Text>
                    {page.hasChanges ? (
                      <View style={{ width: 6, height: 6, borderRadius: 3, backgroundColor: color.warning }} />
                    ) : null}
                  </Button>
                );
              })}
            </Scroll>
          </View>
        ) : null}
      </View>

      <Scroll style={layout.flex} contentStyle={{ paddingTop: 14, paddingBottom: 18 + safeArea().bottom }}>
        <View style={{ ...layout.column, gap: 12 }}>
          {error() ? <Notice message={error()} /> : null}
          {!snapshot() && loading() ? (
            <Text style={{ ...type.muted, textAlign: "center", paddingVertical: 32 }}>正在读取流程图…</Text>
          ) : snapshot() && (!snapshot()!.exists || snapshot()!.pages.length === 0) ? (
            <View style={{ ...layout.card, padding: 20, gap: 12, alignItems: "center" }}>
              <Icon name="flow" size={28} tint={color.accent} />
              <Text style={type.heading}>暂无系统流程图</Text>
              <Text style={{ ...type.muted, textAlign: "center" }}>
                可以在电脑端右键编辑流程图，或在手机上一键发起会话让 AI 只读扫描当前工作区并生成系统总览。
              </Text>
              {props.writable ? (
                <Action
                  label={startingAi() ? "正在创建会话…" : "让 AI 扫描生成流程图"}
                  icon="sparkles"
                  primary
                  disabled={startingAi()}
                  busy={startingAi()}
                  onPress={() => { void startAi("生成系统流程图", snapshot()!.generatePrompt); }}
                />
              ) : null}
            </View>
          ) : currentPage() ? (
            <View style={{ gap: 12 }}>
              <View style={{ ...layout.glass, padding: 14, gap: 8 }}>
                <View style={{ ...layout.row, justifyContent: "space-between", gap: 8 }}>
                  <Text style={{ ...type.heading, fontSize: 16, flex: 1, minWidth: 0, numberOfLines: 1 }}>
                    {currentPage()!.name}
                  </Text>
                  {currentPage()!.hasChanges ? (
                    <View style={{
                      paddingHorizontal: 7, paddingVertical: 2, borderRadius: 7,
                      backgroundColor: color.warningWash, borderWidth: 1, borderColor: color.warningEdge,
                    }}>
                      <Text style={{ ...type.small, fontSize: 11, color: color.warning, fontWeight: 600 }}>
                        {`变更 +${currentPage()!.addedCount} / -${currentPage()!.removedCount} / ~${currentPage()!.modifiedCount}`}
                      </Text>
                    </View>
                  ) : null}
                </View>
                {currentPage()!.source ? (
                  <Text style={type.small}>{`源码线索：${currentPage()!.source}`}</Text>
                ) : null}
                <SegmentedControl
                  options={currentPage()!.diff
                    ? ([
                      { value: "nodes", label: "流程节点" },
                      { value: "diff", label: "变更 Diff" },
                      { value: "mermaid", label: "Mermaid" },
                    ] as const)
                    : ([
                      { value: "nodes", label: "流程节点" },
                      { value: "mermaid", label: "Mermaid" },
                    ] as const)}
                  value={viewTab() === "diff" && !currentPage()!.diff ? "nodes" : viewTab()}
                  onChange={(next) => viewTab.set(next)}
                />
              </View>

              {viewTab() === "nodes" ? (
                <View style={{ gap: 8 }}>
                  {currentPage()!.nodes.map((node) => {
                    const meta = nodeKindMeta(node.kind);
                    const highlighted = () => highlightedId() === node.id;
                    return (
                      <View style={{
                        backgroundColor: highlighted() ? meta.bg : color.panel,
                        borderRadius: meta.radius,
                        borderWidth: highlighted() ? 1.5 : 1,
                        borderColor: highlighted() ? meta.fg : meta.edge,
                        padding: 12,
                        gap: 8,
                      }}>
                        <View style={{ ...layout.row, gap: 8 }}>
                          <View style={{
                            paddingHorizontal: 7, paddingVertical: 2, borderRadius: 6,
                            backgroundColor: meta.bg,
                          }}>
                            <Text style={{ ...type.small, fontSize: 11, color: meta.fg, fontWeight: 650 }}>{meta.label}</Text>
                          </View>
                          <Text style={{ ...type.small, fontWeight: 600 }}>{node.id}</Text>
                        </View>
                        <Text style={{ ...type.body, color: color.ink, fontWeight: 500 }}>{node.label}</Text>
                        {node.branches.length > 0 ? (
                          <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
                            {node.branches.map((branch) => {
                              const target = currentPage()!.nodes.find((n) => n.id === branch.to);
                              return (
                                <Button
                                  accessibilityLabel={`跳转到 ${branch.to}`}
                                  onPress={() => highlightedId.set(branch.to)}
                                  style={{
                                    ...layout.row, gap: 4, minHeight: 28, paddingHorizontal: 8, borderRadius: 7,
                                    backgroundColor: color.inset, borderWidth: 1, borderColor: color.line,
                                  }}
                                  activeStyle={{ backgroundColor: color.accentWash }}
                                >
                                  {branch.condition ? (
                                    <Text style={{ ...type.small, fontSize: 11, color: meta.fg, fontWeight: 600 }}>
                                      {`${branch.condition} →`}
                                    </Text>
                                  ) : (
                                    <Text style={{ ...type.small, fontSize: 11, color: color.secondary }}>→</Text>
                                  )}
                                  <Text style={{ ...type.small, fontSize: 11, color: color.ink, maxWidth: 160, numberOfLines: 1 }}>
                                    {target?.label || branch.to}
                                  </Text>
                                </Button>
                              );
                            })}
                          </View>
                        ) : null}
                      </View>
                    );
                  })}
                </View>
              ) : viewTab() === "diff" && currentPage()!.diff ? (
                <View selectable style={{ ...layout.card, padding: 12 }}>
                  <Text style={{ ...type.small, color: color.ink, lineHeight: 19 }}>
                    {currentPage()!.diff}
                  </Text>
                </View>
              ) : (
                <View selectable style={{ ...layout.card, padding: 12, gap: 8 }}>
                  <Text style={{ ...type.small, color: color.ink, lineHeight: 19 }}>
                    {currentPage()!.mermaid}
                  </Text>
                </View>
              )}

              {props.writable ? (
                <View style={{ ...layout.row, gap: 8, paddingTop: 4 }}>
                  <Action
                    label={startingAi() ? "正在启动…" : "AI 完善当前图"}
                    icon="sparkles"
                    disabled={startingAi()}
                    busy={startingAi()}
                    onPress={() => { void startAi(`完善流程图 · ${currentPage()!.name}`, snapshot()!.refinePrompt); }}
                    style={{ flex: 1, backgroundColor: color.accentWash, borderWidth: 1, borderColor: color.accentEdge }}
                  />
                  {snapshot()!.implementPrompt ? (
                    <Action
                      label="按变更实现"
                      primary
                      disabled={startingAi()}
                      onPress={() => { void startAi(`实现流程变更 · ${currentPage()!.name}`, snapshot()!.implementPrompt!); }}
                      style={{ flex: 1 }}
                    />
                  ) : null}
                </View>
              ) : null}
            </View>
          ) : null}
        </View>
      </Scroll>
    </Screen>
  );
}
