import { Keyboard, keyboardFrame, safeArea, Scroll, signal, Text, View, type InputRef, type Signal } from "nsh";
import { Button, Input } from "nsh/base";
import type { PendingQuestion, QuestionAnswerSubmission, QuestionAnswerValues, QuestionField } from "./api";
import { Action, Icon, Notice } from "./screens";
import { color, field as fieldStyle, layout, type } from "./styles";

type FieldSignals = {
  selected: Signal<number[]>;
  text: Signal<string>;
  error: Signal<string>;
};

function createFieldSignals(question: PendingQuestion): FieldSignals[] {
  return question.fields.map((item) => {
    switch (item.kind.type) {
      case "choice": {
        const selected: number[] = [];
        item.kind.options.forEach((option, index) => {
          if (item.kind.type === "choice" && item.kind.default.includes(option.value)) {
            selected.push(index);
          }
        });
        const otherDefault = item.kind.other?.default ?? "";
        if (item.kind.other && selected.length === 0 && otherDefault) {
          selected.push(item.kind.options.length);
        }
        return {
          selected: signal(selected),
          text: signal(otherDefault),
          error: signal(""),
        };
      }
      case "text":
        return {
          selected: signal<number[]>([]),
          text: signal(item.kind.default),
          error: signal(""),
        };
      case "integer":
      case "number":
        return {
          selected: signal<number[]>([]),
          text: signal(item.kind.default !== undefined ? String(item.kind.default) : ""),
          error: signal(""),
        };
      case "toggle":
        return {
          selected: signal<number[]>(item.kind.default !== undefined ? [item.kind.default ? 0 : 1] : []),
          text: signal(""),
          error: signal(""),
        };
    }
  });
}

function isFieldAnswered(item: QuestionField, state: FieldSignals): boolean {
  const selected = state.selected();
  const text = state.text();
  switch (item.kind.type) {
    case "choice": {
      const otherIndex = item.kind.options.length;
      if (item.kind.multiple) {
        const hasStandard = selected.some((index) => index < otherIndex);
        const hasOther = !!item.kind.other && selected.includes(otherIndex) && !!text.trim();
        return hasStandard || hasOther;
      }
      const chosen = selected[0];
      if (chosen === undefined) return false;
      if (chosen === otherIndex && item.kind.other) return !!text.trim();
      return chosen < otherIndex;
    }
    case "text":
      return text.length > 0 && (!item.kind.note || !!text.trim());
    case "integer":
    case "number":
      return !!text.trim();
    case "toggle":
      return selected.length > 0;
  }
}

function checkRange(metric: string, value: number, min?: number, max?: number): string | null {
  if (min !== undefined && value < min) return `${metric}不能小于 ${min}`;
  if (max !== undefined && value > max) return `${metric}不能大于 ${max}`;
  return null;
}

