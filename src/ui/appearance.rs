use super::*;
use serde::{Deserialize, Serialize};

#[cfg(windows)]
pub(super) const DEFAULT_FONT: &str = "Microsoft YaHei UI";
#[cfg(windows)]
pub(super) const DEFAULT_MONO_FONT: &str = "Consolas";
#[cfg(target_os = "macos")]
pub(super) const DEFAULT_FONT: &str = "PingFang SC";
#[cfg(target_os = "macos")]
pub(super) const DEFAULT_MONO_FONT: &str = "Menlo";
pub(super) const FOLLOW_UI_FONT_LABEL: &str = "跟随全局字体";

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Accent {
    #[default]
    Violet,
    Indigo,
    Blue,
    Sky,
    Teal,
    Emerald,
    Amber,
    Orange,
    Crimson,
    Rose,
    Fuchsia,
    Slate,
}

impl Accent {
    pub(super) const ALL: [Self; 12] = [
        Self::Violet,
        Self::Indigo,
        Self::Blue,
        Self::Sky,
        Self::Teal,
        Self::Emerald,
        Self::Amber,
        Self::Orange,
        Self::Crimson,
        Self::Rose,
        Self::Fuchsia,
        Self::Slate,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Violet => t("Violet", "紫罗兰"),
            Self::Indigo => t("Indigo", "靛蓝"),
            Self::Blue => t("Blue", "钴蓝"),
            Self::Sky => t("Sky", "天蓝"),
            Self::Teal => t("Teal", "青碧"),
            Self::Emerald => t("Emerald", "翠绿"),
            Self::Amber => t("Amber", "琥珀"),
            Self::Orange => t("Orange", "暖橙"),
            Self::Crimson => t("Crimson", "绯红"),
            Self::Rose => t("Rose", "玫红"),
            Self::Fuchsia => t("Fuchsia", "洋紫"),
            Self::Slate => t("Slate", "石墨"),
        }
    }

    pub(super) fn color(self, dark: bool) -> Hsla {
        let (light, night) = match self {
            Self::Violet => (0x574cba, 0xbeb7ff),
            Self::Indigo => (0x3b4fd4, 0xa3b3ff),
            Self::Blue => (0x235cab, 0x8dcaff),
            Self::Sky => (0x0277a8, 0x7ad6ff),
            Self::Teal => (0x007556, 0x72ddbe),
            Self::Emerald => (0x16794b, 0x7be0a8),
            Self::Amber => (0x93571a, 0xefbc87),
            Self::Orange => (0xb84a14, 0xffad82),
            Self::Crimson => (0xb52b3b, 0xff94a1),
            Self::Rose => (0xa83c67, 0xf2a6c4),
            Self::Fuchsia => (0x952ea8, 0xe8a1ff),
            Self::Slate => (0x3b4559, 0xc2cadb),
        };
        rgb(if dark { night } else { light }).into()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Appearance {
    pub(super) theme: ThemeChoice,
    pub(super) accent: Accent,
    pub(super) font: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mono_font: Option<String>,
    pub(super) size: u8,
    #[serde(default = "frosted_glass_default")]
    pub(super) frosted_glass: bool,
}

fn frosted_glass_default() -> bool {
    true
}

impl Default for Appearance {
    fn default() -> Self {
        #[cfg(target_os = "macos")]
        let (theme, accent, size, frosted_glass) = (ThemeChoice::Light, Accent::Indigo, 16, false);
        #[cfg(windows)]
        let (theme, accent, size, frosted_glass) = (
            ThemeChoice::System,
            Accent::Violet,
            14,
            frosted_glass_default(),
        );
        Self {
            theme,
            accent,
            font: DEFAULT_FONT.to_owned(),
            mono_font: Some(DEFAULT_MONO_FONT.to_owned()),
            size,
            frosted_glass,
        }
    }
}

impl Appearance {
    pub(super) fn resolved_mono_font(&self) -> &str {
        self.mono_font
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(self.font.as_str())
    }
    pub(super) fn background_appearance(&self) -> WindowBackgroundAppearance {
        if self.frosted_glass {
            // Avoid GPUI's legacy Win10 SetWindowCompositionAttribute Acrylic
            // (`Blurred`), which loses its blur pass on Win11 24H2+ DirectComposition
            // windows. `MicaBackdrop` keeps GPUI's swapchain transparent (`[0; 4]`)
            // without touching SWCA, and `sync_window_backdrop` upgrades the HWND
            // to native Win11 System Acrylic (`DWMSBT_TRANSIENTWINDOW`), falling back
            // to `Blurred` on <22621.
            #[cfg(windows)]
            {
                WindowBackgroundAppearance::MicaBackdrop
            }
            #[cfg(unix)]
            {
                WindowBackgroundAppearance::Blurred
            }
        } else {
            WindowBackgroundAppearance::Opaque
        }
    }

    pub(super) fn sync_window_backdrop(&self, window: &mut Window, _cx: &App) {
        #[cfg(unix)]
        window.set_background_appearance(self.background_appearance());
        #[cfg(windows)]
        let dark = _cx.theme().is_dark();
        #[cfg(windows)]
        if !apply_windows_backdrop(window, self.frosted_glass, dark) && self.frosted_glass {
            // Pre-Win11-22H2 fallback when `DWMWA_SYSTEMBACKDROP_TYPE` is unavailable.
            window.set_background_appearance(WindowBackgroundAppearance::Blurred);
        }
    }

    pub(super) fn window_backdrop(&self, cx: &App) -> Background {
        let dark = cx.theme().is_dark();
        let accent = self.accent.color(dark);
        if self.frosted_glass {
            let start = Hsla::from(rgba(if dark { 0x161c38c2 } else { 0xdbe3f8ac }))
                .blend(accent.opacity(if dark { 0.08 } else { 0.05 }));
            let end = Hsla::from(rgba(if dark { 0x0f1328cc } else { 0xe5ecfab4 }));
            linear_gradient(
                135.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        } else {
            let start = tone(dark, 0xdbe2f4, 0x1b213b).blend(accent.opacity(if dark {
                0.14
            } else {
                0.08
            }));
            let end = tone(dark, 0xe8edf9, 0x111528);
            linear_gradient(
                135.,
                linear_color_stop(start, 0.0),
                linear_color_stop(end, 1.0),
            )
        }
    }

    pub(super) fn apply(&self, window: &mut Window, cx: &mut App) {
        let mode = match self.theme {
            ThemeChoice::System => ThemeMode::from(window.appearance()),
            ThemeChoice::Light => ThemeMode::Light,
            ThemeChoice::Dark => ThemeMode::Dark,
        };
        if cx.theme().mode != mode {
            Theme::change(mode, None, cx);
        }
        let dark = mode.is_dark();
        let accent = self.accent.color(dark);
        let rem_size = px(f32::from(self.size) * 16. / 14.);
        let mono_family = self.resolved_mono_font().to_owned();
        let mono_size = px((f32::from(self.size) - 1.).max(11.));
        window.set_rem_size(rem_size);

        Theme::update(cx, |theme| {
            // `gpui-component`'s outer `focus_ring` offsets by `-(ring + border)`
            // from the border box, leaving a 1px gap between the control border
            // and the ring. Disable the outer halo so bordered inputs/selects
            // highlight crisply on their own `theme.ring` border with zero gap.
            theme.focus_ring = false;
            theme.font_family = self.font.clone().into();
            theme.font_size = rem_size;
            theme.mono_font_family = mono_family.clone().into();
            theme.mono_font_size = mono_size;
            let colors = &mut theme.colors;
            colors.foreground = tone(dark, 0x19223c, 0xf5f6ff);
            colors.muted_foreground = tone(dark, 0x51607f, 0xadb4d0);
            colors.border = rgba(if dark { 0xd0dbff24 } else { 0x31376324 }).into();
            colors.input = colors.border;
            colors.ring = accent;
            colors.caret = accent;
            colors.selection = accent.opacity(0.26);
            colors.link = accent;
            colors.link_hover = accent;
            colors.link_active = accent;
            colors.popover = tone(dark, 0xf8f9ff, 0x25293e).opacity(if dark { 0.98 } else { 0.97 });
            colors.popover_foreground = colors.foreground;
            let hover: Hsla = rgba(if dark { 0xe3eaff12 } else { 0x3542630c }).into();
            let pressed: Hsla = rgba(if dark { 0xe3eaff20 } else { 0x49578d1e }).into();
            let filled_feedback = |base: Hsla| {
                (
                    base.blend(if dark {
                        gpui::white().opacity(0.08)
                    } else {
                        gpui::black().opacity(0.06)
                    }),
                    base.blend(gpui::black().opacity(0.14)),
                )
            };
            colors.primary = accent;
            (colors.primary_hover, colors.primary_active) = filled_feedback(colors.primary);
            colors.primary_foreground = tone(dark, 0xffffff, 0x201f41);
            colors.secondary = rgba(if dark { 0xe3eaff12 } else { 0x3542630d }).into();
            colors.secondary_hover = hover;
            colors.secondary_active = pressed;
            colors.secondary_foreground = colors.foreground;
            colors.accent = hover;
            colors.accent_foreground = colors.foreground;
            colors.button = colors.secondary;
            colors.button_foreground = colors.foreground;
            colors.button_hover = hover;
            colors.button_active = pressed;
            colors.button_secondary = colors.secondary;
            colors.button_secondary_foreground = colors.foreground;
            colors.button_secondary_hover = hover;
            colors.button_secondary_active = pressed;
            colors.button_primary = accent;
            (colors.button_primary_hover, colors.button_primary_active) = filled_feedback(accent);
            colors.button_primary_foreground = tone(dark, 0xffffff, 0x201f41);
            (colors.button_danger_hover, colors.button_danger_active) =
                filled_feedback(colors.button_danger);
            (colors.button_warning_hover, colors.button_warning_active) =
                filled_feedback(colors.button_warning);
            (colors.button_success_hover, colors.button_success_active) =
                filled_feedback(colors.button_success);
            (colors.button_info_hover, colors.button_info_active) =
                filled_feedback(colors.button_info);
            colors.muted = colors.secondary_hover;
            colors.skeleton = rgba(if dark { 0xd0dbff2a } else { 0x313c632e }).into();
            colors.tab_foreground = colors.muted_foreground;
            colors.tab_active_foreground = colors.foreground;
            colors.table_head =
                colors
                    .secondary_hover
                    .blend(accent.opacity(if dark { 0.11 } else { 0.08 }));
            colors.table_head_foreground = colors.foreground;
            theme.tokens.background = transparent_black().into();
            let editor = &mut Arc::make_mut(&mut theme.highlight_theme).style;
            editor.editor_gutter_background =
                Some(rgba(if dark { 0x0b0e1f50 } else { 0x3137630a }).into());
            editor.editor_active_line = None;
            if !dark {
                let syntax = &mut editor.syntax;
                for (style, color) in [
                    (&mut syntax.keyword, 0x574cba),
                    (&mut syntax.constructor, 0x574cba),
                    (&mut syntax.type_, 0x235cab),
                    (&mut syntax.function, 0x235cab),
                    (&mut syntax.property, 0x203b61),
                    (&mut syntax.comment, 0x51607f),
                    (&mut syntax.comment_doc, 0x51607f),
                    (&mut syntax.string, 0x007556),
                    (&mut syntax.string_escape, 0x007556),
                    (&mut syntax.string_regex, 0x007556),
                    (&mut syntax.number, 0x93571a),
                    (&mut syntax.boolean, 0xb53754),
                    (&mut syntax.constant, 0xb53754),
                ] {
                    if let Some(style) = style {
                        style.color = Some(rgb(color).into());
                    }
                }
            }
            editor.syntax.preproc = editor.syntax.keyword;
        });

        self.sync_window_backdrop(window, cx);
    }
}

/// Applies Windows 11 native DWM System Acrylic (`DWMSBT_TRANSIENTWINDOW`) and
/// synced `DWMWA_USE_IMMERSIVE_DARK_MODE`.
///
/// Intentionally does *not* call `DwmExtendFrameIntoClientArea(-1)`: GPUI
/// creates a `WS_EX_NOREDIRECTIONBITMAP` DirectComposition window where
/// `DWMWA_SYSTEMBACKDROP_TYPE` already paints across the entire client area,
/// whereas extending the non-client frame with `-1` margins causes DWM to
/// render ghost native caption buttons (`- ❐ ×`) behind GPUI's custom title
/// bar buttons. Returns `true` when the native Win11 DWM backdrop API succeeded
/// (or when no Win32 HWND is attached, e.g. in tests), and `false` if
/// unsupported on this OS build.
#[cfg(windows)]
fn apply_windows_backdrop(window: &Window, frosted_glass: bool, dark: bool) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::{
        Foundation::HWND,
        Graphics::Dwm::{
            DWMSBT_NONE, DWMSBT_TRANSIENTWINDOW, DWMWA_SYSTEMBACKDROP_TYPE,
            DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
        },
    };
    use windows::core::BOOL;

    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return true;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return true;
    };
    let hwnd = HWND(raw.hwnd.get() as *mut core::ffi::c_void);
    let dark_mode = BOOL::from(dark);

    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        );

        let backdrop = if frosted_glass {
            DWMSBT_TRANSIENTWINDOW
        } else {
            DWMSBT_NONE
        };
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            &backdrop as *const _ as _,
            std::mem::size_of_val(&backdrop) as u32,
        )
        .is_ok()
    }
}

