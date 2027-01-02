import { signal, Text, untracked, View } from "nsh";
import { Button } from "nsh/base";
import type { ExtensionSelection, ExtensionsCatalog, SessionExtensionsState } from "./api";
import { SegmentedControl } from "./avatars";
import { Action, Icon, Notice } from "./screens";
import { color, layout, type } from "./styles";

type PickerTab = "skills" | "mcp" | "tools";

function unique(values: string[]) {
  return [...new Set(values)];
}

export function ExtensionSummaryChips(props: {
  selection: ExtensionSelection;
  followBot?: boolean;
}) {
  const count = () => props.selection.skills.length + props.selection.mcpServers.length + props.selection.tools.length;
  return (
    <View>
      {props.followBot && count() === 0 ? (
        <Text style={type.small}>跟随 Bot 默认（未挂载扩展）</Text>
      ) : count() === 0 ? (
        <Text style={type.small}>未挂载任何技能、MCP 或工具组</Text>
      ) : (
        <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
          {props.selection.skills.map((name) => (
            <View style={{
              paddingHorizontal: 8, paddingVertical: 3, borderRadius: 7,
              backgroundColor: color.accentWash, borderWidth: 1, borderColor: color.accentEdge,
            }}>
              <Text style={{ ...type.small, fontSize: 12, color: color.accent, fontWeight: 500 }}>{`技能 · ${name}`}</Text>
            </View>
          ))}
          {props.selection.mcpServers.map((name) => (
            <View style={{
              paddingHorizontal: 8, paddingVertical: 3, borderRadius: 7,
              backgroundColor: color.infoWash, borderWidth: 1, borderColor: color.infoEdge,
            }}>
              <Text style={{ ...type.small, fontSize: 12, color: color.info, fontWeight: 500 }}>{`MCP · ${name}`}</Text>
            </View>
          ))}
          {props.selection.tools.map((name) => (
            <View style={{
              paddingHorizontal: 8, paddingVertical: 3, borderRadius: 7,
              backgroundColor: color.neutral, borderWidth: 1, borderColor: color.line,
            }}>
              <Text style={{ ...type.small, fontSize: 12, color: color.body }}>{`工具 · ${name}`}</Text>
            </View>
          ))}
        </View>
      )}
    </View>
  );
}

