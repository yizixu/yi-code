import { Canvas, Text, View, type ViewStyle } from "nsh";
import { Button } from "nsh/base";
import type { BotAvatar, GroupMemberSummary } from "./api";
import { color, layout, type } from "./styles";

const AVATAR_GRID_SIZE = 11;
const ZONES: readonly [x: number, y: number, w: number, h: number, limit: number][] = [
  [1, 2, 3, 3, 0x1ff], // LeftEye
  [7, 2, 3, 3, 0x1ff], // RightEye
  [4, 6, 3, 1, 0x7],   // Nose
  [3, 8, 5, 2, 0x3ff], // Mouth
];

type PixelRun = [gx: number, gy: number, runWidth: number, color: string];

function avatarRuns(avatar: BotAvatar): PixelRun[] {
  const runs: PixelRun[] = [];
  for (let zi = 0; zi < ZONES.length; zi++) {
    const [zx, zy, zw, zh, limit] = ZONES[zi];
    const mask = avatar.masks[zi] & limit;
    if (!mask) continue;
    const tint = avatar.colors[zi + 1];
    for (let ly = 0; ly < zh; ly++) {
      let lx = 0;
      while (lx < zw) {
        if (((mask >> (ly * zw + lx)) & 1) === 0) {
          lx++;
          continue;
        }
        let run = 1;
        while (lx + run < zw && (((mask >> (ly * zw + lx + run)) & 1) === 1)) run++;
        runs.push([zx + lx, zy + ly, run, tint]);
        lx += run;
      }
    }
  }
  return runs;
}

type DrawCtx = Parameters<NonNullable<Parameters<typeof Canvas>[0]["draw"]>>[0];

function roundedRectPath(ctx: DrawCtx, x: number, y: number, w: number, h: number, r: number) {
  const radius = Math.max(0, Math.min(r, w / 2, h / 2));
  ctx.beginPath();
  ctx.moveTo(x + radius, y);
  ctx.lineTo(x + w - radius, y);
  ctx.arcTo(x + w, y, x + w, y + radius, radius);
  ctx.lineTo(x + w, y + h - radius);
  ctx.arcTo(x + w, y + h, x + w - radius, y + h, radius);
  ctx.lineTo(x + radius, y + h);
  ctx.arcTo(x, y + h, x, y + h - radius, radius);
  ctx.lineTo(x, y + radius);
  ctx.arcTo(x, y, x + radius, y, radius);
  ctx.closePath();
}

export function agentKey(agent: string): "codex" | "antigravity" | "opencode" | "codebuddy" | "pi" | "other" {
  const raw = agent.trim().toLowerCase();
  if (raw.includes("codex")) return "codex";
  if (raw.includes("antigravity")) return "antigravity";
  if (raw.includes("opencode")) return "opencode";
  if (raw.includes("codebuddy")) return "codebuddy";
  if (raw === "pi" || raw.startsWith("pi")) return "pi";
  return "other";
}

export function agentName(agent: string): string {
  switch (agentKey(agent)) {
    case "codex": return "Codex";
    case "antigravity": return "Antigravity";
    case "opencode": return "OpenCode";
    case "codebuddy": return "CodeBuddy";
    case "pi": return "Pi";
    default: return agent.trim() || "助手";
  }
}

export function BotPixelAvatar(props: {
  avatar: BotAvatar;
  size: number;
  radius?: number;
  dotColor?: string;
  ringColor?: string;
}) {
  const radius = () => props.radius ?? Math.max(4, Math.round(props.size * 0.28));
  const dotSize = () => Math.max(7, Math.round(props.size * 0.3));
  return (
    <View style={{ position: "relative", width: props.size, height: props.size, flexShrink: 0 }}>
      <Canvas
        accessible={false}
        style={{ width: props.size, height: props.size, pointerEvents: "none" }}
        draw={(ctx, size) => {
          const w = size.width;
          const h = size.height;
          const r = radius();
          const runs = avatarRuns(props.avatar);
          ctx.save();
          roundedRectPath(ctx, 0, 0, w, h, r);
          ctx.fillStyle = props.avatar.colors[0];
          ctx.fill();
          ctx.clip();
          for (const [gx, gy, runW, tint] of runs) {
            const x0 = Math.round(w * (gx / AVATAR_GRID_SIZE));
            const x1 = Math.round(w * ((gx + runW) / AVATAR_GRID_SIZE));
            const y0 = Math.round(h * (gy / AVATAR_GRID_SIZE));
            const y1 = Math.round(h * ((gy + 1) / AVATAR_GRID_SIZE));
            ctx.fillStyle = tint;
            ctx.fillRect(x0, y0, Math.max(1, x1 - x0), Math.max(1, y1 - y0));
          }
          ctx.restore();
          roundedRectPath(ctx, 0.5, 0.5, w - 1, h - 1, r);
          ctx.strokeStyle = "#18213B26";
          ctx.lineWidth = 1;
          ctx.stroke();
        }}
      />
      {props.dotColor ? (
        <View style={{
          position: "absolute",
          right: -2,
          bottom: -2,
          width: dotSize(),
          height: dotSize(),
          borderRadius: dotSize(),
          backgroundColor: props.dotColor,
          borderWidth: 1.5,
          borderColor: props.ringColor ?? color.page,
        }} />
      ) : null}
    </View>
  );
}

