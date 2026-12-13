use super::*;
use anyhow::{Context as _, Result};
use gpui::component::{
    menu::DropdownMenu,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    switch::Switch,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write, path::Path};

mod providers;
use providers::{ProviderCard, ProviderPreferences};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    General,
    #[default]
    Appearance,
    Notifications,
    Providers,
    About,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SendKey {
    #[default]
    Enter,
    ControlEnter,
}

impl SendKey {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Enter => "Enter",
            Self::ControlEnter => "Ctrl+Enter",
        }
    }

    pub(super) fn newline_hint(self) -> &'static str {
        match self {
            Self::Enter => "按 Shift+Enter 换行。",
            Self::ControlEnter => "按 Enter 换行。",
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct General {
    #[serde(default)]
    pub send_key: SendKey,
    #[serde(default)]
    pub compact_mode: bool,
    #[serde(default)]
    pub escape_stops_agent: bool,
    #[serde(default = "default_true")]
    pub desktop_notifications: bool,
    #[serde(default = "default_true")]
    pub notification_sound: bool,
    #[serde(default = "default_true")]
    pub notify_on_complete: bool,
    #[serde(default = "default_true")]
    pub notify_on_approval: bool,
    #[serde(default = "default_true")]
    pub notify_on_question: bool,
}

impl Default for General {
    fn default() -> Self {
        Self {
            send_key: SendKey::default(),
            compact_mode: false,
            escape_stops_agent: false,
            desktop_notifications: true,
            notification_sound: true,
            notify_on_complete: true,
            notify_on_approval: true,
            notify_on_question: true,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct SidebarWidths {
    pub left: f32,
    pub right: BTreeMap<PathBuf, f32>,
}

impl Default for SidebarWidths {
    fn default() -> Self {
        Self {
            left: LEFT_SIDEBAR_WIDTH,
            right: BTreeMap::new(),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Preferences {
    #[serde(flatten)]
    appearance: Appearance,
    #[serde(default)]
    general: General,
    #[serde(default)]
    sidebar_widths: SidebarWidths,
    #[serde(default)]
    providers: ProviderPreferences,
}

impl Preferences {
    fn load(path: &Path) -> Result<Self> {
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let mut preferences: Self = crate::command::read_json(path).context("无法读取设置")?;
        preferences.appearance.size = preferences.appearance.size.clamp(12, 18);
        Ok(preferences)
    }

    fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("设置文件缺少目录")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(file.as_file_mut(), self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(path).context("无法写入设置")?;
        Ok(())
    }
}

pub(super) struct Settings {
    page: Page,
    pub(super) open: bool,
    pub(super) appearance: Appearance,
    pub(super) general: General,
    pub(super) sidebar_widths: SidebarWidths,
    providers: ProviderPreferences,
    provider_cards: [ProviderCard; 2],
    file: PathBuf,
    error: Option<String>,
    pub(super) focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    fonts: Entity<SelectState<SearchableVec<String>>>,
}

impl Settings {
    pub(super) fn new(dir: &std::path::Path, w: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let file = dir.join("settings.json");
        let (preferences, error) = match Preferences::load(&file) {
            Ok(value) => (value, None),
            Err(error) => (Preferences::default(), Some(format!("{error:#}"))),
        };
        let Preferences {
            mut appearance,
            general,
            sidebar_widths,
            providers,
        } = preferences;
        let mut families = cx.text_system().all_font_names();
        families.sort_unstable_by_key(|name| name.to_lowercase());
        families.dedup();
        if !families.contains(&appearance.font) {
            appearance.font = DEFAULT_FONT.to_owned();
        }
        let selected = families.iter().position(|name| name == &appearance.font);
        let fonts = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(families),
                selected.map(IndexPath::new),
                w,
                cx,
            )
            .searchable(true)
        });
        cx.subscribe_in(&fonts, w, |workspace, _, event, w, cx| {
            if let SelectEvent::Confirm(Some(font)) = event {
                let mut appearance = workspace.settings.appearance.clone();
                appearance.font = font.clone();
                workspace.settings.update(appearance, w, cx);
            }
        })
        .detach();
        w.set_background_appearance(appearance.background_appearance());
        appearance.apply(w, cx);
        Self {
            page: Page::Appearance,
            open: false,
            appearance,
            general,
            sidebar_widths,
            providers,
            provider_cards: Default::default(),
            file,
            error,
            focus: cx.focus_handle(),
            previous_focus: None,
            fonts,
        }
    }

    fn save(&self, appearance: Appearance, general: General) -> Result<()> {
        Preferences {
            appearance,
            general,
            sidebar_widths: self.sidebar_widths.clone(),
            providers: self.providers,
        }
        .save(&self.file)
    }

    pub(super) fn save_sidebar_widths(&mut self) {
        self.error = self
            .save(self.appearance.clone(), self.general)
            .err()
            .map(|error| format!("保存设置失败 · {error:#}"));
    }

    pub(super) fn update(
        &mut self,
        appearance: Appearance,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        if let Err(error) = self.save(appearance.clone(), self.general) {
            self.error = Some(format!("保存设置失败 · {error:#}"));
            self.fonts.update(cx, |fonts, cx| {
                fonts.set_selected_value(&self.appearance.font, w, cx);
            });
        } else {
            self.error = None;
            if self.appearance.frosted_glass != appearance.frosted_glass {
                w.set_background_appearance(appearance.background_appearance());
            }
            self.appearance = appearance;
            self.appearance.apply(w, cx);
        }
        cx.notify();
    }
}

impl Workspace {
    pub(super) fn cli_settings(
        &mut self,
        action: yi_code::cli::Settings,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value> {
        use anyhow::{bail, ensure};
        use serde_json::{Value, from_value, json};
        if let yi_code::cli::Settings::Set { key, value } = action {
            let value = serde_json::from_str(&value).unwrap_or(Value::String(value));
            let mut appearance = self.settings.appearance.clone();
            let mut general = self.settings.general;
            match key.as_str() {
                "theme" => appearance.theme = from_value(value)?,
                "accent" => appearance.accent = from_value(value)?,
                "font" => appearance.font = from_value(value)?,
                "size" => {
                    appearance.size = from_value(value)?;
                    ensure!(
                        (12..=18).contains(&appearance.size),
                        "字号需要在 12 至 18 之间"
                    );
                }
                "frosted_glass" => appearance.frosted_glass = from_value(value)?,
                "send_key" => general.send_key = from_value(value)?,
                "compact_mode" => general.compact_mode = from_value(value)?,
                "escape_stops_agent" => general.escape_stops_agent = from_value(value)?,
                "desktop_notifications" => general.desktop_notifications = from_value(value)?,
                "notification_sound" => general.notification_sound = from_value(value)?,
                "notify_on_complete" => general.notify_on_complete = from_value(value)?,
                "notify_on_approval" => general.notify_on_approval = from_value(value)?,
                "notify_on_question" => general.notify_on_question = from_value(value)?,
                "left_sidebar_width" | "right_sidebar_width" => {
                    let width = from_value::<Option<f32>>(value)?;
                    let viewport = f32::from(w.viewport_size().width);
                    let (side, min, max) = if key == "left_sidebar_width" {
                        (
                            SidebarSide::Left,
                            LEFT_SIDEBAR_MIN,
                            Self::left_sidebar_max(viewport, self.panels.open),
                        )
                    } else {
                        ensure!(self.view.work_dir.is_some(), "请先选中工作区");
                        let left = if self.left_sidebar_open {
                            self.left_sidebar_width(viewport, true) + SIDEBAR_HANDLE
                        } else {
                            0.
                        };
                        (
                            SidebarSide::Right,
                            RIGHT_SIDEBAR_MIN,
                            Self::right_sidebar_max(viewport, left),
                        )
                    };
                    let previous = self.settings.sidebar_widths.clone();
                    self.settings.error = None;
                    self.set_sidebar_width(side, width.map(|width| width.clamp(min, max)));
                    if self.settings.error.is_some() {
                        self.settings.sidebar_widths = previous;
                    }
                }
                _ => bail!("未知设置项：{key}"),
            }
            if self.settings.appearance != appearance {
                self.settings.update(appearance, w, cx);
                self.settings.fonts.update(cx, |fonts, cx| {
                    fonts.set_selected_value(&self.settings.appearance.font, w, cx)
                });
            } else if matches!(
                key.as_str(),
                "send_key"
                    | "compact_mode"
                    | "escape_stops_agent"
                    | "desktop_notifications"
                    | "notification_sound"
                    | "notify_on_complete"
                    | "notify_on_approval"
                    | "notify_on_question"
            ) {
                self.update_general(general, w, cx);
            }
            if let Some(error) = &self.settings.error {
                bail!("{error}");
            }
        }
        Ok(
            json!({"appearance": self.settings.appearance, "general": self.settings.general, "sidebar_widths": self.settings.sidebar_widths}),
        )
    }

    fn update_general(&mut self, general: General, w: &mut Window, cx: &mut Context<Self>) {
        match self
            .settings
            .save(self.settings.appearance.clone(), general)
        {
            Ok(()) => {
                if general.compact_mode != self.settings.general.compact_mode {
                    self.chats.reset_activity_expansion();
                }
                self.settings.general = general;
                self.settings.error = None;
                self.chats.set_send_key(general.send_key, w, cx);
            }
            Err(error) => self.settings.error = Some(format!("保存设置失败 · {error:#}")),
        }
        cx.notify();
    }

    fn open_settings(&mut self, page: Option<Page>, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(page) = page {
            self.settings.page = page;
        }
        self.settings.previous_focus = w.focused(cx);
        self.settings.open = true;
        self.settings.focus.focus(w, cx);
        if self.settings.page == Page::Providers {
            self.refresh_providers(cx);
        }
        cx.notify();
    }

    pub(super) fn open_settings_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(None, w, cx);
    }

    pub(super) fn open_providers_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::Providers), w, cx);
    }

    fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings.open = false;
        self.settings
            .previous_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(w, cx);
        cx.notify();
    }

    pub(super) fn settings_page(&self, cx: &Context<Self>) -> Div {
        use gpui::assets::IconName;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        col()
            .size_full()
            .bg(self.settings.appearance.window_backdrop(cx))
            .font_family(cx.theme().font_family.clone())
            .text_size(rems(0.875))
            .text_color(cx.theme().foreground)
            .key_context("YiSettings")
            .track_focus(&self.settings.focus)
            .on_action(cx.listener(|s, _: &CloseSettings, w, cx| s.close_settings(w, cx)))
            .child(window_title_bar(
                AppTitleBar::new().child(
                    row()
                        .occlude()
                        .gap_2()
                        .child(
                            Button::new("settings-back")
                                .ghost()
                                .size(px(32.))
                                .rounded(px(9.))
                                .icon(IconName::ArrowLeft)
                                .accessibility_label("返回工作区")
                                .tooltip("返回工作区（Esc / Ctrl+,）")
                                .on_click(cx.listener(|s, _, w, cx| s.close_settings(w, cx))),
                        )
                        .child(heading("设置").text_sm()),
                ),
            ))
            .child(
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .px(px(PANEL_GAP))
                    .pb(px(PANEL_GAP))
                    .gap(px(PANEL_GAP))
                    .child(
                        col()
                            .w(px(204.))
                            .flex_shrink_0()
                            .p_3()
                            .gap_1()
                            .rounded(PANE_RADIUS)
                            .border_1()
                            .border_color(surfaces.edge)
                            .shadow(Surfaces::pane_shadow(cx))
                            .bg(surfaces.sidebar)
                            .children(
                                [
                                    (Page::General, "通用", IconName::Settings),
                                    (Page::Appearance, "外观", IconName::Palette),
                                    (Page::Notifications, "通知", IconName::Bell),
                                    (Page::Providers, "供应商", IconName::Cable),
                                    (Page::About, "关于", IconName::Info),
                                ]
                                .into_iter()
                                .enumerate()
                                .map(|(i, (page, name, icon))| {
                                    let active = self.settings.page == page;
                                    Button::new(("settings-menu", i))
                                        .ghost()
                                        .w_full()
                                        .px_3()
                                        .h(px(38.))
                                        .rounded(px(10.))
                                        .border_1()
                                        .border_color(if active {
                                            surfaces.accent_edge
                                        } else {
                                            transparent_black()
                                        })
                                        .when(active, |b| {
                                            b.bg(surfaces.tint).font_weight(FontWeight::MEDIUM)
                                        })
                                        .icon(Icon::new(icon).text_color(if active {
                                            cx.theme().ring
                                        } else {
                                            surfaces.sub
                                        }))
                                        .accessibility_label(name)
                                        .child(div().flex_1().child(name))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.settings.page = page;
                                            if page == Page::Providers {
                                                s.refresh_providers(cx);
                                            }
                                            cx.notify();
                                        }))
                                }),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .rounded(PANE_RADIUS)
                            .border_1()
                            .border_color(surfaces.edge)
                            .shadow(Surfaces::pane_shadow(cx))
                            .overflow_hidden()
                            .bg(surfaces.content)
                            .child(
                                scroll_edges::VerticalScroll::new(
                                    col()
                                        .id(("settings-content", self.settings.page as usize))
                                        .p_6()
                                        .child(match self.settings.page {
                                            Page::General => self.general_options(cx),
                                            Page::Appearance => self.appearance_options(cx),
                                            Page::Notifications => self.notification_options(cx),
                                            Page::Providers => self.provider_options(cx),
                                            Page::About => self.about(cx),
                                        }),
                                )
                                .flex_1(),
                            ),
                    ),
            )
    }

    fn general_options(&self, cx: &Context<Self>) -> Div {
        let general = self.settings.general;
        let weak = cx.weak_entity();
        let key = Button::new("settings-send-key")
            .min_w(px(136.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .label(general.send_key.label())
            .accessibility_label(format!("发送消息的按键 · {}", general.send_key.label()))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for key in [SendKey::Enter, SendKey::ControlEnter] {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(key.label())
                            .checked(general.send_key == key)
                            .on_click(move |_, w, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    let mut general = s.settings.general;
                                    general.send_key = key;
                                    s.update_general(general, w, cx);
                                });
                            }),
                    );
                }
                menu
            });
        let compact = Switch::new("settings-compact-mode")
            .accessibility_label("紧凑模式")
            .checked(general.compact_mode)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.compact_mode = *enabled;
                s.update_general(general, w, cx);
            }));
        let escape = Switch::new("settings-escape-stops-agent")
            .accessibility_label("按 Escape 停止智能体")
            .checked(general.escape_stops_agent)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.escape_stops_agent = *enabled;
                s.update_general(general, w, cx);
            }));
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading("通用"))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row_with_hint(
                        "发送消息的按键",
                        general.send_key.newline_hint(),
                        key,
                        cx,
                    ))
                    .child(
                        option_row_with_hint("紧凑模式", "默认折叠思考过程和工具。", compact, cx)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            "按 Escape 停止智能体",
                            "未打开对话框或菜单时生效。",
                            escape,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
    }

    fn notification_options(&self, cx: &Context<Self>) -> Div {
        let general = self.settings.general;
        let desktop_notifications = Switch::new("settings-desktop-notifications")
            .accessibility_label("后台桌面提醒")
            .checked(general.desktop_notifications)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.desktop_notifications = *enabled;
                s.update_general(general, w, cx);
            }));
        let notification_sound = Switch::new("settings-notification-sound")
            .accessibility_label("提醒提示音")
            .checked(general.notification_sound)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notification_sound = *enabled;
                s.update_general(general, w, cx);
            }));
        let notify_complete = Switch::new("settings-notify-complete")
            .accessibility_label("本轮回复完成时提醒")
            .checked(general.notify_on_complete)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notify_on_complete = *enabled;
                s.update_general(general, w, cx);
            }));
        let notify_approval = Switch::new("settings-notify-approval")
            .accessibility_label("请求审批时提醒")
            .checked(general.notify_on_approval)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notify_on_approval = *enabled;
                s.update_general(general, w, cx);
            }));
        let notify_question = Switch::new("settings-notify-question")
            .accessibility_label("提问卡片出现时提醒")
            .checked(general.notify_on_question)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notify_on_question = *enabled;
                s.update_general(general, w, cx);
            }));
        let test_button = Button::new("settings-test-notification")
            .small()
            .ghost()
            .h(px(30.))
            .px_3()
            .rounded(px(8.))
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .label("发送测试提醒")
            .on_click(cx.listener(|s, _, w, cx| {
                if s.settings.general.notification_sound {
                    crate::notify::play_sound(crate::notify::AlertKind::Completed);
                }
                w.push_notification(
                    notification::Notification::info("后台通知与提示音工作正常。")
                        .title("测试提醒"),
                    cx,
                );
            }));
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading("通知"))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row_with_hint(
                        "后台桌面提醒",
                        "窗口在后台时发送系统通知；前台切到其他会话时弹出应用内提醒。",
                        desktop_notifications,
                        cx,
                    ))
                    .child(
                        option_row_with_hint(
                            "提醒提示音",
                            "触发后台提醒时播放系统提示音。",
                            notification_sound,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            "验证提醒效果",
                            "立即触发一次应用内提醒并按当前设置播放提示音。",
                            test_button,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .child(hint("触发场景", cx).font_weight(FontWeight::SEMIBOLD))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row_with_hint(
                        "本轮回复完成",
                        "智能体在后台完成回复并进入空闲时提醒。",
                        notify_complete,
                        cx,
                    ))
                    .child(
                        option_row_with_hint(
                            "请求权限审批",
                            "后台会话等待你批准命令或文件修改时提醒。",
                            notify_approval,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            "出现提问卡片",
                            "后台会话弹出需要你选择的交互问题时提醒。",
                            notify_question,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
    }

    fn appearance_options(&self, cx: &Context<Self>) -> Div {
        use gpui::assets::IconName;
        let prefs = &self.settings.appearance;
        let surfaces = Surfaces::new(cx);
        let dark = cx.theme().is_dark();
        let theme_choices = row().gap_1().children(
            [
                (ThemeChoice::System, "跟随系统", IconName::Monitor),
                (ThemeChoice::Light, "白天", IconName::Sun),
                (ThemeChoice::Dark, "黑夜", IconName::Moon),
            ]
            .into_iter()
            .map(|(theme, label, icon)| {
                let active = theme == prefs.theme;
                Button::new(("theme", theme as usize))
                    .small()
                    .ghost()
                    .h(px(34.))
                    .px_2p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if active {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(active, |b| {
                        b.bg(surfaces.tint).font_weight(FontWeight::MEDIUM)
                    })
                    .label(label)
                    .icon(Icon::new(icon).text_color(if active {
                        cx.theme().ring
                    } else {
                        surfaces.sub
                    }))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        let mut appearance = s.settings.appearance.clone();
                        appearance.theme = theme;
                        s.settings.update(appearance, w, cx);
                    }))
            }),
        );
        let accent_swatch = |accent: Accent| {
            let label = accent.label();
            let active = prefs.accent == accent;
            Button::new(("accent", accent as usize))
                .ghost()
                .size(px(32.))
                .px_0()
                .rounded_md()
                .accessibility_label(format!("主题色 · {label}"))
                .tooltip(label)
                .selected(active)
                .child(
                    row()
                        .size(px(20.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded_full()
                        .bg(accent.color(dark))
                        .when(active, |d| {
                            d.child(
                                Icon::new(IconName::Check)
                                    .with_size(px(13.))
                                    .text_color(if dark { gpui::black() } else { gpui::white() }),
                            )
                        }),
                )
                .on_click(cx.listener(move |s, _, w, cx| {
                    let mut appearance = s.settings.appearance.clone();
                    appearance.accent = accent;
                    s.settings.update(appearance, w, cx);
                }))
        };
        let accents = col().gap_1().children(Accent::ALL.chunks(6).map(|chunk| {
            row()
                .gap_1()
                .children(chunk.iter().copied().map(&accent_swatch))
        }));
        let size = prefs.size;
        let glass_switch = Switch::new("settings-frosted-glass")
            .accessibility_label("毛玻璃效果")
            .checked(prefs.frosted_glass)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut appearance = s.settings.appearance.clone();
                appearance.frosted_glass = *enabled;
                s.settings.update(appearance, w, cx);
            }));
        let weak = cx.weak_entity();
        let sizes = Button::new("settings-size")
            .min_w(px(118.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .label(format!("{size} px"))
            .accessibility_label(format!("字号 · {size} px"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for next in 12..=18 {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{next} px"))
                            .checked(size == next)
                            .on_click(move |_, w, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    let mut appearance = s.settings.appearance.clone();
                                    appearance.size = next;
                                    s.settings.update(appearance, w, cx);
                                });
                            }),
                    );
                }
                menu
            });
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading("外观"))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(surfaces.card)
                    .child(option_row("主题", theme_choices))
                    .child(
                        option_row("毛玻璃效果", glass_switch)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint("主题色", prefs.accent.label(), accents, cx)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            "字体",
                            div().w(px(226.)).child(
                                Select::new(&self.settings.fonts)
                                    .accessibility_label("界面字体")
                                    .placeholder("选择系统字体")
                                    .search_placeholder("搜索字体")
                                    .menu_max_h(px(280.)),
                            ),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row("字号", sizes)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    ),
            )
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
    }

    fn about(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::new(cx);
        let version = env!("CARGO_PKG_VERSION");
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading("关于"))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(surfaces.card)
                    .child(
                        row().py_4().gap_3().child(brand_logo(cx)).child(
                            col()
                                .gap_1()
                                .child(heading("yi-code").text_lg())
                                .child(hint("本地开发工作台", cx)),
                        ),
                    )
                    .child(
                        option_row("版本", hint(version, cx).text_sm())
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            "平台",
                            hint(format!("Windows · {}", std::env::consts::ARCH), cx).text_sm(),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            "支持的运行时",
                            hint("Codex、Antigravity、PowerShell", cx).text_sm(),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
    }
}

fn option_row(label: &'static str, control: impl IntoElement) -> Div {
    settings_row(option_label(label), control)
}

fn option_row_with_hint(
    label: &'static str,
    description: &'static str,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    settings_row(
        col()
            .gap_1()
            .child(option_label(label))
            .child(hint(description, cx)),
        control,
    )
    .min_h(px(64.))
}

fn settings_row(label: impl IntoElement, control: impl IntoElement) -> Div {
    row()
        .min_h(px(56.))
        .py_2()
        .gap_2()
        .justify_between()
        .text_sm()
        .child(label)
        .child(control)
}

fn option_label(label: &'static str) -> Stateful<Div> {
    div()
        .id(label)
        .role(Role::Label)
        .aria_label(label)
        .aria_value(label)
        .font_weight(FontWeight::MEDIUM)
        .child(label)
}