function validateField(
  item: QuestionField,
  state: FieldSignals,
): { ok: true; entries: [string, string | number | boolean | string[]][] } | { ok: false; error: string } {
  const selected = state.selected();
  const text = state.text();
  const entries: [string, string | number | boolean | string[]][] = [];
  switch (item.kind.type) {
    case "choice": {
      const { options, multiple, other, min, max } = item.kind;
      const otherIndex = options.length;
      const standardValues = options
        .filter((_, index) => selected.includes(index))
        .map((option) => option.value);
      const otherSelected = !!other && selected.includes(otherIndex);

      if (multiple) {
        if (standardValues.length > 0) entries.push([item.id, standardValues]);
      } else if (standardValues.length > 0) {
        entries.push([item.id, standardValues[0]]);
      }

      if (otherSelected && other) {
        const trimmed = text.trim();
        if (!trimmed) return { ok: false, error: "请输入自定义答案" };
        const rangeError = checkRange("字符数", [...trimmed].length, other.min, other.max);
        if (rangeError) return { ok: false, error: rangeError };
        entries.push([other.fieldId ?? item.id, text]);
      }

      const count = standardValues.length + (otherSelected ? 1 : 0);
      if (item.required && count === 0) return { ok: false, error: "请选择至少一项" };
      if (multiple && count > 0) {
        const rangeError = checkRange("选择项数", count, min, max);
        if (rangeError) return { ok: false, error: rangeError };
      }
      return { ok: true, entries };
    }
    case "text": {
      const { min, max, note } = item.kind;
      const empty = text.length === 0 || (note && !text.trim());
      if (empty) {
        if (item.required) return { ok: false, error: "请填写此项" };
        return { ok: true, entries };
      }
      const rangeError = checkRange("字符数", [...text].length, min, max);
      if (rangeError) return { ok: false, error: rangeError };
      entries.push([item.id, text]);
      return { ok: true, entries };
    }
    case "integer": {
      const trimmed = text.trim();
      if (!trimmed) {
        if (item.required) return { ok: false, error: "请输入整数" };
        return { ok: true, entries };
      }
      if (!/^-?\d+$/.test(trimmed)) return { ok: false, error: "请输入有效的整数" };
      const parsed = Number(trimmed);
      if (!Number.isSafeInteger(parsed)) return { ok: false, error: "整数超出范围" };
      const rangeError = checkRange("数值", parsed, item.kind.min, item.kind.max);
      if (rangeError) return { ok: false, error: rangeError };
      entries.push([item.id, parsed]);
      return { ok: true, entries };
    }
    case "number": {
      const trimmed = text.trim();
      if (!trimmed) {
        if (item.required) return { ok: false, error: "请输入数字" };
        return { ok: true, entries };
      }
      const parsed = Number(trimmed);
      if (!Number.isFinite(parsed)) return { ok: false, error: "请输入有效的数字" };
      const rangeError = checkRange("数值", parsed, item.kind.min, item.kind.max);
      if (rangeError) return { ok: false, error: rangeError };
      entries.push([item.id, parsed]);
      return { ok: true, entries };
    }
    case "toggle": {
      if (selected.length === 0) {
        if (item.required) return { ok: false, error: "请选择是或否" };
        return { ok: true, entries };
      }
      entries.push([item.id, selected[0] === 0]);
      return { ok: true, entries };
    }
  }
}

function fieldHint(item: QuestionField): string {
  switch (item.kind.type) {
    case "choice": {
      if (!item.kind.multiple) return "";
      const { min, max } = item.kind;
      if (min !== undefined && max !== undefined) return min === max ? `多选 · 需选 ${min} 项` : `多选 · 选 ${min}–${max} 项`;
      if (min !== undefined) return `多选 · 至少选 ${min} 项`;
      if (max !== undefined) return `多选 · 最多选 ${max} 项`;
      return "可多选";
    }
    case "text": {
      const { min, max } = item.kind;
      if (min !== undefined && max !== undefined) return `字符数 ${min}–${max}`;
      if (min !== undefined) return `至少 ${min} 个字符`;
      if (max !== undefined) return `最多 ${max} 个字符`;
      return "";
    }
    case "integer":
    case "number": {
      const prefix = item.kind.type === "integer" ? "整数" : "数字";
      const { min, max } = item.kind;
      if (min !== undefined && max !== undefined) return `${prefix} · 范围 ${min} ～ ${max}`;
      if (min !== undefined) return `${prefix} · 最小 ${min}`;
      if (max !== undefined) return `${prefix} · 最大 ${max}`;
      return "";
    }
    case "toggle":
      return "";
  }
}

function tabTitle(item: QuestionField, index: number): string {
  const trimmed = item.label.trim();
  return trimmed || `问题 ${index + 1}`;
}

export function createQuestionState() {
  const fields = signal<FieldSignals[]>([]);
  const active = signal(0);
  const collapsed = signal(false);
  const submitting = signal(false);
  const submitError = signal("");
  let currentId: string | null = null;

  function sync(question: PendingQuestion | undefined) {
    if (!question) {
      if (currentId !== null) {
        currentId = null;
        fields.set([]);
        active.set(0);
        collapsed.set(false);
        submitError.set("");
      }
      return;
    }
    if (question.id === currentId) return;
    currentId = question.id;
    fields.set(createFieldSignals(question));
    active.set(0);
    collapsed.set(false);
    submitError.set("");
  }

  return { fields, active, collapsed, submitting, submitError, sync };
}

