use super::*;
use crate::shells::{DetectedShell, TerminalShell};
use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOptionCategory, SessionConfigSelectOption,
    SessionConfigSelectOptions, SessionConfigValueId,
};
use anyhow::{Context as _, Result};
use gpui::component::{
    menu::DropdownMenu,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    switch::Switch,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write, path::Path};

mod providers;
mod updates;
use providers::{ProviderCard, ProviderPreferences};
use updates::UpdateState;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    General,
    #[default]
    Appearance,
    Notifications,
    Providers,
    Shortcuts,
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
    #[serde(default)]
    pub terminal_shell: TerminalShell,
    #[serde(default = "default_true")]
    pub keep_terminals_in_background: bool,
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
            terminal_shell: TerminalShell::default(),
            keep_terminals_in_background: true,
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

pub(super) use crate::store::DefaultThoughtLevel;

impl DefaultThoughtLevel {
    pub(super) const ALL: [Self; 7] = [
        Self::Auto,
        Self::None,
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::XHigh,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Auto => "跟随供应商默认",
            Self::None => "关闭",
            Self::Minimal => "极低",
            Self::Low => "低",
            Self::Medium => "中",
            Self::High => "高",
            Self::XHigh => "极高",
        }
    }

    pub(super) fn match_choice(
        self,
        choices: &[SessionConfigSelectOption],
    ) -> Option<SessionConfigValueId> {
        let candidates: &[&str] = match self {
            Self::Auto => return None,
            Self::None => &["none", "off", "disabled", "minimal", "low"],
            Self::Minimal => &["minimal", "low", "none"],
            Self::Low => &["low", "minimal", "medium"],
            Self::Medium => &["medium", "default", "high", "low"],
            Self::High => &["high", "xhigh", "max", "medium"],
            Self::XHigh => &["xhigh", "max", "ultra", "high"],
        };
        for target in candidates {
            if let Some(choice) = choices
                .iter()
                .find(|choice| choice.value.0.eq_ignore_ascii_case(target))
            {
                return Some(choice.value.clone());
            }
        }
        None
    }
}

pub(super) fn provider_config_key(agent: Agent) -> &'static str {
    match agent {
        Agent::AntigravityChat => "antigravity",
        Agent::CodexChat => "codex",
        Agent::OpenCodeChat => "opencode",
        Agent::CodeBuddyChat => "codebuddy",
        Agent::PiChat => "pi",
    }
}

