import type { InputStyle, TextStyle, ViewStyle } from "nsh";

export const color = {
  white: "#FFFFFF",
  page: "#F7F8FB",
  ink: "#151E2E",
  body: "#303E52",
  secondary: "#58667B",
  line: "#DDE3EC",
  neutral: "#EFF2F6",
  blue: "#2458C6",
  bluePressed: "#1E4AA8",
  blueWash: "#EAF1FE",
};

export const layout = {
  screen: { flex: 1, minHeight: 0, backgroundColor: color.page },
  flex: { flex: 1, minHeight: 0, minWidth: 0 },
  column: { alignSelf: "center", width: "100%", maxWidth: 600, paddingHorizontal: 16 },
  formColumn: { alignSelf: "center", width: "100%", maxWidth: 460, paddingHorizontal: 24 },
  row: { flexDirection: "row", alignItems: "center" },
  center: { alignItems: "center", justifyContent: "center" },
  brandTile: { alignItems: "center", justifyContent: "center", backgroundColor: color.blueWash, flexShrink: 0 },
  header: { backgroundColor: color.white, borderBottomWidth: 1, borderColor: color.line, flexShrink: 0 },
  dock: { backgroundColor: color.white, borderTopWidth: 1, borderColor: color.line, flexShrink: 0 },
  card: { backgroundColor: color.white, borderRadius: 14, borderWidth: 1, borderColor: color.line },
  focus: { borderColor: color.blue },
  disabled: { backgroundColor: color.neutral },
} satisfies Record<string, ViewStyle>;

export const type = {
  wordmark: { color: color.ink, fontSize: 23, fontWeight: 750, letterSpacing: -0.8 },
  hero: { color: color.ink, fontSize: 34, fontWeight: 750, letterSpacing: -0.8 },
  title: { color: color.ink, fontSize: 26, fontWeight: 700 },
  heading: { color: color.ink, fontSize: 18, fontWeight: 700 },
  label: { color: color.ink, fontSize: 15, lineHeight: 21, fontWeight: 650 },
  body: { color: color.body, fontSize: 15, lineHeight: 23 },
  muted: { color: color.secondary, fontSize: 14, lineHeight: 21 },
  small: { color: color.secondary, fontSize: 12, lineHeight: 18 },
} satisfies Record<string, TextStyle>;

export const field = {
  minHeight: 48,
  borderWidth: 1,
  borderColor: color.line,
  borderRadius: 12,
  paddingHorizontal: 14,
  paddingVertical: 12,
  backgroundColor: color.white,
  color: color.ink,
  placeholderColor: color.secondary,
  caretColor: color.blue,
  selectionColor: color.blue,
  fontSize: 16,
  lineHeight: 22,
} satisfies InputStyle;