export type QuestionState = ReturnType<typeof createQuestionState>;

function OptionIndicator(props: { selected: boolean; multiple: boolean }) {
  return (
    <View style={{
      ...layout.center,
      width: 20,
      height: 20,
      flexShrink: 0,
      borderRadius: props.multiple ? 6 : 10,
      borderWidth: 1.5,
      borderColor: props.selected ? color.accent : color.secondary,
      backgroundColor: props.selected && props.multiple ? color.accent : "transparent",
    }}>
      {props.selected ? (
        props.multiple ? (
          <Icon name="check" size={13} tint={color.onAccent} />
        ) : (
          <View style={{ width: 10, height: 10, borderRadius: 5, backgroundColor: color.accent }} />
        )
      ) : null}
    </View>
  );
}

function QuestionFieldBody(props: {
  field: QuestionField;
  fieldState: FieldSignals;
  index: number;
  disabled: () => boolean;
  onSelect: (index: number, optionIndex: number) => void;
  onTextChange: (index: number, value: string) => void;
  setOtherRef: (ref: InputRef | undefined) => void;
}) {
  const isSelected = (optionIndex: number) => props.fieldState.selected().includes(optionIndex);
  const hint = () => fieldHint(props.field);

  return (
    <View style={{ gap: 8 }}>
      <View style={{ gap: 3 }}>
        <View style={{ ...layout.row, flexWrap: "wrap", gap: 6 }}>
          <Text style={{ ...type.label, flexShrink: 1 }}>{props.field.label}</Text>
          {props.field.required ? (
            <Text style={{ ...type.small, color: color.warning, fontWeight: 600 }}>必填</Text>
          ) : (
            <Text style={type.small}>选填</Text>
          )}
          {hint() ? <Text style={type.small}>{hint()}</Text> : null}
        </View>
        {props.field.description ? (
          <Text style={type.muted}>{props.field.description}</Text>
        ) : null}
      </View>

      {props.field.kind.type === "choice" ? (() => {
        const choiceKind = props.field.kind;
        const otherIndex = choiceKind.options.length;
        const other = choiceKind.other;
        const otherLabel = other?.label || "其他";
        return (
          <View style={{ gap: 7 }}>
            {choiceKind.options.map((option, optionIndex) => (
              <Button
                accessibilityLabel={option.label}
                selected={isSelected(optionIndex)}
                disabled={props.disabled()}
                onPress={() => props.onSelect(props.index, optionIndex)}
                style={{
                  ...layout.row,
                  alignItems: "flex-start",
                  gap: 10,
                  minHeight: 44,
                  paddingHorizontal: 12,
                  paddingVertical: 10,
                  borderRadius: 11,
                  borderWidth: 1,
                  borderColor: isSelected(optionIndex) ? color.accent : color.line,
                  backgroundColor: isSelected(optionIndex) ? color.accentWash : color.inset,
                }}
                activeStyle={{ backgroundColor: color.accentWash }}
                focusVisibleStyle={layout.focus}
              >
                <View style={{ paddingTop: 2 }}>
                  <OptionIndicator selected={isSelected(optionIndex)} multiple={choiceKind.multiple} />
                </View>
                <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                  <Text style={{ ...type.body, color: color.ink, fontWeight: isSelected(optionIndex) ? 600 : 400 }}>
                    {option.label}
                  </Text>
                  {option.description ? (
                    <Text style={type.small}>{option.description}</Text>
                  ) : null}
                </View>
              </Button>
            ))}
            {other ? (
              <View style={{ gap: 7 }}>
                <Button
                  accessibilityLabel={otherLabel}
                  selected={isSelected(otherIndex)}
                  disabled={props.disabled()}
                  onPress={() => props.onSelect(props.index, otherIndex)}
                  style={{
                    ...layout.row,
                    alignItems: "flex-start",
                    gap: 10,
                    minHeight: 44,
                    paddingHorizontal: 12,
                    paddingVertical: 10,
                    borderRadius: 11,
                    borderWidth: 1,
                    borderColor: isSelected(otherIndex) ? color.accent : color.line,
                    backgroundColor: isSelected(otherIndex) ? color.accentWash : color.inset,
                  }}
                  activeStyle={{ backgroundColor: color.accentWash }}
                  focusVisibleStyle={layout.focus}
                >
                  <View style={{ paddingTop: 2 }}>
                    <OptionIndicator selected={isSelected(otherIndex)} multiple={choiceKind.multiple} />
                  </View>
                  <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                    <Text style={{ ...type.body, color: color.ink, fontWeight: isSelected(otherIndex) ? 600 : 400 }}>
                      {otherLabel}
                    </Text>
                    <Text style={type.small}>{other.description || "自定义输入"}</Text>
                  </View>
                </Button>
                {isSelected(otherIndex) ? (
                  <Input
                    ref={props.setOtherRef}
                    testID={`question-other-input-${props.field.id}`}
                    accessibilityLabel={`${otherLabel} · ${props.field.label}`}
                    placeholder="输入自定义答案…"
                    value={props.fieldState.text()}
                    masked={other.secret}
                    readonly={props.disabled()}
                    autoCorrect={false}
                    autoCapitalize={other.secret ? "none" : undefined}
                    onChange={({ value }) => props.onTextChange(props.index, value)}
                    focusStyle={layout.focus}
                    style={fieldStyle}
                  />
                ) : null}
              </View>
            ) : null}
          </View>
        );
      })() : props.field.kind.type === "toggle" ? (
        <View style={{ ...layout.row, gap: 8 }}>
          {([["是", 0], ["否", 1]] as const).map(([optionLabel, optionIndex]) => (
            <Button
              accessibilityLabel={`${props.field.label}：${optionLabel}`}
              selected={isSelected(optionIndex)}
              disabled={props.disabled()}
              onPress={() => props.onSelect(props.index, optionIndex)}
              style={{
                ...layout.row,
                ...layout.center,
                flex: 1,
                gap: 8,
                minHeight: 46,
                paddingHorizontal: 12,
                borderRadius: 11,
                borderWidth: 1,
                borderColor: isSelected(optionIndex) ? color.accent : color.line,
                backgroundColor: isSelected(optionIndex) ? color.accentWash : color.inset,
              }}
              activeStyle={{ backgroundColor: color.accentWash }}
              focusVisibleStyle={layout.focus}
            >
              <OptionIndicator selected={isSelected(optionIndex)} multiple={false} />
              <Text style={{ ...type.label, color: color.ink }}>{optionLabel}</Text>
            </Button>
          ))}
        </View>
      ) : (
        <Input
          testID={`question-input-${props.field.id}`}
          accessibilityLabel={props.field.label}
          placeholder={
            props.field.kind.type === "integer"
              ? "输入整数…"
              : props.field.kind.type === "number"
                ? "输入数字…"
                : "输入回答…"
          }
          value={props.fieldState.text()}
          masked={props.field.kind.type === "text" && props.field.kind.secret}
          keyboardType={
            props.field.kind.type === "integer"
              ? (props.field.kind.min !== undefined && props.field.kind.min >= 0 ? "number-pad" : "numbers-and-punctuation")
              : props.field.kind.type === "number"
                ? (props.field.kind.min !== undefined && props.field.kind.min >= 0 ? "decimal-pad" : "numbers-and-punctuation")
                : "default"
          }
          readonly={props.disabled()}
          autoCorrect={false}
          autoCapitalize={props.field.kind.type === "text" && props.field.kind.secret ? "none" : undefined}
          onChange={({ value }) => props.onTextChange(props.index, value)}
          focusStyle={layout.focus}
          style={fieldStyle}
        />
      )}

      {props.fieldState.error() ? (
        <Text role="alert" style={{ ...type.small, color: color.danger, fontWeight: 500 }}>
          {props.fieldState.error()}
        </Text>
      ) : null}
    </View>
  );
}