fn tone(dark: bool, light: u32, night: u32) -> Hsla {
    rgb(if dark { night } else { light }).into()
}

pub(super) struct Surfaces {
    pub(super) sidebar: Hsla,
    pub(super) content: Hsla,
    pub(super) edge: Hsla,
    pub(super) line: Hsla,
    pub(super) over: Hsla,
    pub(super) on: Hsla,
    pub(super) tint: Hsla,
    pub(super) accent_edge: Hsla,
    pub(super) inset: Hsla,
    pub(super) composer: Hsla,
    pub(super) card: Hsla,
    pub(super) bubble: Hsla,
    pub(super) preview: Hsla,
    pub(super) terminal: Hsla,
    pub(super) floating: Hsla,
    pub(super) top_pill: Hsla,
    pub(super) soft: Hsla,
    pub(super) sub: Hsla,
    pub(super) mut_fg: Hsla,
    pub(super) tab_inactive_fg: Hsla,
    pub(super) tab_active_fg: Hsla,
    pub(super) tab_active_bg: Hsla,
    pub(super) tab_active_border: Hsla,
    pub(super) tab_active_agent: Hsla,
    pub(super) inspect_active_bg: Hsla,
    pub(super) positive: Hsla,
    pub(super) positive_badge_fg: Hsla,
    pub(super) negative: Hsla,
    pub(super) warning: Hsla,
    pub(super) info: Hsla,
}

