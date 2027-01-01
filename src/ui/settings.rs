use super::*;
use crate::session_settings::ProviderPreferences;
pub(super) use crate::session_settings::{
    ChatDefaults, DefaultThoughtLevel, match_full_access_choice, provider_config_key,
};
use crate::shells::{DetectedShell, TerminalShell};
use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOptionCategory, SessionConfigSelectOption,
    SessionConfigSelectOptions, SessionConfigValueId,
};
use anyhow::{Context as _, Result};
use clap::ValueEnum;
use gpui::component::{
    menu::DropdownMenu,
    select::{SearchableVec, Select, SelectEvent, SelectState},
    switch::Switch,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io::Write, path::Path};

#[cfg(windows)]
mod antigravity_accounts;
mod extensions;
mod pi_relays;
mod providers;
mod sync;
mod updates;
#[cfg(windows)]
use antigravity_accounts::AntigravityAccountsState;
use pi_relays::PiRelaysState;
use providers::{ProviderCard, ProviderTerminalPane};
use updates::UpdateState;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    General,
    #[default]
    Appearance,
    Notifications,
    Providers,
    Skills,
    Mcp,
    Sync,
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
            Self::Enter => t("Shift+Enter for new line", "Shift+Enter 换行"),
            Self::ControlEnter => t("Enter for new line", "Enter 换行"),
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct General {
    #[serde(default)]
    pub language: Language,
    #[serde(default)]
    pub send_key: SendKey,
    #[serde(default)]
    pub compact_mode: bool,
    #[serde(default)]
    pub escape_stops_agent: bool,
    #[serde(default)]
    pub auto_clean_merged_workspaces: bool,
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
            language: Language::default(),
            send_key: SendKey::default(),
            compact_mode: cfg!(target_os = "macos"),
            escape_stops_agent: false,
            auto_clean_merged_workspaces: false,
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
    #[serde(default)]
    pub right: BTreeMap<PathBuf, f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_global: Option<f32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub right_ratios: BTreeMap<PathBuf, f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_global_ratio: Option<f32>,
}

impl Default for SidebarWidths {
    fn default() -> Self {
        Self {
            left: LEFT_SIDEBAR_WIDTH,
            right: BTreeMap::new(),
            right_global: None,
            right_ratios: BTreeMap::new(),
            right_global_ratio: None,
        }
    }
}

pub(super) fn thought_label(level: DefaultThoughtLevel) -> &'static str {
    match level {
        DefaultThoughtLevel::Auto => t("Provider default", "跟随供应商默认"),
        DefaultThoughtLevel::None => t("Off", "关闭"),
        DefaultThoughtLevel::Minimal => t("Minimal", "极低"),
        DefaultThoughtLevel::Low => t("Low", "低"),
        DefaultThoughtLevel::Medium => t("Medium", "中"),
        DefaultThoughtLevel::High => t("High", "高"),
        DefaultThoughtLevel::XHigh => t("Extra High", "极高"),
    }
}

fn follow_ui_font_label() -> &'static str {
    t("Follow interface font", FOLLOW_UI_FONT_LABEL)
}

fn is_follow_ui_font(value: &str) -> bool {
    value == FOLLOW_UI_FONT_LABEL || value == "Follow interface font"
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
        let mut fields: serde_json::Map<String, serde_json::Value> =
            crate::command::read_json(path)
                .context(t("Failed to read settings", "无法读取设置"))?;
        // 独立引擎首次创建设置时，只写入会话和供应商字段。
        if !fields.contains_key("theme") {
            let appearance = serde_json::to_value(Appearance::default())?;
            for (key, value) in appearance
                .as_object()
                .context(t("Failed to read default appearance", "无法读取默认外观"))?
            {
                fields.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        let mut preferences: Self = serde_json::from_value(fields.into())
            .context(t("Failed to read settings", "无法读取设置"))?;
        preferences.appearance.size = preferences.appearance.size.clamp(12, 18);
        Ok(preferences)
    }

    fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context(t(
            "Settings file is missing a parent directory",
            "设置文件缺少目录",
        ))?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer_pretty(file.as_file_mut(), self)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(path)
            .context(t("Failed to write settings", "无法写入设置"))?;
        Ok(())
    }
}