export function QuestionCard(props: {
  question: PendingQuestion;
  pendingCount: number;
  state: QuestionState;
  onSubmit: (submission: QuestionAnswerSubmission) => Promise<void>;
}) {
  let otherInput: InputRef | undefined;

  const total = () => props.question.fields.length;
  const activeIndex = () => {
    const count = total();
    if (count === 0) return 0;
    return Math.min(props.state.active(), count - 1);
  };
  const currentField = () => props.question.fields[activeIndex()];
  const currentFieldState = () => props.state.fields()[activeIndex()];
  const title = () => props.question.source ? `提问 · ${props.question.source}` : "智能体提问";
  const disabled = () => props.state.submitting();
  const hasPrev = () => total() > 1 && activeIndex() > 0;
  const hasNext = () => total() > 1 && activeIndex() + 1 < total();

  const answeredCount = () => {
    const list = props.state.fields();
    let count = 0;
    props.question.fields.forEach((item, index) => {
      const entry = list[index];
      if (entry && isFieldAnswered(item, entry)) count++;
    });
    return count;
  };

  const canSubmit = () => {
    const list = props.state.fields();
    const allRequired = props.question.fields.every((item, index) => {
      if (!item.required) return true;
      const entry = list[index];
      return !!entry && isFieldAnswered(item, entry);
    });
    return allRequired && (total() === 0 || answeredCount() > 0);
  };
  const preferNext = () => hasNext() && answeredCount() < total();

  function selectOption(index: number, optionIndex: number) {
    const item = props.question.fields[index];
    const entry = props.state.fields()[index];
    if (!item || !entry || props.state.submitting()) return;
    const multiple = item.kind.type === "choice" && item.kind.multiple;
    if (props.state.submitError()) props.state.submitError.set("");
    if (entry.error()) entry.error.set("");
    const previous = entry.selected();
    let nextSelected: number[];
    if (multiple) {
      nextSelected = previous.includes(optionIndex)
        ? previous.filter((value) => value !== optionIndex)
        : [...previous, optionIndex];
    } else {
      nextSelected = [optionIndex];
    }
    entry.selected.set(nextSelected);
    if (item.kind.type === "choice" && item.kind.other && optionIndex === item.kind.options.length
      && nextSelected.includes(optionIndex)) {
      setTimeout(() => otherInput?.focus(), 0);
    }
  }

  function changeText(index: number, value: string) {
    const entry = props.state.fields()[index];
    if (!entry) return;
    if (props.state.submitError()) props.state.submitError.set("");
    if (entry.error()) entry.error.set("");
    entry.text.set(value);
  }

  function submitAnswers() {
    if (props.state.submitting()) return;
    const list = props.state.fields();
    const values: QuestionAnswerValues = {};
    let firstError: number | null = null;

    props.question.fields.forEach((item, index) => {
      const entry = list[index];
      if (!entry) return;
      const result = validateField(item, entry);
      if (result.ok) {
        if (entry.error()) entry.error.set("");
        for (const [key, value] of result.entries) values[key] = value;
      } else {
        entry.error.set(result.error);
        if (firstError === null) firstError = index;
      }
    });

    if (firstError !== null) {
      props.state.active.set(firstError);
      return;
    }
    Keyboard.dismiss();
    void props.onSubmit({ request: props.question.id, action: "submit", values });
  }

  function declineQuestion() {
    if (props.state.submitting()) return;
    Keyboard.dismiss();
    void props.onSubmit({ request: props.question.id, action: "decline" });
  }

  return (
    <View role="region" accessibilityLabel={title()} style={layout.dock}>
      {props.state.collapsed() ? (
        <View style={{ ...layout.column, paddingTop: 6, paddingBottom: 4 }}>
          <View style={{
            ...layout.glass,
            ...layout.row,
            gap: 10,
            paddingLeft: 12,
            paddingRight: 8,
            paddingVertical: 8,
            borderColor: color.warningEdge,
          }}>
            <Icon name="question" size={18} tint={color.warning} />
            <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
              <Text style={{ ...type.label, fontSize: 14, numberOfLines: 1 }}>{title()}</Text>
              <Text style={{ ...type.small, numberOfLines: 1 }}>
                {total() > 1
                  ? `第 ${activeIndex() + 1} / ${total()} 题 · 已答 ${answeredCount()}/${total()}`
                  : (currentField()?.label || props.question.message || "等待你的回答")}
              </Text>
            </View>
            <Action
              label="展开回答"
              primary
              onPress={() => props.state.collapsed.set(false)}
              style={{ minHeight: 36, paddingHorizontal: 12, borderRadius: 9 }}
            />
          </View>
        </View>
      ) : (
        <View style={{
          ...layout.column,
          paddingTop: 6,
          paddingBottom: 10 + (keyboardFrame().height > 0 ? 0 : safeArea().bottom),
        }}>
          <View style={{
            ...layout.glass,
            borderColor: color.warningEdge,
            overflow: "hidden",
          }}>
            <View style={{
              ...layout.row,
              gap: 8,
              paddingLeft: 14,
              paddingRight: 6,
              paddingVertical: 8,
              borderBottomWidth: 1,
              borderColor: color.line,
            }}>
              <Icon name="question" size={18} tint={color.warning} />
              <Text style={{ ...type.label, flex: 1, minWidth: 0, numberOfLines: 1 }}>{title()}</Text>
              {props.pendingCount > 1 ? (
                <View style={{
                  paddingHorizontal: 7,
                  paddingVertical: 2,
                  borderRadius: 8,
                  backgroundColor: color.warningWash,
                }}>
                  <Text style={{ ...type.small, color: color.warning, fontWeight: 600 }}>
                    {`${props.pendingCount} 组待回答`}
                  </Text>
                </View>
              ) : null}
              <Action
                label="收起提问"
                icon="down"
                iconOnly
                disabled={disabled()}
                onPress={() => {
                  Keyboard.dismiss();
                  props.state.collapsed.set(true);
                }}
                style={{ minWidth: 36, minHeight: 36 }}
              />
            </View>

            {total() > 0 && props.question.message ? (
              <View style={{ paddingHorizontal: 14, paddingTop: 8 }}>
                <Text style={type.muted}>{props.question.message}</Text>
              </View>
            ) : null}

            {total() > 1 ? (
              <View style={{ paddingHorizontal: 12, paddingTop: 8 }}>
                <Scroll
                  horizontal
                  scrollbar={false}
                  keyboardShouldPersistTaps="handled"
                  style={{
                    backgroundColor: color.inset,
                    borderRadius: 10,
                    borderWidth: 1,
                    borderColor: color.line,
                  }}
                  contentStyle={{ flexDirection: "row", alignItems: "center", gap: 4, padding: 3 }}
                >
                  {props.question.fields.map((item, index) => {
                    const entry = () => props.state.fields()[index];
                    const isActive = () => index === activeIndex();
                    const hasError = () => !!entry()?.error();
                    const answered = () => {
                      const state = entry();
                      return !!state && isFieldAnswered(item, state);
                    };
                    const label = tabTitle(item, index);
                    const statusSuffix = () => hasError() ? "（有待修正）" : answered() ? "（已作答）" : item.required ? "（必填）" : "（可选）";
                    return (
                      <Button
                        accessibilityLabel={`${index + 1}. ${label}${statusSuffix()}`}
                        selected={isActive()}
                        disabled={disabled()}
                        onPress={() => props.state.active.set(index)}
                        style={{
                          ...layout.row,
                          gap: 5,
                          minHeight: 32,
                          paddingHorizontal: 9,
                          borderRadius: 8,
                          borderWidth: 1,
                          borderColor: hasError()
                            ? color.dangerEdge
                            : isActive() ? color.accentEdge : "transparent",
                          backgroundColor: isActive()
                            ? (hasError() ? color.dangerWash : color.selected)
                            : undefined,
                        }}
                        activeStyle={{ backgroundColor: color.accentWash }}
                      >
                        <View style={{
                          ...layout.center,
                          width: 17,
                          height: 17,
                          borderRadius: 9,
                          backgroundColor: hasError()
                            ? color.danger
                            : answered() ? color.successWash : isActive() ? color.accentWash : color.neutral,
                        }}>
                          {hasError() ? (
                            <Text style={{ fontSize: 11, fontWeight: 700, color: color.white }}>!</Text>
                          ) : answered() ? (
                            <Icon name="check" size={11} tint={color.success} />
                          ) : (
                            <Text style={{
                              fontSize: 11,
                              fontWeight: 600,
                              color: isActive() ? color.accent : color.secondary,
                            }}>{String(index + 1)}</Text>
                          )}
                        </View>
                        <Text style={{
                          ...type.small,
                          color: hasError() ? color.danger : isActive() ? color.ink : color.secondary,
                          fontWeight: isActive() ? 600 : 400,
                          maxWidth: 120,
                          numberOfLines: 1,
                        }}>{label}</Text>
                        {item.required && !answered() && !hasError() ? (
                          <Text style={{ ...type.small, color: color.danger, fontWeight: 700 }}>*</Text>
                        ) : null}
                      </Button>
                    );
                  })}
                </Scroll>
              </View>
            ) : null}

            <Scroll
              style={{ maxHeight: 240 }}
              contentStyle={{ paddingHorizontal: 14, paddingTop: 10, paddingBottom: 12, gap: 10 }}
              keyboardShouldPersistTaps="handled"
            >
              {currentField() && currentFieldState() ? (
                <QuestionFieldBody
                  field={currentField()!}
                  fieldState={currentFieldState()!}
                  index={activeIndex()}
                  disabled={disabled}
                  onSelect={selectOption}
                  onTextChange={changeText}
                  setOtherRef={(ref) => { otherInput = ref; }}
                />
              ) : (
                <Text style={type.body}>{props.question.message || "等待确认"}</Text>
              )}

              {props.state.submitError() ? (
                <Notice message={props.state.submitError()} />
              ) : null}
            </Scroll>

            <View style={{
              gap: 8,
              paddingHorizontal: 12,
              paddingVertical: 10,
              borderTopWidth: 1,
              borderColor: color.line,
            }}>
              {total() > 1 ? (
                <Text style={type.small}>
                  {`第 ${activeIndex() + 1} / ${total()} 题 · 已答 ${answeredCount()}/${total()}`}
                </Text>
              ) : null}
              <View style={{ ...layout.row, justifyContent: "space-between", gap: 8 }}>
                <Action
                  label="跳过"
                  disabled={disabled()}
                  onPress={declineQuestion}
                  style={{ minHeight: 40, paddingHorizontal: 12 }}
                />
                <View style={{ ...layout.row, gap: 6, flexShrink: 1 }}>
                  {hasPrev() ? (
                    <Action
                      label="上一题"
                      disabled={disabled()}
                      onPress={() => props.state.active.set(activeIndex() - 1)}
                      style={{ minHeight: 40, paddingHorizontal: 12 }}
                    />
                  ) : null}
                  {hasNext() ? (
                    <Action
                      label="下一题"
                      primary={preferNext() || !canSubmit()}
                      disabled={disabled()}
                      onPress={() => props.state.active.set(activeIndex() + 1)}
                      style={{ minHeight: 40, paddingHorizontal: 14 }}
                    />
                  ) : null}
                  {(canSubmit() || !hasNext()) ? (
                    <Action
                      label={disabled() ? "正在提交…" : "提交答案"}
                      primary={!preferNext() && (canSubmit() || !hasNext())}
                      disabled={disabled() || !canSubmit()}
                      busy={disabled()}
                      onPress={submitAnswers}
                      style={{ minHeight: 40, paddingHorizontal: 16 }}
                    />
                  ) : null}
                </View>
              </View>
            </View>
          </View>
        </View>
      )}
    </View>
  );
}