impl Surfaces {
    pub(super) fn new(cx: &App) -> Self {
        Self::for_mode(true, cx)
    }

    pub(super) fn for_mode(frosted_glass: bool, cx: &App) -> Self {
        let theme = cx.theme();
        let dark = theme.is_dark();
        let accent = theme.ring;
        let glass = |light, night| Hsla::from(rgba(if dark { night } else { light }));
        let soft = tone(dark, 0x35405f, 0xd7daed);
        let sub = tone(dark, 0x51607f, 0xadb4d0);
        let mut_fg = tone(dark, 0x65718b, 0x929bb9);
        let line = glass(0x31376324, 0xd0dbff24);
        let over = glass(0x3542630c, 0xe3eaff12);
        let on = glass(0x49578d1e, 0xe3eaff20);
        let sidebar = if frosted_glass {
            glass(0xf5f7ff9a, 0x12162da8)
        } else {
            tone(dark, 0xeef1fb, 0x171b31)
        };
        let content = if frosted_glass {
            glass(0xfcfcffeb, 0x131629df)
        } else {
            tone(dark, 0xfcfcff, 0x131629)
        };
        Self {
            sidebar,
            content,
            edge: glass(0xffffffc8, 0xe0e5ff38),
            line,
            over,
            on,
            tint: accent.opacity(if dark { 0.16 } else { 0.14 }),
            accent_edge: accent.opacity(if dark { 0.25 } else { 0.24 }),
            inset: glass(0xebecf7ba, 0x0b0e1f78),
            composer: if dark {
                Hsla::from(rgba(0x181c33d8)).blend(accent.opacity(0.04))
            } else {
                Hsla::from(rgba(0xffffffdc)).blend(accent.opacity(0.02))
            },
            card: if dark {
                rgba(0x1b1f38c8).into()
            } else {
                rgba(0xf4f6fdcc).into()
            },
            bubble: if dark {
                Hsla::from(rgba(0x23264580)).blend(accent.opacity(0.24))
            } else {
                tone(false, 0xf0f1fc, 0x26294a).blend(accent.opacity(0.20))
            },
            preview: glass(0xf8f9fcd8, 0x161a30ef),
            terminal: tone(dark, 0xf5f7fd, 0x101325),
            floating: tone(dark, 0xe7ecf8, 0x252a42),
            top_pill: if dark { over } else { rgba(0xffffff7a).into() },
            soft,
            sub,
            mut_fg,
            // Preserve the last-revised low-luminance session tab palette.
            tab_inactive_fg: sub.blend(mut_fg.opacity(0.25)),
            tab_active_fg: soft.blend(sub.opacity(0.28)),
            tab_active_bg: if dark { over } else { rgba(0x46568113).into() },
            tab_active_border: line.opacity(0.54),
            tab_active_agent: accent.blend(sub.opacity(0.32)),
            inspect_active_bg: if dark { on } else { rgba(0xffffffb8).into() },
            positive: tone(dark, 0x007556, 0x72ddbe),
            positive_badge_fg: tone(dark, 0x005f49, 0x72ddbe),
            negative: tone(dark, 0xb53754, 0xff99ae),
            warning: tone(dark, 0x93571a, 0xefbc87),
            info: tone(dark, 0x235cab, 0x8dcaff),
        }
    }