export function ExtensionPickerCard(props: {
  title?: string;
  current: ExtensionSelection;
  hasBot?: boolean;
  custom?: boolean;
  writable: boolean;
  disabled?: boolean;
  loadCatalog: () => Promise<ExtensionsCatalog>;
  onApply?: (selection: ExtensionSelection) => Promise<void>;
  onReset?: () => Promise<void>;
  onDraftChange?: (selection: ExtensionSelection) => void;
}) {
  const expanded = signal(false);
  const tab = signal<PickerTab>("skills");
  const catalog = signal<ExtensionsCatalog | null>(null);
  const loading = signal(false);
  const saving = signal(false);
  const error = signal("");
  const notice = signal("");
  const draft = signal<ExtensionSelection>(untracked(() => ({
    skills: [...props.current.skills],
    mcpServers: [...props.current.mcpServers],
    tools: [...props.current.tools],
  })));

  function syncDraft() {
    draft.set({
      skills: [...props.current.skills],
      mcpServers: [...props.current.mcpServers],
      tools: [...props.current.tools],
    });
  }

  async function toggleOpen() {
    if (expanded()) {
      expanded.set(false);
      error.set("");
      return;
    }
    syncDraft();
    notice.set("");
    error.set("");
    expanded.set(true);
    if (!catalog()) {
      loading.set(true);
      try {
        catalog.set(await props.loadCatalog());
      } catch (reason) {
        error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法读取扩展目录。");
      } finally {
        loading.set(false);
      }
    }
  }

  function updateDraft(next: ExtensionSelection) {
    draft.set(next);
    props.onDraftChange?.(next);
  }

  function toggleSkill(key: string, requiredTools: string[]) {
    const cur = draft();
    const exists = cur.skills.includes(key);
    const skills = exists ? cur.skills.filter((s) => s !== key) : [...cur.skills, key];
    const tools = exists ? cur.tools : unique([...cur.tools, ...requiredTools]);
    updateDraft({ ...cur, skills, tools });
  }

  function toggleMcp(key: string) {
    const cur = draft();
    const mcpServers = cur.mcpServers.includes(key)
      ? cur.mcpServers.filter((s) => s !== key)
      : [...cur.mcpServers, key];
    updateDraft({ ...cur, mcpServers });
  }

  function toggleTool(key: string) {
    const cur = draft();
    const tools = cur.tools.includes(key)
      ? cur.tools.filter((s) => s !== key)
      : [...cur.tools, key];
    updateDraft({ ...cur, tools });
  }

  async function apply() {
    if (!props.onApply || saving() || props.disabled) return;
    saving.set(true);
    error.set("");
    notice.set("");
    try {
      await props.onApply(draft());
      notice.set("已保存，将在下一条消息生效。");
      expanded.set(false);
    } catch (reason) {
      error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法应用扩展设置。");
    } finally {
      saving.set(false);
    }
  }

  async function reset() {
    if (!props.onReset || saving() || props.disabled) return;
    saving.set(true);
    error.set("");
    notice.set("");
    try {
      await props.onReset();
      notice.set(props.hasBot ? "已恢复跟随 Bot 默认。" : "已重置扩展设置。");
      expanded.set(false);
    } catch (reason) {
      error.set(reason instanceof Error && reason.message.trim() ? reason.message : "无法重置扩展设置。");
    } finally {
      saving.set(false);
    }
  }

  const tabs = () => {
    const list: { value: PickerTab; label: string; badge?: number }[] = [
      { value: "skills", label: "技能", badge: draft().skills.length },
    ];
    if ((catalog()?.mcpServers.length ?? 0) > 0) {
      list.push({ value: "mcp", label: "MCP", badge: draft().mcpServers.length });
    }
    list.push({ value: "tools", label: "工具", badge: draft().tools.length });
    return list;
  };

  const totalCount = () => {
    const cur = props.onDraftChange ? draft() : props.current;
    return cur.skills.length + cur.mcpServers.length + cur.tools.length;
  };

  return (
    <View style={{ ...layout.card, padding: 14, gap: 10 }}>
      <View style={{ ...layout.row, justifyContent: "space-between", gap: 8 }}>
        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
          <View style={{ ...layout.row, gap: 6 }}>
            <Text style={type.label}>{props.title ?? "扩展能力"}</Text>
            {totalCount() > 0 ? (
              <View style={{
                paddingHorizontal: 6, paddingVertical: 1, borderRadius: 7,
                backgroundColor: color.accentWash,
              }}>
                <Text style={{ ...type.small, fontSize: 11, color: color.accent, fontWeight: 650 }}>{String(totalCount())}</Text>
              </View>
            ) : null}
            {props.hasBot && !props.custom ? (
              <Text style={type.small}>跟随 Bot</Text>
            ) : null}
          </View>
          <Text style={type.small}>技能 · MCP 服务 · 内置工具组</Text>
        </View>
        {props.writable ? (
          <Action
            label={expanded() ? "收起" : "调整扩展"}
            disabled={props.disabled || saving()}
            onPress={() => { void toggleOpen(); }}
            style={{ minHeight: 36, paddingHorizontal: 12, backgroundColor: color.neutral }}
          />
        ) : null}
      </View>

      {!expanded() ? (
        <ExtensionSummaryChips
          selection={props.onDraftChange ? draft() : props.current}
          followBot={props.hasBot && !props.custom}
        />
      ) : null}

      {notice() ? (
        <Text accessibilityLiveRegion="polite" style={{ ...type.small, color: color.success, fontWeight: 500 }}>
          {notice()}
        </Text>
      ) : null}

      {expanded() ? (
        <View style={{ gap: 10, paddingTop: 4, borderTopWidth: 1, borderColor: color.line }}>
          {error() ? <Notice message={error()} /> : null}
          {loading() ? (
            <Text style={type.muted}>正在读取可用扩展…</Text>
          ) : catalog() ? (
            <View style={{ gap: 10 }}>
              <SegmentedControl
                options={tabs()}
                value={tabs().some((t) => t.value === tab()) ? tab() : "skills"}
                onChange={(next) => tab.set(next)}
                disabled={saving()}
              />
              {tab() === "skills" ? (
                <View style={{ gap: 6 }}>
                  {catalog()!.skills.length === 0 ? (
                    <Text style={type.muted}>暂无可用技能</Text>
                  ) : catalog()!.skills.map((skill) => {
                    const checked = () => draft().skills.includes(skill.key);
                    const locked = () => saving() || (skill.disabled && !checked());
                    return (
                      <Button
                        accessibilityLabel={skill.name}
                        selected={checked()}
                        disabled={locked()}
                        onPress={() => toggleSkill(skill.key, skill.requiredTools)}
                        style={{
                          ...layout.row, alignItems: "flex-start", gap: 10,
                          minHeight: 48, paddingHorizontal: 10, paddingVertical: 8,
                          borderRadius: 10, borderWidth: 1,
                          borderColor: checked() ? color.accentEdge : color.line,
                          backgroundColor: checked() ? color.accentWash : color.inset,
                        }}
                        activeStyle={{ backgroundColor: color.accentWash }}
                      >
                        <View style={{
                          ...layout.center, width: 18, height: 18, marginTop: 2, borderRadius: 5, flexShrink: 0,
                          borderWidth: 1.5, borderColor: checked() ? color.accent : color.secondary,
                          backgroundColor: checked() ? color.accent : "transparent",
                        }}>
                          {checked() ? <Icon name="check" size={12} tint={color.onAccent} /> : null}
                        </View>
                        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                          <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
                            <Text style={{ ...type.label, fontSize: 14 }}>{skill.name}</Text>
                            {skill.requiredTools.length > 0 ? (
                              <Text style={{ ...type.small, fontSize: 11, color: color.accent }}>
                                {`联动 ${skill.requiredTools.join("/")}`}
                              </Text>
                            ) : null}
                            {skill.disabled ? <Text style={{ ...type.small, color: color.warning }}>已停用</Text> : null}
                          </View>
                          {skill.description ? <Text style={{ ...type.small, numberOfLines: 2 }}>{skill.description}</Text> : null}
                        </View>
                      </Button>
                    );
                  })}
                </View>
              ) : tab() === "mcp" ? (
                <View style={{ gap: 6 }}>
                  {catalog()!.mcpServers.map((server) => {
                    const checked = () => draft().mcpServers.includes(server.key);
                    const locked = () => saving() || (!server.enabled && !checked());
                    return (
                      <Button
                        accessibilityLabel={server.key}
                        selected={checked()}
                        disabled={locked()}
                        onPress={() => toggleMcp(server.key)}
                        style={{
                          ...layout.row, alignItems: "flex-start", gap: 10,
                          minHeight: 46, paddingHorizontal: 10, paddingVertical: 8,
                          borderRadius: 10, borderWidth: 1,
                          borderColor: checked() ? color.infoEdge : color.line,
                          backgroundColor: checked() ? color.infoWash : color.inset,
                        }}
                        activeStyle={{ backgroundColor: color.infoWash }}
                      >
                        <View style={{
                          ...layout.center, width: 18, height: 18, marginTop: 2, borderRadius: 5, flexShrink: 0,
                          borderWidth: 1.5, borderColor: checked() ? color.info : color.secondary,
                          backgroundColor: checked() ? color.info : "transparent",
                        }}>
                          {checked() ? <Icon name="check" size={12} tint={color.onAccent} /> : null}
                        </View>
                        <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                          <View style={{ ...layout.row, gap: 6 }}>
                            <Text style={{ ...type.label, fontSize: 14 }}>{server.key}</Text>
                            <Text style={type.small}>{server.kind.toUpperCase()}</Text>
                            {!server.enabled ? <Text style={{ ...type.small, color: color.warning }}>已停用</Text> : null}
                          </View>
                          <Text style={{ ...type.small, numberOfLines: 1 }}>{server.endpoint}</Text>
                        </View>
                      </Button>
                    );
                  })}
                </View>
              ) : (
                <View style={{ ...layout.row, flexWrap: "wrap", gap: 8 }}>
                  {catalog()!.tools.map((tool) => {
                    const checked = () => draft().tools.includes(tool.key);
                    return (
                      <Button
                        accessibilityLabel={tool.name}
                        selected={checked()}
                        disabled={saving()}
                        onPress={() => toggleTool(tool.key)}
                        style={{
                          ...layout.row, gap: 6, minHeight: 38, paddingHorizontal: 12, borderRadius: 10,
                          borderWidth: 1,
                          borderColor: checked() ? color.accentEdge : color.line,
                          backgroundColor: checked() ? color.accentWash : color.inset,
                        }}
                        activeStyle={{ backgroundColor: color.accentWash }}
                      >
                        {checked() ? <Icon name="check" size={13} tint={color.accent} /> : null}
                        <Text style={{
                          ...type.label, fontSize: 13,
                          color: checked() ? color.accent : color.body,
                        }}>{tool.name}</Text>
                      </Button>
                    );
                  })}
                </View>
              )}
              {props.onApply ? (
                <View style={{ ...layout.row, justifyContent: "space-between", gap: 8, paddingTop: 4 }}>
                  {props.onReset && (props.custom || props.hasBot) ? (
                    <Action
                      label={props.hasBot ? "跟随 Bot" : "恢复默认"}
                      disabled={saving()}
                      onPress={() => { void reset(); }}
                      style={{ minHeight: 38, paddingHorizontal: 12, backgroundColor: color.neutral }}
                    />
                  ) : <View />}
                  <Action
                    label={saving() ? "正在应用…" : "应用扩展"}
                    primary
                    disabled={saving()}
                    busy={saving()}
                    onPress={() => { void apply(); }}
                    style={{ minHeight: 38, paddingHorizontal: 16 }}
                  />
                </View>
              ) : null}
            </View>
          ) : null}
        </View>
      ) : null}
    </View>
  );
}

export function emptyExtensions(): SessionExtensionsState {
  return { custom: false, hasBot: false, skills: [], mcpServers: [], tools: [] };
}