pub(super) fn match_full_access_choice(
    choices: &[SessionConfigSelectOption],
) -> Option<SessionConfigValueId> {
    const CANDIDATES: &[&str] = &[
        "full-access",
        "full_access",
        "bypasspermissions",
        "bypass_permissions",
        "bypass",
        "yolo",
        "auto",
    ];
    for target in CANDIDATES {
        if let Some(choice) = choices
            .iter()
            .find(|choice| choice.value.0.eq_ignore_ascii_case(target))
        {
            return Some(choice.value.clone());
        }
    }
    None
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct ChatDefaults {
    #[serde(default)]
    pub default_full_access: bool,
    #[serde(default)]
    pub default_thought_level: DefaultThoughtLevel,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub default_models: BTreeMap<String, String>,
}

impl ChatDefaults {
    pub(super) fn default_model(&self, agent: Agent) -> Option<&str> {
        self.default_models
            .get(provider_config_key(agent))
            .map(String::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }

    pub(super) fn set_default_model(&mut self, agent: Agent, value: Option<String>) {
        let key = provider_config_key(agent).to_owned();
        match value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty()) {
            Some(v) => {
                self.default_models.insert(key, v);
            }
            None => {
                self.default_models.remove(&key);
            }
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
    chat_defaults: ChatDefaults,
    #[serde(default)]
    sidebar_widths: SidebarWidths,
    #[serde(default)]
    providers: ProviderPreferences,
    #[serde(default)]
    updates: crate::updater::UpdateConfig,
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
    pub(super) chat_defaults: ChatDefaults,
    pub(super) sidebar_widths: SidebarWidths,
    providers: ProviderPreferences,
    provider_cards: [ProviderCard; Agent::ALL.len()],
    updates: UpdateState,
    pub(super) codex_models_probing: bool,
    detected_shells: Vec<DetectedShell>,
    shells_scanned: bool,
    shells_scanning: bool,
    file: PathBuf,
    error: Option<String>,
    pub(super) focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    fonts: Entity<SelectState<SearchableVec<String>>>,
    mono_fonts: Entity<SelectState<SearchableVec<String>>>,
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
            chat_defaults,
            sidebar_widths,
            providers,
            updates,
        } = preferences;
        let mut families = cx.text_system().all_font_names();
        families.sort_unstable_by_key(|name| name.to_lowercase());
        families.dedup();
        if !families.contains(&appearance.font) {
            appearance.font = DEFAULT_FONT.to_owned();
        }
        if let Some(mono) = &appearance.mono_font
            && !families.contains(mono)
        {
            appearance.mono_font = families
                .contains(&DEFAULT_MONO_FONT.to_owned())
                .then(|| DEFAULT_MONO_FONT.to_owned());
        }
        let selected = families.iter().position(|name| name == &appearance.font);
        let mut mono_choices = Vec::with_capacity(families.len() + 1);
        mono_choices.push(FOLLOW_UI_FONT_LABEL.to_owned());
        mono_choices.extend(families.iter().cloned());
        let selected_mono = match appearance.mono_font.as_deref() {
            Some(name) => mono_choices.iter().position(|item| item == name),
            None => Some(0),
        };
        let fonts = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(families),
                selected.map(IndexPath::new),
                w,
                cx,
            )
            .searchable(true)
        });
        let mono_fonts = cx.new(|cx| {
            SelectState::new(
                SearchableVec::new(mono_choices),
                selected_mono.map(IndexPath::new),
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
        cx.subscribe_in(&mono_fonts, w, |workspace, _, event, w, cx| {
            if let SelectEvent::Confirm(Some(choice)) = event {
                let mut appearance = workspace.settings.appearance.clone();
                appearance.mono_font = if choice == FOLLOW_UI_FONT_LABEL {
                    None
                } else {
                    Some(choice.clone())
                };
                workspace.settings.update(appearance, w, cx);
            }
        })
        .detach();
        w.set_background_appearance(appearance.background_appearance());
        appearance.apply(w, cx);
        let updates = UpdateState::new(updates, w, cx);
        Self {
            page: Page::Appearance,
            open: false,
            appearance,
            general,
            chat_defaults,
            sidebar_widths,
            providers,
            provider_cards: Default::default(),
            updates,
            codex_models_probing: false,
            detected_shells: Vec::new(),
            shells_scanned: false,
            shells_scanning: false,
            file,
            error,
            focus: cx.focus_handle(),
            previous_focus: None,
            fonts,
            mono_fonts,
        }
    }

    fn save(&self, appearance: Appearance, general: General) -> Result<()> {
        self.save_all(appearance, general, self.chat_defaults.clone())
    }

    fn save_all(
        &self,
        appearance: Appearance,
        general: General,
        chat_defaults: ChatDefaults,
    ) -> Result<()> {
        Preferences {
            appearance,
            general,
            chat_defaults,
            sidebar_widths: self.sidebar_widths.clone(),
            providers: self.providers,
            updates: self.updates.config.clone(),
        }
        .save(&self.file)
    }

    pub(super) fn save_sidebar_widths(&mut self) {
        self.error = self
            .save(self.appearance.clone(), self.general)
            .err()
            .map(|error| format!("保存设置失败 · {error:#}"));
    }

    pub(super) fn resolve_terminal_shell(&self) -> Option<DetectedShell> {
        let preferred = self.general.terminal_shell;
        if let Ok(shell) = crate::shells::resolve_from(preferred, &self.detected_shells)
            && shell.path.is_file()
        {
            return Some(shell);
        }
        crate::shells::resolve(preferred).ok()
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
            let mono_val = self
                .appearance
                .mono_font
                .clone()
                .unwrap_or_else(|| FOLLOW_UI_FONT_LABEL.to_owned());
            self.mono_fonts.update(cx, |fonts, cx| {
                fonts.set_selected_value(&mono_val, w, cx);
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
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value> {
        use anyhow::{bail, ensure};
        use serde_json::{Value, from_value, json};
        if let yi_code::cli::Settings::Set { key, value } = action {
            let value = serde_json::from_str(&value).unwrap_or(Value::String(value));
            let mut appearance = self.settings.appearance.clone();
            let mut general = self.settings.general;
            let mut chat_defaults = self.settings.chat_defaults.clone();
            match key.as_str() {
                "theme" => appearance.theme = from_value(value)?,
                "accent" => appearance.accent = from_value(value)?,
                "font" => appearance.font = from_value(value)?,
                "mono_font" => {
                    let next: Option<String> = from_value(value)?;
                    appearance.mono_font = next
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty() && s != FOLLOW_UI_FONT_LABEL);
                }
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
                "terminal_shell" => general.terminal_shell = from_value(value)?,
                "keep_terminals_in_background" => {
                    general.keep_terminals_in_background = from_value(value)?
                }
                "desktop_notifications" => general.desktop_notifications = from_value(value)?,
                "notification_sound" => general.notification_sound = from_value(value)?,
                "notify_on_complete" => general.notify_on_complete = from_value(value)?,
                "notify_on_approval" => general.notify_on_approval = from_value(value)?,
                "notify_on_question" => general.notify_on_question = from_value(value)?,
                "default_full_access" => {
                    super::cli_commands::require_terminal_user(sender, "修改新会话默认权限")?;
                    chat_defaults.default_full_access = from_value(value)?;
                }
                "default_thought_level" => chat_defaults.default_thought_level = from_value(value)?,
                "default_models" => chat_defaults.default_models = from_value(value)?,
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
                        let left = ACTIVITY_BAR_RESERVE
                            + if self.left_sidebar_open {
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
                let mono_val = self
                    .settings
                    .appearance
                    .mono_font
                    .clone()
                    .unwrap_or_else(|| FOLLOW_UI_FONT_LABEL.to_owned());
                self.settings.mono_fonts.update(cx, |fonts, cx| {
                    fonts.set_selected_value(&mono_val, w, cx)
                });
            } else if matches!(
                key.as_str(),
                "send_key"
                    | "compact_mode"
                    | "escape_stops_agent"
                    | "terminal_shell"
                    | "keep_terminals_in_background"
                    | "desktop_notifications"
                    | "notification_sound"
                    | "notify_on_complete"
                    | "notify_on_approval"
                    | "notify_on_question"
            ) {
                self.update_general(general, w, cx);
            } else if matches!(
                key.as_str(),
                "default_full_access" | "default_thought_level" | "default_models"
            ) {
                self.update_chat_defaults(chat_defaults, cx);
            }
            if let Some(error) = &self.settings.error {
                bail!("{error}");
            }
        }
        Ok(json!({
            "appearance": self.settings.appearance,
            "general": self.settings.general,
            "chat_defaults": self.settings.chat_defaults,
            "sidebar_widths": self.settings.sidebar_widths,
        }))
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
                self.groups.input.update(cx, |input, cx| {
                    input.set_submit_on_enter(general.send_key == SendKey::Enter, cx)
                });
            }
            Err(error) => self.settings.error = Some(format!("保存设置失败 · {error:#}")),
        }
        cx.notify();
    }

    fn update_chat_defaults(&mut self, defaults: ChatDefaults, cx: &mut Context<Self>) {
        match self.settings.save_all(
            self.settings.appearance.clone(),
            self.settings.general,
            defaults.clone(),
        ) {
            Ok(()) => {
                self.settings.chat_defaults = defaults;
                self.settings.error = None;
            }
            Err(error) => self.settings.error = Some(format!("保存设置失败 · {error:#}")),
        }
        cx.notify();
    }

    pub(super) fn cache_discovered_models(
        &mut self,
        agent: Agent,
        choices: &[SessionConfigSelectOption],
        observed_speed: Option<(&SessionConfigValueId, bool)>,
        cx: &mut Context<Self>,
    ) {
        let provider = provider_config_key(agent);
        let previous: std::collections::HashMap<_, _> = self
            .ui_state
            .known_models
            .get(provider)
            .into_iter()
            .flatten()
            .filter_map(|m| Some((m.value.as_str(), m.supports_fast?)))
            .collect();
        let mapped: Vec<state_store::CachedModelChoice> = choices
            .iter()
            .map(|choice| state_store::CachedModelChoice {
                value: choice.value.0.to_string(),
                name: choice.name.clone(),
                supports_fast: if agent == Agent::CodexChat {
                    choice
                        .meta
                        .as_ref()
                        .and_then(|meta| meta.get("yi-code/fast"))
                        .and_then(|v| v.as_bool())
                } else if let Some((_, supported)) =
                    observed_speed.filter(|(current, _)| **current == choice.value)
                {
                    Some(supported)
                } else {
                    previous.get(choice.value.0.as_ref()).copied()
                },
            })
            .collect();
        if self.ui_state.set_known_models(provider, mapped) {
            self.refresh_references();
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn probe_codex_models(&mut self, cx: &mut Context<Self>) {
        if self.settings.codex_models_probing || !self.settings.can_probe_provider(Agent::CodexChat)
        {
            return;
        }
        self.settings.codex_models_probing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let probed = cx
                .background_executor()
                .spawn(async move { crate::codex_chat::probe_models() })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.settings.codex_models_probing = false;
                if let Ok(config) = probed
                    && let Some(model_opt) = config
                        .iter()
                        .find(|opt| opt.category == Some(SessionConfigOptionCategory::Model))
                    && let SessionConfigKind::Select(select) = &model_opt.kind
                {
                    let choices: Vec<SessionConfigSelectOption> = match &select.options {
                        SessionConfigSelectOptions::Ungrouped(v) => v.clone(),
                        SessionConfigSelectOptions::Grouped(g) => {
                            g.iter().flat_map(|grp| grp.options.clone()).collect()
                        }
                        _ => Vec::new(),
                    };
                    s.cache_discovered_models(Agent::CodexChat, &choices, None, cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn scan_terminal_shells(&mut self, cx: &mut Context<Self>) {
        if self.settings.shells_scanning {
            return;
        }
        self.settings.shells_scanning = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let detected = cx
                .background_executor()
                .spawn(async move { crate::shells::scan() })
                .await;
            let _ = this.update(cx, |s, cx| {
                s.settings.detected_shells = detected;
                s.settings.shells_scanned = true;
                s.settings.shells_scanning = false;
                cx.notify();
            });
        })
        .detach();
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
        } else if self.settings.page == Page::General {
            if !self.settings.shells_scanned {
                self.scan_terminal_shells(cx);
            }
            if !self
                .ui_state
                .known_models
                .contains_key(provider_config_key(Agent::CodexChat))
            {
                self.probe_codex_models(cx);
            }
        }
        cx.notify();
    }

    pub(super) fn open_settings_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(None, w, cx);
    }

    pub(super) fn open_providers_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::Providers), w, cx);
    }

    pub(super) fn open_about_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::About), w, cx);
    }

    pub(super) fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings.open = false;
        self.settings
            .previous_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(w, cx);
        self.mark_visible_session_notices_read(w);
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
                                    (Page::Shortcuts, "快捷键", IconName::Keyboard),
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
                                        .cursor_pointer()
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
                                        .child(
                                            row()
                                                .flex_1()
                                                .justify_between()
                                                .gap_2()
                                                .child(div().flex_1().child(name))
                                                .when(
                                                    page == Page::About
                                                        && self.has_available_update(),
                                                    |r| {
                                                        r.child(
                                                            div()
                                                                .size(px(6.))
                                                                .rounded_full()
                                                                .flex_shrink_0()
                                                                .bg(cx.theme().ring),
                                                        )
                                                    },
                                                ),
                                        )
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.settings.page = page;
                                            if page == Page::Providers {
                                                s.refresh_providers(cx);
                                            } else if page == Page::General {
                                                if !s.settings.shells_scanned {
                                                    s.scan_terminal_shells(cx);
                                                }
                                                if !s.ui_state.known_models.contains_key(
                                                    provider_config_key(Agent::CodexChat),
                                                ) {
                                                    s.probe_codex_models(cx);
                                                }
                                            }
                                            cx.notify();
                                        }))
                                }),
                            ),
                    )
                    .child(
                        col()
                            .relative()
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
                                            Page::Shortcuts => self.shortcuts_options(cx),
                                            Page::About => self.about(cx),
                                        }),
                                )
                                .flex_1(),
                            )
                            .children(self.notification_toast(&surfaces, cx)),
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
        let detected_shells = self.settings.detected_shells.clone();
        let scanning_shells = self.settings.shells_scanning;
        let current_shell = general.terminal_shell;
        let shell_button_label = if scanning_shells && detected_shells.is_empty() {
            "扫描本机终端中…".to_owned()
        } else if current_shell == TerminalShell::Auto {
            match detected_shells.first() {
                Some(best) => format!("自动 · {}", best.tab_title),
                None => "自动".to_owned(),
            }
        } else {
            current_shell.label().to_owned()
        };
        let shell_subtitle = if scanning_shells && detected_shells.is_empty() {
            "正在扫描本机已安装的终端程序…".to_owned()
        } else if current_shell == TerminalShell::Auto {
            match detected_shells.first() {
                Some(best) => format!(
                    "优先 PowerShell 7，当前将使用 {}（{}）；仅作用于新建或重启的终端。",
                    best.name,
                    best.path.display()
                ),
                None => "优先使用 PowerShell 7，未安装时自动回退；仅作用于新建或重启的终端。"
                    .to_owned(),
            }
        } else if let Some(found) = detected_shells.iter().find(|s| s.kind == current_shell) {
            format!("{} · 仅作用于新建或重启的终端。", found.path.display())
        } else if self.settings.shells_scanned {
            match detected_shells.first() {
                Some(fallback) => format!(
                    "本机未检测到 {}，新建终端时将自动回退至 {}。",
                    current_shell.label(),
                    fallback.name
                ),
                None => format!("本机未检测到 {}。", current_shell.label()),
            }
        } else {
            "仅作用于新建或重启的终端。".to_owned()
        };
        let weak_shell = cx.weak_entity();
        let shell_choices = detected_shells.clone();
        let shell_tip = shell_button_label.clone();
        let terminal_shell_dropdown = Button::new("settings-terminal-shell")
            .min_w(px(176.))
            .max_w(px(240.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .tooltip(shell_tip)
            .accessibility_label(format!("默认终端 · {shell_button_label}"))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_left()
                    .child(shell_button_label),
            )
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                let weak_auto = weak_shell.clone();
                menu = menu.item(
                    PopupMenuItem::new(TerminalShell::Auto.label())
                        .checked(current_shell == TerminalShell::Auto)
                        .on_click(move |_, w, cx| {
                            let _ = weak_auto.update(cx, |s, cx| {
                                let mut general = s.settings.general;
                                general.terminal_shell = TerminalShell::Auto;
                                s.update_general(general, w, cx);
                            });
                        }),
                );
                if shell_choices.is_empty() {
                    menu = menu.separator().label(if scanning_shells {
                        "正在扫描本机终端…"
                    } else {
                        "未扫描到可用终端，可点击右侧刷新按钮重试"
                    });
                } else {
                    menu = menu.separator();
                    for choice in &shell_choices {
                        let weak = weak_shell.clone();
                        let kind = choice.kind;
                        menu = menu.item(
                            PopupMenuItem::new(choice.name)
                                .checked(current_shell == kind)
                                .on_click(move |_, w, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        let mut general = s.settings.general;
                                        general.terminal_shell = kind;
                                        s.update_general(general, w, cx);
                                    });
                                }),
                        );
                    }
                }
                menu
            });
        let terminal_shell_controls = row()
            .gap_1p5()
            .items_center()
            .child(
                Button::new("settings-refresh-terminal-shells")
                    .ghost()
                    .icon(gpui::assets::IconName::RefreshCw)
                    .size(px(30.))
                    .rounded(px(8.))
                    .tooltip("重新扫描本机终端")
                    .accessibility_label("重新扫描本机终端")
                    .disabled(scanning_shells)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.scan_terminal_shells(cx);
                    })),
            )
            .child(terminal_shell_dropdown);
        let keep_terminals = Switch::new("settings-keep-terminals-in-background")
            .accessibility_label("退出时保持终端后台运行")
            .checked(general.keep_terminals_in_background)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.keep_terminals_in_background = *enabled;
                s.update_general(general, w, cx);
            }));
        let defaults = self.settings.chat_defaults.clone();
        let default_full_access = Switch::new("settings-default-full-access")
            .accessibility_label("新建会话默认完全访问")
            .checked(defaults.default_full_access)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, _, cx| {
                let mut next = s.settings.chat_defaults.clone();
                next.default_full_access = *enabled;
                s.update_chat_defaults(next, cx);
            }));

        let weak_thought = cx.weak_entity();
        let current_thought = defaults.default_thought_level;
        let thought_dropdown = Button::new("settings-default-thought")
            .min_w(px(156.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .label(current_thought.label())
            .accessibility_label(format!("默认思考程度 · {}", current_thought.label()))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for level in DefaultThoughtLevel::ALL {
                    let weak = weak_thought.clone();
                    menu = menu.item(
                        PopupMenuItem::new(level.label())
                            .checked(current_thought == level)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    let mut next = s.settings.chat_defaults.clone();
                                    next.default_thought_level = level;
                                    s.update_chat_defaults(next, cx);
                                });
                            }),
                    );
                }
                menu
            });

        let enabled_agents: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|agent| self.settings.provider_enabled(*agent))
            .collect();
        let model_rows: Vec<Div> = enabled_agents
            .into_iter()
            .enumerate()
            .map(|(idx, agent)| {
                let key = provider_config_key(agent);
                let choices = self
                    .ui_state
                    .known_models
                    .get(key)
                    .cloned()
                    .unwrap_or_default();
                let current_val = defaults.default_model(agent).map(str::to_owned);
                let current_label = match &current_val {
                    None => "跟随供应商默认".to_owned(),
                    Some(val) => choices
                        .iter()
                        .find(|c| c.value.eq_ignore_ascii_case(val))
                        .map_or_else(|| val.clone(), |c| c.name.clone()),
                };
                let tip_label = current_label.clone();
                let weak_model = cx.weak_entity();
                let is_codex = agent == Agent::CodexChat;
                let probing_codex = is_codex && self.settings.codex_models_probing;

                let dropdown_label = if probing_codex && choices.is_empty() && current_val.is_none()
                {
                    "读取模型列表中…".to_owned()
                } else {
                    current_label
                };
                let dropdown_choices = choices.clone();
                let current_val_menu = current_val.clone();
                let dropdown = Button::new(SharedString::from(format!("settings-model-{key}")))
                    .min_w(px(176.))
                    .max_w(px(240.))
                    .h(px(32.))
                    .bg(cx.theme().secondary)
                    .border_color(cx.theme().input)
                    .dropdown_caret(true)
                    .tooltip(tip_label)
                    .accessibility_label(format!("{} 默认模型 · {dropdown_label}", agent.name()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_left()
                            .child(dropdown_label),
                    )
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                        let weak_reset = weak_model.clone();
                        menu = menu.item(
                            PopupMenuItem::new("跟随供应商默认")
                                .checked(current_val_menu.is_none())
                                .on_click(move |_, _, cx| {
                                    let _ = weak_reset.update(cx, |s, cx| {
                                        let mut next = s.settings.chat_defaults.clone();
                                        next.set_default_model(agent, None);
                                        s.update_chat_defaults(next, cx);
                                    });
                                }),
                        );
                        if dropdown_choices.is_empty() {
                            menu = menu.separator().label(if is_codex {
                                "点击右侧刷新按钮或新建一次 Codex 会话以载入模型"
                            } else {
                                "打开一次该供应商会话后将自动载入可选模型"
                            });
                        } else {
                            menu = menu.separator();
                            for choice in &dropdown_choices {
                                let weak = weak_model.clone();
                                let value = choice.value.clone();
                                let checked = current_val_menu
                                    .as_deref()
                                    .is_some_and(|v| v.eq_ignore_ascii_case(&value));
                                menu = menu.item(
                                    PopupMenuItem::new(choice.name.clone())
                                        .checked(checked)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak.update(cx, |s, cx| {
                                                let mut next = s.settings.chat_defaults.clone();
                                                next.set_default_model(agent, Some(value.clone()));
                                                s.update_chat_defaults(next, cx);
                                            });
                                        }),
                                );
                            }
                        }
                        menu
                    });

                let right_controls = row()
                    .gap_1p5()
                    .items_center()
                    .when(is_codex, |r| {
                        r.child(
                            Button::new("settings-refresh-codex-models")
                                .ghost()
                                .icon(gpui::assets::IconName::RefreshCw)
                                .size(px(30.))
                                .rounded(px(8.))
                                .tooltip("刷新 Codex 可选模型列表")
                                .accessibility_label("刷新 Codex 可选模型列表")
                                .disabled(probing_codex)
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.probe_codex_models(cx);
                                })),
                        )
                    })
                    .child(dropdown);

                let subtitle = if choices.is_empty() {
                    if is_codex {
                        "尚未缓存模型列表，可点击刷新按钮获取"
                    } else {
                        "打开一次该供应商会话后自动载入可选模型"
                    }
                } else {
                    "新建该供应商会话时自动切换为所选模型"
                };

                let row_el = settings_row(
                    col()
                        .gap_1()
                        .child(
                            row()
                                .gap_1p5()
                                .items_center()
                                .child(agent_icon(agent, cx).with_size(px(14.)))
                                .child(option_label(agent.name())),
                        )
                        .child(hint(subtitle, cx)),
                    right_controls,
                )
                .min_h(px(62.));
                if idx > 0 {
                    row_el.border_t_1().border_color(cx.theme().border)
                } else {
                    row_el
                }
            })
            .collect();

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
                    )
                    .child(
                        option_row_with_hint(
                            "默认终端",
                            shell_subtitle,
                            terminal_shell_controls,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            "退出时保持终端后台运行",
                            "关闭窗口或更新重启时保留仍在运行的终端进程，下次打开自动重连；手动关闭标签会立即结束进程。",
                            keep_terminals,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .child(hint("新会话默认配置", cx).font_weight(FontWeight::SEMIBOLD))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row_with_hint(
                        "默认「完全访问」权限",
                        "新建会话自动切换为「完全访问」（若供应商无该档位则自动使用自动审批）；仅作用于新会话，不覆盖历史会话。",
                        default_full_access,
                        cx,
                    ))
                    .child(
                        option_row_with_hint(
                            "默认思考程度",
                            "新建会话自动应用该思考程度；若所选模型不支持此档位，将自动匹配最接近的可用档位。",
                            thought_dropdown,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .when(!model_rows.is_empty(), |d| {
                d.child(hint("各供应商默认模型", cx).font_weight(FontWeight::SEMIBOLD))
                    .child(
                        col()
                            .px_4()
                            .rounded_lg()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(Surfaces::new(cx).card)
                            .children(model_rows),
                    )
            })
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
            .on_click(cx.listener(|s, _, _, cx| {
                let message = if s.settings.general.notification_sound {
                    crate::notify::play_sound(crate::notify::AlertKind::Completed);
                    "已发送应用内提醒，请确认是否听到提示音。"
                } else {
                    "已发送应用内提醒，提示音已关闭。"
                };
                s.push_notice_titled(notices::NoticeLevel::Info, "测试提醒", message, cx);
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
                (ThemeChoice::System, "跟随系统", Icon::new(IconName::Monitor)),
                (ThemeChoice::Light, "白天", sun_icon()),
                (ThemeChoice::Dark, "黑夜", moon_icon()),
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
                    .icon(icon.text_color(if active {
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
                        option_row_with_hint(
                            "代码与终端字体",
                            "用于终端、行内代码、代码块与文件差异视图，可设为「跟随全局字体」。",
                            div().w(px(226.)).child(
                                Select::new(&self.settings.mono_fonts)
                                    .accessibility_label("代码与终端字体")
                                    .placeholder("选择代码与终端字体")
                                    .search_placeholder("搜索字体")
                                    .menu_max_h(px(280.)),
                            ),
                            cx,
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
                            hint("Codex、Antigravity、OpenCode、CodeBuddy、PowerShell", cx)
                                .text_sm(),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .child(self.update_section(cx))
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
    }
}

fn option_row(label: &'static str, control: impl IntoElement) -> Div {
    settings_row(option_label(label), control)
}

fn option_row_with_hint(
    label: &'static str,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    settings_row(
        col()
            .flex_1()
            .min_w_0()
            .gap_1()
            .child(option_label(label))
            .child(hint(description, cx)),
        control,
    )
    .min_h(px(64.))
}

fn settings_row(label: impl IntoElement, control: impl IntoElement) -> Div {
    row()
        .w_full()
        .min_w_0()
        .min_h(px(56.))
        .py_2()
        .gap_4()
        .justify_between()
        .text_sm()
        .child(div().flex_1().min_w_0().child(label))
        .child(div().flex_shrink_0().child(control))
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

#[cfg(test)]
mod tests {
    use super::{
        Agent, ChatDefaults, DefaultThoughtLevel, SessionConfigSelectOption,
        match_full_access_choice,
    };

    fn opt(value: &str, name: &str) -> SessionConfigSelectOption {
        SessionConfigSelectOption::new(value.to_owned(), name.to_owned())
    }

    #[test]
    fn matches_thought_level_with_graceful_fallback() {
        let choices = vec![opt("low", "低"), opt("medium", "中"), opt("high", "高")];
        assert_eq!(DefaultThoughtLevel::Auto.match_choice(&choices), None);
        assert_eq!(
            DefaultThoughtLevel::High
                .match_choice(&choices)
                .as_ref()
                .map(|v| v.0.as_ref()),
            Some("high")
        );
        // XHigh falls back cleanly to High when model only supports up to high
        assert_eq!(
            DefaultThoughtLevel::XHigh
                .match_choice(&choices)
                .as_ref()
                .map(|v| v.0.as_ref()),
            Some("high")
        );
        // Minimal falls back cleanly to Low
        assert_eq!(
            DefaultThoughtLevel::Minimal
                .match_choice(&choices)
                .as_ref()
                .map(|v| v.0.as_ref()),
            Some("low")
        );
    }

    #[test]
    fn matches_full_access_across_provider_mode_names() {
        let codex_modes = vec![
            opt("ask", "ask"),
            opt("workspace", "workspace"),
            opt("full-access", "full-access"),
        ];
        assert_eq!(
            match_full_access_choice(&codex_modes)
                .as_ref()
                .map(|v| v.0.as_ref()),
            Some("full-access")
        );

        let acp_modes = vec![opt("default", "默认"), opt("auto", "自动审批")];
        assert_eq!(
            match_full_access_choice(&acp_modes)
                .as_ref()
                .map(|v| v.0.as_ref()),
            Some("auto")
        );
    }

    #[test]
    fn chat_defaults_roundtrip_per_provider_models() {
        let mut defaults = ChatDefaults {
            default_full_access: true,
            default_thought_level: DefaultThoughtLevel::High,
            ..Default::default()
        };
        defaults.set_default_model(Agent::CodexChat, Some("gpt-5.4".into()));
        defaults.set_default_model(Agent::AntigravityChat, Some("claude-sonnet".into()));

        let json = serde_json::to_string(&defaults).unwrap();
        let restored: ChatDefaults = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, defaults);
        assert_eq!(restored.default_model(Agent::CodexChat), Some("gpt-5.4"));
        assert_eq!(
            restored.default_model(Agent::AntigravityChat),
            Some("claude-sonnet")
        );
        assert_eq!(restored.default_model(Agent::OpenCodeChat), None);
    }

    #[test]
    fn general_terminal_shell_defaults_and_roundtrips() {
        let legacy: super::General = serde_json::from_str("{}").unwrap();
        assert_eq!(legacy.terminal_shell, super::TerminalShell::Auto);
        assert!(legacy.keep_terminals_in_background);

        let updated = super::General {
            terminal_shell: super::TerminalShell::Pwsh,
            keep_terminals_in_background: false,
            ..legacy
        };
        let json = serde_json::to_string(&updated).unwrap();
        let restored: super::General = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.terminal_shell, super::TerminalShell::Pwsh);
        assert!(!restored.keep_terminals_in_background);
    }
}