export function AgentBrandGlyph(props: { agent: string; size?: number; tint?: string }) {
  const kind = () => agentKey(props.agent);
  const sz = () => props.size ?? 18;
  return (
    <Canvas
      accessible={false}
      style={{ width: sz(), height: sz(), flexShrink: 0, pointerEvents: "none" }}
      draw={(ctx, size) => {
        ctx.scale(size.width / 24, size.height / 24);
        ctx.lineCap = "round";
        ctx.lineJoin = "round";
        const fg = props.tint ?? color.accent;
        switch (kind()) {
          case "codex":
            ctx.strokeStyle = fg;
            ctx.lineWidth = 2.1;
            ctx.beginPath();
            ctx.moveTo(5.5, 7.5);
            ctx.lineTo(10.5, 12);
            ctx.lineTo(5.5, 16.5);
            ctx.moveTo(12.5, 16.5);
            ctx.lineTo(18.5, 16.5);
            ctx.stroke();
            break;
          case "antigravity":
            ctx.strokeStyle = fg;
            ctx.lineWidth = 2.4;
            ctx.beginPath();
            ctx.moveTo(4.2, 18.5);
            ctx.bezierCurveTo(7.5, 15.5, 9.2, 5.2, 12, 5.2);
            ctx.bezierCurveTo(14.8, 5.2, 16.5, 15.5, 19.8, 18.5);
            ctx.stroke();
            ctx.fillStyle = fg;
            ctx.beginPath();
            ctx.arc(12, 12.6, 2.1, 0, Math.PI * 2);
            ctx.fill();
            break;
          case "opencode":
            ctx.strokeStyle = fg;
            ctx.lineWidth = 2;
            roundedRectPath(ctx, 5, 3.8, 14, 16.4, 2.2);
            ctx.stroke();
            ctx.fillStyle = fg;
            ctx.fillRect(9.2, 10.6, 5.6, 5.4);
            break;
          case "codebuddy":
            ctx.strokeStyle = fg;
            ctx.lineWidth = 1.9;
            ctx.beginPath();
            ctx.arc(12, 12, 8.6, 0, Math.PI * 2);
            ctx.moveTo(9.4, 8.8);
            ctx.lineTo(6.9, 12);
            ctx.lineTo(9.4, 15.2);
            ctx.moveTo(14.6, 8.8);
            ctx.lineTo(17.1, 12);
            ctx.lineTo(14.6, 15.2);
            ctx.stroke();
            ctx.fillStyle = fg;
            ctx.beginPath();
            ctx.arc(12, 10.4, 1.35, 0, Math.PI * 2);
            ctx.arc(12, 14.1, 1.1, 0, Math.PI * 2);
            ctx.fill();
            break;
          case "pi":
            ctx.strokeStyle = fg;
            ctx.lineWidth = 2.4;
            ctx.beginPath();
            ctx.moveTo(4.5, 6.8);
            ctx.lineTo(19.5, 6.8);
            ctx.moveTo(9.2, 6.8);
            ctx.bezierCurveTo(9.2, 13.5, 8.4, 17, 6.8, 18.4);
            ctx.moveTo(14.8, 6.8);
            ctx.bezierCurveTo(14.8, 13, 14.8, 18, 17.6, 18);
            ctx.stroke();
            break;
          default:
            ctx.strokeStyle = fg;
            ctx.lineWidth = 1.8;
            ctx.beginPath();
            ctx.moveTo(4.5, 5);
            ctx.lineTo(19.5, 5);
            ctx.lineTo(19.5, 16);
            ctx.lineTo(11, 16);
            ctx.lineTo(6.2, 19.6);
            ctx.lineTo(6.2, 16);
            ctx.lineTo(4.5, 16);
            ctx.closePath();
            ctx.stroke();
            break;
        }
      }}
    />
  );
}

export function GroupGlyph(props: { size?: number; tint?: string }) {
  const sz = () => props.size ?? 18;
  return (
    <Canvas
      accessible={false}
      style={{ width: sz(), height: sz(), flexShrink: 0, pointerEvents: "none" }}
      draw={(ctx, size) => {
        ctx.scale(size.width / 24, size.height / 24);
        ctx.fillStyle = props.tint ?? color.info;
        ctx.beginPath();
        ctx.arc(8.6, 7.6, 3.3, 0, Math.PI * 2);
        ctx.fill();
        ctx.beginPath();
        roundedRectPath(ctx, 2.2, 13.4, 12.8, 6.4, 3.2);
        ctx.fill();
        ctx.beginPath();
        ctx.arc(17.1, 8.3, 2.6, 0, Math.PI * 2);
        ctx.fill();
        ctx.beginPath();
        roundedRectPath(ctx, 14.2, 13.8, 7.6, 5.4, 2.7);
        ctx.fill();
      }}
    />
  );
}