    pub(super) fn pane_shadow(cx: &App) -> Vec<BoxShadow> {
        let dark = cx.theme().is_dark();
        vec![BoxShadow {
            color: rgba(if dark { 0x080f2336 } else { 0x15244914 }).into(),
            offset: point(px(0.), px(6.)),
            blur_radius: px(20.),
            spread_radius: px(0.),
            inset: false,
        }]
    }
}

pub(super) fn markdown_inline_code_style(cx: &App) -> StyleRefinement {
    let dark = cx.theme().is_dark();
    let accent = cx.theme().ring;
    StyleRefinement::default()
        .text_color(accent)
        .bg(accent.opacity(if dark { 0.13 } else { 0.10 }))
        .border_1()
        .border_color(accent.opacity(if dark { 0.24 } else { 0.20 }))
        .rounded(px(5.))
        .px(px(4.))
}

pub(super) fn markdown_list_style(cx: &App) -> StyleRefinement {
    let dark = cx.theme().is_dark();
    let accent = cx.theme().ring;
    StyleRefinement::default().text_color(accent.opacity(if dark { 0.82 } else { 0.78 }))
}

pub(super) fn markdown_blockquote_style(cx: &App) -> StyleRefinement {
    let dark = cx.theme().is_dark();
    let accent = cx.theme().ring;
    StyleRefinement::default()
        .border_l(px(3.))
        .border_color(accent.opacity(if dark { 0.72 } else { 0.68 }))
        .bg(accent.opacity(if dark { 0.075 } else { 0.055 }))
        .rounded_r(px(8.))
        .py_1p5()
        .pr_3()
}

