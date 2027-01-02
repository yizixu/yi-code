import { colorScheme, type InputStyle, type TextStyle, type ViewStyle } from "nsh";

// 与桌面端 src/ui/appearance.rs 的 Violet、Surfaces 一致，跟随设备外观。
function tone(light: string, dark: string) {
  return colorScheme() === "dark" ? dark : light;
}

export const color = {
  white: "#FFFFFF",
  get page() { return tone("#F5F6FC", "#14172B"); },
  get panel() { return tone("#F5F7FF9A", "#161B32A8"); },
  get glass() { return tone("#FBFAFFDB", "#232844DB"); },
  get inset() { return tone("#EBECF7BA", "#0B0E1F78"); },
  get floating() { return tone("#F8F9FF", "#25293E"); },
  get selected() { return tone("#FCFCFF", "#404667"); },
  get ink() { return tone("#19223C", "#F5F6FF"); },
  get body() { return tone("#35405F", "#D7DAED"); },
  get secondary() { return tone("#51607F", "#ADB4D0"); },
  get line() { return tone("#31376324", "#D0DBFF24"); },
  get neutral() { return tone("#3542630D", "#E3EAFF12"); },
  get accent() { return tone("#574CBA", "#BEB7FF"); },
  get onAccent() { return tone("#FFFFFF", "#201F41"); },
  get accentPressed() { return tone("#4B41A0", "#A49DDB"); },
  get accentWash() { return tone("#574CBA1C", "#BEB7FF29"); },
  get accentEdge() { return tone("#574CBA38", "#BEB7FF40"); },
  get bubble() { return tone("#DEDCF9", "#303255"); },
  get success() { return tone("#007556", "#72DDBE"); },
  get successWash() { return tone("#0075561A", "#72DDBE22"); },
  get successEdge() { return tone("#00755638", "#72DDBE44"); },
  get danger() { return tone("#B53754", "#FF99AE"); },
  get dangerWash() { return tone("#B537541A", "#FF99AE22"); },
  get dangerEdge() { return tone("#B5375438", "#FF99AE44"); },
  get warning() { return tone("#93571A", "#EFBC87"); },
  get warningWash() { return tone("#93571A1A", "#EFBC8724"); },
  get warningEdge() { return tone("#93571A38", "#EFBC8744"); },
  get info() { return tone("#235CAB", "#8DCAFF"); },
  get infoWash() { return tone("#2A71D018", "#8DCAFF20"); },
  get infoEdge() { return tone("#2A71D038", "#8DCAFF44"); },
  get shadow() { return tone("#15244918", "#080F234D"); },
};

export const layout = {
  get screen() {
    return {
      flex: 1, minHeight: 0, backgroundColor: color.page,
      backgroundImage: tone(
        "radial-gradient(ellipse at 70% 108%, #C2C7FF99, transparent 42%), linear-gradient(145deg, #E5E8FA, #F7F8FE 54%, #EBEEFC)",
        "radial-gradient(ellipse at 70% 108%, #574CBA55, transparent 42%), linear-gradient(145deg, #212742, #14172B 54%, #191D36)",
      ),
    };
  },
  flex: { flex: 1, minHeight: 0, minWidth: 0 },
  column: { alignSelf: "center", width: "100%", maxWidth: 600, paddingHorizontal: 16 },
  formColumn: { alignSelf: "center", width: "100%", maxWidth: 460, paddingHorizontal: 22 },
  row: { flexDirection: "row", alignItems: "center" },
  center: { alignItems: "center", justifyContent: "center" },
  get header(): ViewStyle {
    return { paddingTop: "env(safe-area-inset-top)", backgroundColor: color.panel, borderBottomWidth: 1, borderColor: color.line, flexShrink: 0 };
  },
  dock: { flexShrink: 0 },
  get card() { return { backgroundColor: color.panel, borderRadius: 14, borderWidth: 1, borderColor: color.line }; },
  get glass() {
    return {
      backgroundColor: color.glass, borderRadius: 17, borderWidth: 1, borderColor: color.accentEdge,
      boxShadow: `0 5px 18px ${color.shadow}`, backdropFilter: "blur(18px)",
    };
  },
  get focus() { return { borderColor: color.accent }; },
  get disabled() { return { backgroundColor: color.neutral }; },
} satisfies Record<string, ViewStyle>;

export const type = {
  get wordmark() { return { color: color.ink, fontSize: 22, fontWeight: 750, letterSpacing: -0.8 }; },
  get hero() { return { color: color.ink, fontSize: 28, fontWeight: 700, letterSpacing: -0.5 }; },
  get heading() { return { color: color.ink, fontSize: 18, lineHeight: 24, fontWeight: 650 }; },
  get label() { return { color: color.ink, fontSize: 15, lineHeight: 21, fontWeight: 600 }; },
  get body() { return { color: color.body, fontSize: 15, lineHeight: 23 }; },
  get muted() { return { color: color.secondary, fontSize: 14, lineHeight: 21 }; },
  get small() { return { color: color.secondary, fontSize: 12, lineHeight: 18 }; },
} satisfies Record<string, TextStyle>;

export const field = {
  minHeight: 48,
  borderWidth: 1,
  get borderColor() { return color.line; },
  borderRadius: 11,
  paddingHorizontal: 14,
  paddingVertical: 12,
  get backgroundColor() { return color.inset; },
  get color() { return color.ink; },
  get placeholderColor() { return color.secondary; },
  get caretColor() { return color.accent; },
  get selectionColor() { return color.accent; },
  fontSize: 16,
  lineHeight: 22,
} satisfies InputStyle;
