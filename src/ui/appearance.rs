use super::*;
use serde::{Deserialize, Serialize};

pub(super) const DEFAULT_FONT: &str = "Microsoft YaHei UI";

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
    Blue,
    Teal,
    Rose,
    Amber,
}

impl Accent {
    pub(super) fn color(self, dark: bool) -> Hsla {
        let (light, night) = match self {
            Self::Violet => (0x5445a7, 0xb5a8f8),
            Self::Blue => (0x245b9b, 0x8abaee),
            Self::Teal => (0x216c62, 0x78c8b7),
            Self::Rose => (0x923e60, 0xe6a5bf),
            Self::Amber => (0x81561c, 0xe0b47d),
        };
        rgb(if dark { night } else { light }).into()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Appearance {
    pub(super) theme: ThemeChoice,
    pub(super) accent: Accent,
    pub(super) font: String,
    pub(super) size: u8,
    #[serde(default = "frosted_glass_default")]
    pub(super) frosted_glass: bool,
}

fn frosted_glass_default() -> bool {
    true
}

impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::System,
            accent: Accent::Violet,
            font: DEFAULT_FONT.to_owned(),
            size: 14,
            frosted_glass: frosted_glass_default(),
        }
    }
}

impl Appearance {
    pub(super) fn background_appearance(&self) -> WindowBackgroundAppearance {
        if self.frosted_glass {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        }
    }

    pub(super) fn window_color_for(frosted_glass: bool, cx: &App) -> Hsla {
        let dark = cx.theme().is_dark();
        if frosted_glass {
            rgba(if dark { 0x151820bf } else { 0xc7cfda98 }).into()
        } else {
            Self::window_base(cx)
        }
    }

    pub(super) fn window_color(&self, cx: &App) -> Hsla {
        Self::window_color_for(self.frosted_glass, cx)
    }

    pub(super) fn window_base(cx: &App) -> Hsla {
        tone(cx.theme().is_dark(), 0xc8ced7, 0x151820)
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
        window.set_rem_size(rem_size);

        Theme::update(cx, |theme| {
            theme.font_family = self.font.clone().into();
            theme.font_size = rem_size;
            let colors = &mut theme.colors;
            colors.foreground = tone(dark, 0x24242b, 0xe6e7ee);
            colors.muted_foreground = tone(dark, 0x484a54, 0xacb0bf);
            colors.border = tone(dark, 0x24242b, 0xe6e7ee).opacity(if dark { 0.18 } else { 0.14 });
            colors.input = colors.border;
            colors.ring = accent;
            colors.caret = accent;
            colors.selection = accent.opacity(0.26);
            colors.link = accent;
            colors.link_hover = accent;
            colors.link_active = accent;
            colors.popover = tone(dark, 0xe4e8f0, 0x30343e).opacity(if dark { 1. } else { 0.95 });
            colors.popover_foreground = colors.foreground;
            let hover = colors.foreground.opacity(0.07);
            let pressed = colors.foreground.opacity(0.12);
            let filled_feedback = |base: Hsla| {
                (
                    base.blend(gpui::black().opacity(0.06)),
                    base.blend(gpui::black().opacity(0.12)),
                )
            };
            colors.primary = if dark {
                accent
            } else {
                Hsla::from(rgb(0x353743)).blend(accent.opacity(0.44))
            };
            (colors.primary_hover, colors.primary_active) = filled_feedback(colors.primary);
            colors.primary_foreground = tone(dark, 0xf6f7fb, 0x1e1b29);
            colors.secondary = rgba(if dark { 0xd7ddf014 } else { 0xe3e6ed20 }).into();
            colors.secondary_hover = hover;
            colors.secondary_active = accent.opacity(if dark { 0.24 } else { 0.20 });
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
            colors.button_primary_foreground = tone(dark, 0xffffff, 0x1e1b29);
            (colors.button_danger_hover, colors.button_danger_active) =
                filled_feedback(colors.button_danger);
            (colors.button_warning_hover, colors.button_warning_active) =
                filled_feedback(colors.button_warning);
            (colors.button_success_hover, colors.button_success_active) =
                filled_feedback(colors.button_success);
            (colors.button_info_hover, colors.button_info_active) =
                filled_feedback(colors.button_info);
            colors.muted = colors.secondary_hover;
            colors.tab_foreground = colors.muted_foreground;
            colors.tab_active_foreground = colors.foreground;
            colors.table_head = colors.secondary_hover;
            colors.table_head_foreground = colors.foreground;
            theme.tokens.background = transparent_black().into();
            let editor = &mut Arc::make_mut(&mut theme.highlight_theme).style;
            editor.editor_gutter_background =
                Some(colors.foreground.opacity(if dark { 0.06 } else { 0.09 }));
            editor.editor_active_line = None;
            if !dark {
                let syntax = &mut editor.syntax;
                for (style, color) in [
                    (&mut syntax.keyword, 0x42286d),
                    (&mut syntax.constructor, 0x42286d),
                    (&mut syntax.type_, 0x493067),
                    (&mut syntax.function, 0x18366b),
                    (&mut syntax.property, 0x203b61),
                    (&mut syntax.comment, 0x373c47),
                    (&mut syntax.comment_doc, 0x373c47),
                    (&mut syntax.string, 0x19442f),
                    (&mut syntax.string_escape, 0x19442f),
                    (&mut syntax.string_regex, 0x19442f),
                    (&mut syntax.number, 0x5b300b),
                    (&mut syntax.boolean, 0x612b36),
                    (&mut syntax.constant, 0x612b36),
                ] {
                    if let Some(style) = style {
                        style.color = Some(rgb(color).into());
                    }
                }
            }
            editor.syntax.preproc = editor.syntax.keyword;
        });
    }
}

fn tone(dark: bool, light: u32, night: u32) -> Hsla {
    rgb(if dark { night } else { light }).into()
}

pub(super) struct Surfaces {
    pub(super) sidebar: Hsla,
    pub(super) content: Hsla,
    pub(super) card: Hsla,
    pub(super) bubble: Hsla,
    pub(super) preview: Hsla,
    pub(super) terminal: Hsla,
    pub(super) floating: Hsla,
    pub(super) positive: Hsla,
    pub(super) negative: Hsla,
    pub(super) warning: Hsla,
}

impl Surfaces {
    pub(super) fn new(cx: &App) -> Self {
        let theme = cx.theme();
        let dark = theme.is_dark();
        let glass = |light, night| Hsla::from(rgba(if dark { night } else { light }));
        Self {
            sidebar: glass(0xe6ebf33e, 0x2c303958),
            content: glass(0xffffff53, 0x33374454),
            card: glass(0xd6d8e04d, 0x43485670),
            bubble: tone(dark, 0xe4e8f0, 0x292d36).blend(theme.ring.opacity(if dark {
                0.32
            } else {
                0.38
            })),
            preview: glass(0xf8f9fcce, 0x232630ef),
            terminal: tone(dark, 0xf5f7fb, 0x171a22),
            floating: tone(dark, 0xb7bdc6, 0x3f4452),
            positive: tone(dark, 0x24704b, 0x85caaa),
            negative: tone(dark, 0xa5363d, 0xf2a1a5),
            warning: tone(dark, 0x81561c, 0xe0b47d),
        }
    }
}