pub(super) fn markdown_table_head_style(cx: &App) -> StyleRefinement {
    let dark = cx.theme().is_dark();
    let accent = cx.theme().ring;
    StyleRefinement::default()
        .bg(cx.theme().table_head)
        .border_color(accent.opacity(if dark { 0.26 } else { 0.22 }))
}

pub(super) fn markdown_accent(
    view: gpui::component::text::TextView,
    cx: &App,
) -> gpui::component::text::TextView {
    view.inline_code_style(markdown_inline_code_style(cx))
        .list_style(markdown_list_style(cx))
        .blockquote_style(markdown_blockquote_style(cx))
}

#[cfg(test)]
mod tests {
    use super::{
        Accent, Appearance, ThemeChoice, markdown_blockquote_style, markdown_inline_code_style,
        markdown_list_style, markdown_table_head_style,
    };
    use gpui::{Context, IntoElement, Render, TestAppContext, Window, div};

    #[gpui::test]
    fn markdown_accent_styles_track_active_accent_in_light_and_dark_themes(
        cx: &mut TestAppContext,
    ) {
        struct Empty;
        impl Render for Empty {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        cx.update(gpui::init);
        let (_, cx) = cx.add_window_view(|_, _| Empty);

        for (theme, accent) in [
            (ThemeChoice::Dark, Accent::Emerald),
            (ThemeChoice::Light, Accent::Blue),
        ] {
            cx.update(|window, cx| {
                Appearance {
                    theme,
                    accent,
                    ..Appearance::default()
                }
                .apply(window, cx);

                let expected = accent.color(theme == ThemeChoice::Dark);
                let inline = markdown_inline_code_style(cx);
                let list = markdown_list_style(cx);
                let quote = markdown_blockquote_style(cx);
                let head = markdown_table_head_style(cx);

                assert_eq!(inline.text.color, Some(expected));
                assert!(inline.background.is_some());
                assert!(inline.border_color.is_some());
                assert!(list.text.color.is_some());
                assert!(quote.border_color.is_some());
                assert!(quote.background.is_some());
                assert!(head.background.is_some());
                assert!(head.border_color.is_some());
            });
        }
    }

    #[gpui::test]
    fn appearance_applies_mono_font_or_follows_global_font(cx: &mut TestAppContext) {
        use gpui::component::ActiveTheme;

        struct Empty;
        impl Render for Empty {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        cx.update(gpui::init);
        let (_, cx) = cx.add_window_view(|_, _| Empty);

        // 旧配置省略 mono_font 时自动跟随全局字体
        let legacy: Appearance = serde_json::from_str(
            r#"{"theme":"dark","accent":"fuchsia","font":"Maple Mono NF CN","size":15}"#,
        )
        .unwrap();
        assert_eq!(legacy.mono_font, None);
        assert_eq!(legacy.resolved_mono_font(), "Maple Mono NF CN");

        cx.update(|window, cx| {
            legacy.apply(window, cx);
            assert_eq!(cx.theme().font_family.as_ref(), "Maple Mono NF CN");
            assert_eq!(cx.theme().mono_font_family.as_ref(), "Maple Mono NF CN");
            assert_eq!(cx.theme().mono_font_size, gpui::px(14.));

            let explicit = Appearance {
                mono_font: Some("JetBrains Mono".to_owned()),
                ..legacy.clone()
            };
            explicit.apply(window, cx);
            assert_eq!(cx.theme().font_family.as_ref(), "Maple Mono NF CN");
            assert_eq!(cx.theme().mono_font_family.as_ref(), "JetBrains Mono");
        });
    }
}