pub(super) fn session_preferences(dir: &Path) -> (Appearance, SendKey) {
    let preferences = Preferences::load(&dir.join("settings.json")).unwrap_or_default();
    i18n::set_language(preferences.general.language);
    (preferences.appearance, preferences.general.send_key)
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
    selected_provider: Agent,
    pub(in crate::ui) provider_terminal: ProviderTerminalPane,
    #[cfg(windows)]
    antigravity_accounts: AntigravityAccountsState,
    pi_relays: PiRelaysState,
    extensions: extensions::ExtensionSettings,
    skill_search: Entity<InputState>,
    sync: sync::SyncState,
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
    fn account_busy(&self) -> bool {
        #[cfg(windows)]
        return self.antigravity_accounts.is_busy();
        #[cfg(unix)]
        false
    }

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
        i18n::set_language(general.language);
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
        mono_choices.push(follow_ui_font_label().to_owned());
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
                appearance.mono_font = if is_follow_ui_font(choice) {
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
        let provider_terminal = ProviderTerminalPane::new(w, cx);
        let skill_search =
            cx.new(|cx| InputState::new(w, cx).placeholder(t("Search skills", "搜索技能")));
        cx.subscribe(&skill_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        #[cfg(windows)]
        let antigravity_accounts = AntigravityAccountsState::load_from(dir);
        Self {
            page: Page::Appearance,
            open: false,
            appearance,
            general,
            chat_defaults,
            sidebar_widths,
            providers,
            provider_cards: Default::default(),
            selected_provider: Agent::AntigravityChat,
            provider_terminal,
            #[cfg(windows)]
            antigravity_accounts,
            pi_relays: PiRelaysState::default(),
            extensions: Default::default(),
            skill_search,
            sync: sync::SyncState::new(w, cx),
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
            .map(|error| {
                tf!(
                    "Failed to save settings · {error:#}",
                    "保存设置失败 · {error:#}"
                )
            });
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
            self.error = Some(tf!(
                "Failed to save settings · {error:#}",
                "保存设置失败 · {error:#}"
            ));
            self.fonts.update(cx, |fonts, cx| {
                fonts.set_selected_value(&self.appearance.font, w, cx);
            });
            let mono_val = self
                .appearance
                .mono_font
                .clone()
                .unwrap_or_else(|| follow_ui_font_label().to_owned());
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
        action: yi_engine::cli::Settings,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value> {
        use anyhow::{bail, ensure};
        use serde_json::{Value, from_value, json};
        if let yi_engine::cli::Settings::Set { key, value } = action {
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
                        .filter(|s| !s.is_empty() && !is_follow_ui_font(s));
                }
                "size" => {
                    appearance.size = from_value(value)?;
                    ensure!(
                        (12..=18).contains(&appearance.size),
                        "{}",
                        t(
                            "Font size must be between 12 and 18",
                            "字号需要在 12 至 18 之间",
                        )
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
                "default_full_access" | "default_thought_level" | "default_models" => {
                    chat_defaults.update(&key, value, sender)?;
                }
                "left_sidebar_width" | "right_sidebar_width" => {
                    let width = from_value::<Option<f32>>(value)?;
                    let viewport = f32::from(w.viewport_size().width);
                    let previous = self.settings.sidebar_widths.clone();
                    self.settings.error = None;
                    if key == "left_sidebar_width" {
                        let max = Self::left_sidebar_max(viewport, self.panels.open);
                        self.set_sidebar_width(
                            SidebarSide::Left,
                            width.map(|width| width.clamp(LEFT_SIDEBAR_MIN, max)),
                        );
                    } else {
                        ensure!(
                            self.view.work_dir.is_some(),
                            "{}",
                            t("Please select a workspace first", "请先选中工作区")
                        );
                        let left = ACTIVITY_BAR_RESERVE
                            + if self.left_sidebar_open {
                                self.left_sidebar_width(viewport, true) + SIDEBAR_HANDLE
                            } else {
                                0.
                            };
                        let max = Self::right_sidebar_max(viewport, left);
                        let ratio = width.map(|width| {
                            let clamped = width.clamp(RIGHT_SIDEBAR_MIN, max);
                            Self::right_sidebar_ratio_for(clamped, viewport)
                        });
                        self.set_right_sidebar_ratio(ratio);
                    }
                    if self.settings.error.is_some() {
                        self.settings.sidebar_widths = previous;
                    }
                }
                _ => bail!("{}", tf!("Unknown setting key: {key}", "未知设置项：{key}")),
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
                    .unwrap_or_else(|| follow_ui_font_label().to_owned());
                self.settings
                    .mono_fonts
                    .update(cx, |fonts, cx| fonts.set_selected_value(&mono_val, w, cx));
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

    fn refresh_localized_inputs(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.settings.skill_search.update(cx, |input, cx| {
            input.set_placeholder(t("Search skills", "搜索技能"), w, cx);
        });
        self.chats.search_input.update(cx, |input, cx| {
            input.set_placeholder(
                t("Search messages in current session…", "搜索当前会话消息…"),
                w,
                cx,
            );
        });
        self.chats.model_search_input.update(cx, |input, cx| {
            input.set_placeholder(t("Search model name or ID…", "搜索模型名称或 ID…"), w, cx);
        });
        self.memory_panel.add_input.update(cx, |input, cx| {
            input.set_placeholder(t("Remember something new…", "记住新的内容…"), w, cx);
        });
        self.memory_panel.edit_input.update(cx, |input, cx| {
            input.set_placeholder(t("Edit memory entry…", "修改记忆内容…"), w, cx);
        });
        self.browser.address_input.update(cx, |input, cx| {
            input.set_placeholder(
                t(
                    "Enter URL, localhost:port, or search…",
                    "输入网址、localhost:端口 或搜索内容…",
                ),
                w,
                cx,
            );
        });
        self.settings
            .updates
            .local_dir_input
            .update(cx, |input, cx| {
                input.set_placeholder(
                    t(
                        r"e.g. D:\code\yi-code\target\release",
                        r"例如：D:\code\yi-code\target\release",
                    ),
                    w,
                    cx,
                );
            });
        let mut families = cx.text_system().all_font_names();
        families.sort_unstable_by_key(|name| name.to_lowercase());
        families.dedup();
        let mut mono_choices = Vec::with_capacity(families.len() + 1);
        mono_choices.push(follow_ui_font_label().to_owned());
        mono_choices.extend(families);
        let mono_val = self
            .settings
            .appearance
            .mono_font
            .clone()
            .unwrap_or_else(|| follow_ui_font_label().to_owned());
        self.settings.mono_fonts.update(cx, |fonts, cx| {
            fonts.set_items(SearchableVec::new(mono_choices), w, cx);
            fonts.set_selected_value(&mono_val, w, cx);
        });
    }

    fn update_general(&mut self, general: General, w: &mut Window, cx: &mut Context<Self>) {
        match self
            .settings
            .save(self.settings.appearance.clone(), general)
        {
            Ok(()) => {
                let enabled_auto_clean = !self.settings.general.auto_clean_merged_workspaces
                    && general.auto_clean_merged_workspaces;
                let language_changed = general.language != self.settings.general.language;
                if general.compact_mode != self.settings.general.compact_mode {
                    self.chats.reset_activity_expansion();
                }
                self.settings.general = general;
                self.settings.error = None;
                if language_changed {
                    i18n::set_language(general.language);
                    w.set_window_title(t(
                        "yi-code · Local Dev Workbench",
                        "yi-code · 本地开发工作台",
                    ));
                    self.refresh_localized_inputs(w, cx);
                }
                self.chats.set_send_key(general.send_key, w, cx);
                self.groups.input.update(cx, |input, cx| {
                    input.set_submit_on_enter(general.send_key == SendKey::Enter, cx);
                    if language_changed {
                        input.set_placeholder(
                            t(
                                "Send a group message, type @ to mention members…",
                                "发送群消息，输入 @ 指定成员…",
                            ),
                            w,
                            cx,
                        );
                    }
                });
                if enabled_auto_clean {
                    self.merged_clean_attempted.clear();
                    self.refresh_merged_workspaces(true, cx);
                }
            }
            Err(error) => {
                self.settings.error = Some(tf!(
                    "Failed to save settings · {error:#}",
                    "保存设置失败 · {error:#}"
                ))
            }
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
            Err(error) => {
                self.settings.error = Some(tf!(
                    "Failed to save settings · {error:#}",
                    "保存设置失败 · {error:#}"
                ))
            }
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
        if let Some(owner) = self.machine_owner() {
            let _ = owner.update(cx, |root, cx| root.open_settings(page, w, cx));
            return;
        }
        if let Some(page) = page {
            self.settings.page = page;
        }
        self.settings.previous_focus = w.focused(cx);
        self.browser.open_overlays.clear();
        self.settings.open = true;
        self.settings.focus.focus(w, cx);
        if self.settings.page == Page::Providers {
            self.on_enter_providers_page(cx);
        } else if matches!(self.settings.page, Page::Skills | Page::Mcp) {
            self.reload_extensions();
        } else if self.settings.page == Page::Sync {
            self.reload_sync_relay(w, cx);
        } else if self.settings.page == Page::General && !self.settings.shells_scanned {
            self.scan_terminal_shells(cx);
        }
        cx.notify();
    }

    pub(super) fn open_skills_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::Skills), w, cx);
    }

    pub(super) fn open_mcp_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::Mcp), w, cx);
    }

    pub(super) fn open_settings_dialog(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(None, w, cx);
    }

    pub(super) fn open_sync_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::Sync), w, cx);
    }

    pub(super) fn open_providers_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::Providers), w, cx);
    }

    pub(super) fn open_provider_login(
        &mut self,
        agent: Agent,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if agent == Agent::CodeBuddyChat {
            self.settings.selected_provider = agent;
            self.open_providers_settings(w, cx);
        }
        self.request_provider_action(agent, crate::providers::Action::Login, w, cx);
    }

    pub(super) fn open_about_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(Some(Page::About), w, cx);
    }

    pub(super) fn close_settings(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.close_provider_terminal(true, None, cx);
        self.browser.open_overlays.clear();
        self.settings.open = false;
        self.refresh_machines(w, cx);
        self.settings
            .previous_focus
            .take()
            .unwrap_or_else(|| self.focus.clone())
            .focus(w, cx);
        self.mark_visible_session_notices_read(w);
        cx.notify();
    }

    pub(super) fn settings_page(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        use gpui::assets::IconName;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let toast_progress =
            self.toast_animation_progress("settings-notice-toast-spring", window, cx);
        let page = self.settings.page;
        let options = match page {
            Page::General => self.general_options(cx),
            Page::Appearance => self.appearance_options(cx),
            Page::Notifications => self.notification_options(cx),
            Page::Providers => self.provider_options(window, cx),
            Page::Skills | Page::Mcp => self.extension_options(cx),
            Page::Sync => self.sync_page(window, cx),
            Page::Shortcuts => self.shortcuts_options(cx),
            Page::About => self.about(cx),
        };
        let content = if matches!(page, Page::Skills | Page::Mcp) {
            col()
                .flex_1()
                .min_h_0()
                .p_6()
                .child(options)
                .into_any_element()
        } else {
            scroll_edges::VerticalScroll::new(
                col()
                    .id(("settings-content", page as usize))
                    .p_6()
                    .child(options),
            )
            .flex_1()
            .into_any_element()
        };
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
                                .accessibility_label(t("Back to workspace", "返回工作区"))
                                .tooltip(t(
                                    "Back to workspace (Esc / Ctrl+,)",
                                    "返回工作区（Esc / Ctrl+,）",
                                ))
                                .on_click(cx.listener(|s, _, w, cx| s.close_settings(w, cx))),
                        )
                        .child(heading(t("Settings", "设置")).text_sm()),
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
                        effects::glass_pane(
                            col().w(rems(15.)).flex_shrink_0(),
                            "pane-frost-settings-nav",
                            surfaces.sidebar,
                            &surfaces,
                            window,
                            cx,
                        )
                        .p_3()
                        .gap_1()
                        .children(
                            [
                                (Page::General, t("General", "通用"), IconName::Settings),
                                (Page::Appearance, t("Appearance", "外观"), IconName::Palette),
                                (
                                    Page::Notifications,
                                    t("Notifications", "通知"),
                                    IconName::Bell,
                                ),
                                (Page::Providers, t("Providers", "供应商"), IconName::Cable),
                                (Page::Skills, t("Skills", "技能"), IconName::BookOpen),
                                (Page::Mcp, t("MCP Servers", "MCP 服务"), IconName::Wrench),
                                (
                                    Page::Sync,
                                    t("Multi-device sync", "多机同步"),
                                    IconName::Monitor,
                                ),
                                (
                                    Page::Shortcuts,
                                    t("Shortcuts", "快捷键"),
                                    IconName::Keyboard,
                                ),
                                (Page::About, t("About", "关于"), IconName::Info),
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
                                            .min_w_0()
                                            .justify_between()
                                            .gap_2()
                                            .child(div().flex_1().min_w_0().truncate().child(name))
                                            .when(
                                                (page == Page::About
                                                    && self.has_available_update())
                                                    || (page == Page::Providers
                                                        && self.has_provider_update()),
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
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        if s.settings.page == page {
                                            return;
                                        }
                                        if page != Page::Providers {
                                            s.close_provider_terminal(true, None, cx);
                                        }
                                        s.settings.page = page;
                                        if page == Page::Providers {
                                            s.on_enter_providers_page(cx);
                                        } else if matches!(page, Page::Skills | Page::Mcp) {
                                            s.reload_extensions();
                                        } else if page == Page::Sync {
                                            s.reload_sync_relay(w, cx);
                                        } else if page == Page::General
                                            && !s.settings.shells_scanned
                                        {
                                            s.scan_terminal_shells(cx);
                                        }
                                        cx.notify();
                                    }))
                            }),
                        )
                        .child(effects::pane_glass_rim(cx)),
                    )
                    .child(
                        effects::glass_pane(
                            col().flex_1().min_w_0(),
                            "pane-frost-settings-content",
                            surfaces.content,
                            &surfaces,
                            window,
                            cx,
                        )
                        .child(content)
                        .children(self.notification_toast(
                            &surfaces,
                            notices::ToastPlacement::BottomRightPane,
                            toast_progress,
                            window,
                            cx,
                        ))
                        .child(effects::pane_glass_rim(cx)),
                    ),
            )
    }

    fn general_options(&self, cx: &Context<Self>) -> Div {
        let general = self.settings.general;
        let weak_lang = cx.weak_entity();
        let language_dropdown = Button::new("settings-language")
            .min_w(px(136.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .label(general.language.native_label())
            .accessibility_label(tf!(
                "Language · {}",
                "语言 · {}",
                general.language.native_label()
            ))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for lang in Language::ALL {
                    let weak = weak_lang.clone();
                    menu = menu.item(
                        PopupMenuItem::new(lang.native_label())
                            .checked(general.language == lang)
                            .on_click(move |_, w, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    let mut general = s.settings.general;
                                    general.language = lang;
                                    s.update_general(general, w, cx);
                                });
                            }),
                    );
                }
                menu
            });
        let weak = cx.weak_entity();
        let key = Button::new("settings-send-key")
            .min_w(px(136.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .label(general.send_key.label())
            .accessibility_label(tf!(
                "Send message key · {}",
                "发送消息的按键 · {}",
                general.send_key.label()
            ))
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
            .accessibility_label(t("Compact mode", "紧凑模式"))
            .checked(general.compact_mode)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.compact_mode = *enabled;
                s.update_general(general, w, cx);
            }));
        let escape = Switch::new("settings-escape-stops-agent")
            .accessibility_label(t("Press Escape to stop agent", "按 Escape 停止智能体"))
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
            t("Scanning local terminals…", "扫描本机终端中…").to_owned()
        } else if current_shell == TerminalShell::Auto {
            match detected_shells.first() {
                Some(best) => tf!("Auto · {}", "自动 · {}", best.tab_title),
                None => t("Auto", "自动").to_owned(),
            }
        } else {
            current_shell.label().to_owned()
        };
        let shell_subtitle = if scanning_shells && detected_shells.is_empty() {
            t("Scanning local terminals…", "正在扫描本机终端…").to_owned()
        } else if current_shell != TerminalShell::Auto
            && self.settings.shells_scanned
            && !detected_shells.iter().any(|s| s.kind == current_shell)
        {
            match detected_shells.first() {
                Some(fallback) => tf!(
                    "{} not detected; falling back to {}",
                    "未检测到 {}，将回退至 {}",
                    current_shell.label(),
                    fallback.name
                ),
                None => tf!("{} not detected", "未检测到 {}", current_shell.label()),
            }
        } else {
            String::new()
        };
        let weak_shell = cx.weak_entity();
        let shell_choices = detected_shells.clone();
        let shell_tip = if current_shell == TerminalShell::Auto {
            match detected_shells.first() {
                Some(best) => tf!("{} ({})", "{}（{}）", best.name, best.path.display()),
                None => shell_button_label.clone(),
            }
        } else if let Some(found) = detected_shells.iter().find(|s| s.kind == current_shell) {
            tf!("{} ({})", "{}（{}）", found.name, found.path.display())
        } else {
            shell_button_label.clone()
        };
        let terminal_shell_dropdown = Button::new("settings-terminal-shell")
            .min_w(px(176.))
            .max_w(px(240.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .tooltip(shell_tip)
            .accessibility_label(tf!(
                "Default terminal · {shell_button_label}",
                "默认终端 · {shell_button_label}"
            ))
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
                        t("Scanning local terminals…", "正在扫描本机终端…")
                    } else {
                        t(
                            "No terminals found. Click refresh on the right to retry.",
                            "未扫描到可用终端，可点击右侧刷新按钮重试",
                        )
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
                    .tooltip(t("Rescan local terminals", "重新扫描本机终端"))
                    .accessibility_label(t("Rescan local terminals", "重新扫描本机终端"))
                    .disabled(scanning_shells)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.scan_terminal_shells(cx);
                    })),
            )
            .child(terminal_shell_dropdown);
        let keep_terminals = Switch::new("settings-keep-terminals-in-background")
            .accessibility_label(t(
                "Keep terminals running in background on exit",
                "退出时保持终端后台运行",
            ))
            .checked(general.keep_terminals_in_background)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.keep_terminals_in_background = *enabled;
                s.update_general(general, w, cx);
            }));
        let auto_clean_merged = Switch::new("settings-auto-clean-merged-workspaces")
            .accessibility_label(t("Auto-clean merged workspaces", "自动清理已合并工作区"))
            .checked(general.auto_clean_merged_workspaces)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.auto_clean_merged_workspaces = *enabled;
                s.update_general(general, w, cx);
            }));
        let defaults = self.settings.chat_defaults.clone();
        let default_full_access = Switch::new("settings-default-full-access")
            .accessibility_label(t(
                "Default to Full Access for new sessions",
                "新建会话默认完全访问",
            ))
            .checked(defaults.default_full_access)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, _, cx| {
                let mut next = s.settings.chat_defaults.clone();
                next.default_full_access = *enabled;
                s.update_chat_defaults(next, cx);
            }));

        let weak_thought = cx.weak_entity();
        let current_thought = defaults.default_thought_level;
        let current_label = thought_label(current_thought);
        let thought_dropdown = Button::new("settings-default-thought")
            .min_w(px(156.))
            .h(px(32.))
            .bg(cx.theme().secondary)
            .border_color(cx.theme().input)
            .dropdown_caret(true)
            .label(current_label)
            .accessibility_label(tf!(
                "Default thinking level · {current_label}",
                "默认思考程度 · {current_label}"
            ))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                for &level in DefaultThoughtLevel::value_variants() {
                    let weak = weak_thought.clone();
                    menu = menu.item(
                        PopupMenuItem::new(thought_label(level))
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

        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading(t("General", "通用")))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row_with_hint(
                        t("Language", "语言"),
                        t(
                            "Interface display language (English by default)",
                            "界面显示语言（默认英文）",
                        ),
                        language_dropdown,
                        cx,
                    ))
                    .child(
                        option_row_with_hint(
                            t("Send message key", "发送消息的按键"),
                            general.send_key.newline_hint(),
                            key,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            t("Compact mode", "紧凑模式"),
                            t(
                                "Collapse thinking process and tools by default",
                                "默认折叠思考过程与工具",
                            ),
                            compact,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            t("Press Escape to stop agent", "按 Escape 停止智能体"),
                            escape,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            t("Default terminal", "默认终端"),
                            shell_subtitle,
                            terminal_shell_controls,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            t(
                                "Keep terminals running in background on exit",
                                "退出时保持终端后台运行",
                            ),
                            t("Automatically reconnect on next launch", "下次打开自动重连"),
                            keep_terminals,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            t("Auto-clean merged workspaces", "自动清理已合并工作区"),
                            t(
                                "Clean up automatically when branch is merged with no uncommitted changes or active sessions",
                                "分支已合并且无未提交改动与活跃会话时自动清理",
                            ),
                            auto_clean_merged,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    ),
            )
            .child(
                hint(t("New session defaults", "新会话默认配置"), cx)
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row(
                        t("Default to Full Access", "默认「完全访问」权限"),
                        default_full_access,
                    ))
                    .child(
                        option_row(
                            t("Default thinking level", "默认思考程度"),
                            thought_dropdown,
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
            .accessibility_label(t("Background desktop notifications", "后台桌面提醒"))
            .checked(general.desktop_notifications)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.desktop_notifications = *enabled;
                s.update_general(general, w, cx);
            }));
        let notification_sound = Switch::new("settings-notification-sound")
            .accessibility_label(t("Notification sound", "提醒提示音"))
            .checked(general.notification_sound)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notification_sound = *enabled;
                s.update_general(general, w, cx);
            }));
        let notify_complete = Switch::new("settings-notify-complete")
            .accessibility_label(t("Notify when turn completes", "本轮回复完成时提醒"))
            .checked(general.notify_on_complete)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notify_on_complete = *enabled;
                s.update_general(general, w, cx);
            }));
        let notify_approval = Switch::new("settings-notify-approval")
            .accessibility_label(t("Notify on approval request", "请求审批时提醒"))
            .checked(general.notify_on_approval)
            .color(cx.theme().ring)
            .on_change(cx.listener(|s, enabled: &bool, w, cx| {
                let mut general = s.settings.general;
                general.notify_on_approval = *enabled;
                s.update_general(general, w, cx);
            }));
        let notify_question = Switch::new("settings-notify-question")
            .accessibility_label(t("Notify when a question appears", "提问卡片出现时提醒"))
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
            .label(t("Send test notification", "发送测试提醒"))
            .on_click(cx.listener(|s, _, _, cx| {
                if s.settings.general.notification_sound {
                    crate::notify::play_sound(crate::notify::AlertKind::Completed);
                }
                if s.settings.general.desktop_notifications {
                    crate::notify::send_windows_toast(
                        t("Test notification", "测试提醒"),
                        t(
                            "Click this notification to return to yi-code.",
                            "点击此系统通知可切换回 yi-code 窗口。",
                        ),
                        None,
                    );
                }
                let message = match (
                    s.settings.general.desktop_notifications,
                    s.settings.general.notification_sound,
                ) {
                    (true, true) => t(
                        "Sent system and in-app notifications. Check that you received the notification and heard the sound.",
                        "已发送系统通知与应用内提醒，请确认是否收到通知及提示音。",
                    ),
                    (true, false) => t(
                        "Sent system and in-app notifications (sound is off).",
                        "已发送系统通知与应用内提醒，提示音已关闭。",
                    ),
                    (false, true) => t(
                        "Sent in-app notification (desktop notifications are off). Check that you heard the sound.",
                        "已发送应用内提醒，桌面通知已关闭，请确认是否听到提示音。",
                    ),
                    (false, false) => t(
                        "Sent in-app notification (desktop notifications and sound are off).",
                        "已发送应用内提醒，桌面通知与提示音均已关闭。",
                    ),
                };
                s.push_notice_titled(
                    notices::NoticeLevel::Info,
                    t("Test notification", "测试提醒"),
                    message,
                    cx,
                );
            }));
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading(t("Notifications", "通知")))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row_with_hint(
                        t("Background desktop notifications", "后台桌面提醒"),
                        t(
                            "Send system notifications when the window is in the background",
                            "窗口在后台时发送系统通知",
                        ),
                        desktop_notifications,
                        cx,
                    ))
                    .child(
                        option_row(t("Notification sound", "提醒提示音"), notification_sound)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(t("Test notifications", "验证提醒效果"), test_button)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    ),
            )
            .child(hint(t("Triggers", "触发场景"), cx).font_weight(FontWeight::SEMIBOLD))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(Surfaces::new(cx).card)
                    .child(option_row(
                        t("Turn completed", "本轮回复完成"),
                        notify_complete,
                    ))
                    .child(
                        option_row(t("Approval requested", "请求权限审批"), notify_approval)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            t("Question prompt appeared", "出现提问卡片"),
                            notify_question,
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
        let theme_label = t("Theme", "主题");
        let themes = [
            (
                ThemeChoice::System,
                t("System", "跟随系统"),
                Icon::new(IconName::Monitor),
            ),
            (ThemeChoice::Light, t("Light", "白天"), sun_icon()),
            (ThemeChoice::Dark, t("Dark", "黑夜"), moon_icon()),
        ];
        let theme_count = themes.len();
        let theme_tabs = segmented_tabs("appearance-theme", &surfaces)
            .aria_label(theme_label)
            .w_auto()
            .children(
                themes
                    .into_iter()
                    .enumerate()
                    .map(|(index, (theme, label, icon))| {
                        icon_tab(
                            ("theme", theme as usize),
                            label,
                            icon,
                            theme == prefs.theme,
                            &surfaces,
                            cx,
                        )
                        .set_position(index + 1, theme_count)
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
                .accessibility_label(tf!("Accent color · {label}", "主题色 · {label}"))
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
            .accessibility_label(t("Frosted glass", "毛玻璃效果"))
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
            .accessibility_label(tf!("Font size · {size} px", "字号 · {size} px"))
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
            .child(heading(t("Appearance", "外观")))
            .child(
                col()
                    .px_4()
                    .rounded_lg()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(surfaces.card)
                    .child(option_row(theme_label, theme_tabs))
                    .child(
                        option_row(t("Frosted glass", "毛玻璃效果"), glass_switch)
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row_with_hint(
                            t("Accent color", "主题色"),
                            prefs.accent.label(),
                            accents,
                            cx,
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            t("Font", "字体"),
                            div().w(px(226.)).child(
                                Select::new(&self.settings.fonts)
                                    .py_0()
                                    .h(px(32.))
                                    .accessibility_label(t("Interface font", "界面字体"))
                                    .placeholder(t("Choose system font", "选择系统字体"))
                                    .search_placeholder(t("Search fonts", "搜索字体"))
                                    .menu_max_h(px(280.)),
                            ),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            t("Code & terminal font", "代码与终端字体"),
                            div().w(px(226.)).child(
                                Select::new(&self.settings.mono_fonts)
                                    .py_0()
                                    .h(px(32.))
                                    .accessibility_label(t(
                                        "Code & terminal font",
                                        "代码与终端字体",
                                    ))
                                    .placeholder(t(
                                        "Choose code & terminal font",
                                        "选择代码与终端字体",
                                    ))
                                    .search_placeholder(t("Search fonts", "搜索字体"))
                                    .menu_max_h(px(280.)),
                            ),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(t("Font size", "字号"), sizes)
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
        let version = yi_engine::VERSION;
        let platform = if cfg!(target_os = "macos") {
            "macOS"
        } else {
            "Windows"
        };
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading(t("About", "关于")))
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
                                .child(hint(t("Local Dev Workbench", "本地开发工作台"), cx)),
                        ),
                    )
                    .child(
                        option_row(t("Version", "版本"), hint(version, cx).text_sm())
                            .border_t_1()
                            .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            t("Platform", "平台"),
                            hint(format!("{platform} · {}", std::env::consts::ARCH), cx).text_sm(),
                        )
                        .border_t_1()
                        .border_color(cx.theme().border),
                    )
                    .child(
                        option_row(
                            t("Supported runtimes", "支持的运行时"),
                            hint(
                                t(
                                    "Codex, Antigravity, OpenCode, CodeBuddy, Pi, System Terminal",
                                    "Codex、Antigravity、OpenCode、CodeBuddy、Pi、系统终端",
                                ),
                                cx,
                            )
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
    let description = description.into();
    if description.is_empty() {
        return option_row(label, control);
    }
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

    #[test]
    fn desktop_loads_settings_created_by_the_engine() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"providers":{"pi":false},"chat_defaults":{"default_full_access":true}}"#,
        )?;
        let preferences = super::Preferences::load(&path)?;
        assert!(!preferences.providers.enabled(Agent::PiChat));
        assert!(preferences.chat_defaults.default_full_access);
        assert!(preferences.appearance == super::Appearance::default());
        Ok(())
    }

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
        assert_eq!(legacy.language, super::Language::En);
        assert_eq!(legacy.terminal_shell, super::TerminalShell::Auto);
        assert!(legacy.keep_terminals_in_background);
        assert!(!legacy.auto_clean_merged_workspaces);

        let updated = super::General {
            language: super::Language::ZhCn,
            terminal_shell: super::TerminalShell::Pwsh,
            keep_terminals_in_background: false,
            auto_clean_merged_workspaces: true,
            ..legacy
        };
        let json = serde_json::to_string(&updated).unwrap();
        let restored: super::General = serde_json::from_str(&json).unwrap();
        assert_eq!(restored.language, super::Language::ZhCn);
        assert_eq!(restored.terminal_shell, super::TerminalShell::Pwsh);
        assert!(!restored.keep_terminals_in_background);
        assert!(restored.auto_clean_merged_workspaces);
        assert_eq!(super::General::default().language, super::Language::En);
        assert!(!super::General::default().auto_clean_merged_workspaces);
    }
}