export function AgentBadge(props: {
  agent: string;
  botAvatar?: BotAvatar;
  size?: number;
  background?: string;
  tint?: string;
  dotColor?: string;
}) {
  const size = () => props.size ?? 32;
  const radius = () => Math.max(6, Math.round(size() * 0.3));
  return (
    <View style={{ flexShrink: 0 }}>
      {props.botAvatar ? (
        <BotPixelAvatar
          avatar={props.botAvatar}
          size={size()}
          radius={radius()}
          dotColor={props.dotColor}
        />
      ) : (
        <View style={{
          ...layout.center,
          position: "relative",
          width: size(),
          height: size(),
          borderRadius: radius(),
          backgroundColor: props.background ?? color.accentWash,
          flexShrink: 0,
        }}>
          <AgentBrandGlyph agent={props.agent} size={Math.round(size() * 0.56)} tint={props.tint ?? color.accent} />
          {props.dotColor ? (
            <View style={{
              position: "absolute",
              right: -2,
              bottom: -2,
              width: Math.max(7, Math.round(size() * 0.28)),
              height: Math.max(7, Math.round(size() * 0.28)),
              borderRadius: 10,
              backgroundColor: props.dotColor,
              borderWidth: 1.5,
              borderColor: color.page,
            }} />
          ) : null}
        </View>
      )}
    </View>
  );
}

export function GroupAvatarStack(props: { members: GroupMemberSummary[]; size?: number }) {
  const sz = () => props.size ?? 32;
  const shown = () => props.members.filter((m) => !!m.botAvatar).slice(0, 2);
  const mini = () => Math.round(sz() * 0.68);
  return (
    <View style={{ flexShrink: 0 }}>
      {shown().length === 0 ? (
        <View style={{
          ...layout.center,
          width: sz(),
          height: sz(),
          borderRadius: Math.round(sz() * 0.3),
          backgroundColor: color.infoWash,
          borderWidth: 1,
          borderColor: color.infoEdge,
          flexShrink: 0,
        }}>
          <GroupGlyph size={Math.round(sz() * 0.56)} tint={color.info} />
        </View>
      ) : shown().length === 1 ? (
        <BotPixelAvatar
          avatar={shown()[0].botAvatar!}
          size={sz()}
          radius={Math.round(sz() * 0.3)}
        />
      ) : (
        <View style={{ position: "relative", width: sz() + 2, height: sz(), flexShrink: 0 }}>
          <View style={{ position: "absolute", left: 0, top: 0 }}>
            <BotPixelAvatar avatar={shown()[0].botAvatar!} size={mini()} radius={Math.round(mini() * 0.28)} />
          </View>
          <View style={{
            position: "absolute",
            right: 0,
            bottom: 0,
            borderRadius: Math.round(mini() * 0.28) + 1.5,
            borderWidth: 1.5,
            borderColor: color.page,
          }}>
            <BotPixelAvatar avatar={shown()[1].botAvatar!} size={mini()} radius={Math.round(mini() * 0.28)} />
          </View>
        </View>
      )}
    </View>
  );
}

export function SegmentedControl<T extends string>(props: {
  options: readonly { value: T; label: string; badge?: number; accent?: string }[];
  value: T;
  onChange: (value: T) => void;
  disabled?: boolean;
  style?: ViewStyle;
}) {
  return (
    <View style={{
      ...layout.row,
      gap: 2,
      backgroundColor: color.inset,
      borderRadius: 11,
      borderWidth: 1,
      borderColor: color.line,
      padding: 3,
      ...props.style,
    }}>
      {props.options.map((option) => {
        const selected = () => props.value === option.value;
        return (
          <Button
            accessibilityLabel={option.label}
            selected={selected()}
            disabled={props.disabled}
            onPress={() => { if (!selected()) props.onChange(option.value); }}
            style={{
              ...layout.row,
              ...layout.center,
              flex: 1,
              minWidth: 0,
              minHeight: 36,
              gap: 4,
              paddingHorizontal: 8,
              borderRadius: 8,
              borderWidth: 1,
              borderColor: selected() ? color.accentEdge : "transparent",
              backgroundColor: selected() ? color.selected : undefined,
              boxShadow: selected() ? `0 2px 5px ${color.shadow}` : undefined,
            }}
            activeStyle={{ backgroundColor: color.accentWash }}
            focusVisibleStyle={layout.focus}
          >
            <Text style={{
              ...type.label,
              fontSize: 13,
              lineHeight: 18,
              fontWeight: selected() ? 650 : 500,
              color: selected() ? color.ink : color.secondary,
              numberOfLines: 1,
            }}>{option.label}</Text>
            {option.badge !== undefined && option.badge > 0 ? (
              <Text style={{
                ...type.small,
                fontSize: 11,
                lineHeight: 15,
                fontWeight: 650,
                color: option.accent ?? color.accent,
              }}>{String(option.badge)}</Text>
            ) : null}
          </Button>
        );
      })}
    </View>
  );
}
