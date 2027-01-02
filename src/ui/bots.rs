use super::*;
use crate::store::{Bot, BotAvatar, BotDefaults, DefaultThoughtLevel};
use clap::ValueEnum;
use gpui::assets::IconName as Asset;
use yi_engine::{
    bot_avatar::{
        AVATAR_GRID_SIZE, BotAvatarColorSlot, BotAvatarZone, EyePairMode, FACE_BG_SWATCHES,
        FEATURE_COLOR_SWATCHES, RgbColor,
    },
    extensions::ExtensionSelection,
};

pub(in crate::ui) fn avatar_rgb_hsla(color: RgbColor) -> Hsla {
    Hsla::from(rgb(color.0))
}

/// Renders a crisp 11×11 Pop-Block pixel avatar snapped to physical device pixels.
pub(in crate::ui) fn bot_pixel_avatar(avatar: BotAvatar, box_size: Pixels, radius: Pixels) -> Div {
    let avatar = avatar.sanitized();
    let runs = avatar.horizontal_runs();
    let bg = avatar_rgb_hsla(avatar.bg());
    let border = Hsla::from(rgba(0x18213b26));
    let grid_f = AVATAR_GRID_SIZE as f32;

    div().relative().size(box_size).flex_shrink_0().child(
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                let scale = window.scale_factor().max(1.0);
                let snap = |v: f32| (v * scale).round() / scale;
                let ox = f32::from(bounds.origin.x);
                let oy = f32::from(bounds.origin.y);
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);

                let mut bg_quad = gpui::fill(bounds, bg);
                bg_quad.corner_radii = Corners::all(radius);
                window.paint_quad(bg_quad);

                for &(gx, gy, run_w, color) in &runs {
                    let x0 = snap(ox + w * (gx as f32 / grid_f));
                    let x1 = snap(ox + w * ((gx + run_w) as f32 / grid_f));
                    let y0 = snap(oy + h * (gy as f32 / grid_f));
                    let y1 = snap(oy + h * ((gy + 1) as f32 / grid_f));
                    let pw = (x1 - x0).max(1.0 / scale);
                    let ph = (y1 - y0).max(1.0 / scale);
                    let rect = Bounds::new(point(px(x0), px(y0)), size(px(pw), px(ph)));
                    window.paint_quad(gpui::fill(rect, avatar_rgb_hsla(color)));
                }

                window.paint_quad(gpui::quad(
                    bounds,
                    Corners::all(radius),
                    transparent_black(),
                    gpui::Edges::all(px(1.)),
                    border,
                    BorderStyle::Solid,
                ));
            },
        )
        .size_full(),
    )
}

pub(super) struct BotEditor {
    name: Entity<InputState>,
    prompt: Entity<TextareaState>,
    pub(super) agent: Agent,
    model: Entity<InputState>,
    effort: DefaultThoughtLevel,
    fast: Option<bool>,
    /// Skills / MCP servers / workbench tools mounted on this Bot (default: none).
    pub(super) extensions: ExtensionSelection,
    avatar: BotAvatar,
    color_slot: BotAvatarColorSlot,
    link_eye_colors: bool,
    eye_pair_mode: EyePairMode,
    avatar_hex: Entity<InputState>,
    syncing_avatar_hex: bool,
}

impl BotEditor {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "e.g. Secretary, Translator, Architecture Advisor",
                "例如：秘书、翻译官、架构顾问",
            ))
        });
        let prompt = cx.new(|cx| {
            // `gpui-base` renders textarea placeholders by splitting on explicit `\n` rather than
            // soft-wrapping them, so keep each example line comfortably within the modal width.
            TextareaState::new(window, cx).placeholder(t(
                "e.g. You are my personal work assistant.\nHelp with weekly reports, tracking tasks, and emails.\nKeep replies concise and lead with key takeaways.",
                "例如：你是我的私人工作秘书，\n擅长整理周报、追踪待办和润色邮件。\n回答精炼直接，重要事项先给结论。",
            ))
        });
        cx.subscribe_in(&prompt, window, |_, input, event: &InputEvent, w, cx| {
            if matches!(
                event,
                InputEvent::PressEnter {
                    secondary: false,
                    ..
                }
            ) {
                input.update(cx, |input, cx| {
                    super::acp_chat::composer::continue_markdown_list_on_enter(input, w, cx);
                });
            }
        })
        .detach();
        let model = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Leave blank to follow global default, or enter a model ID",
                "留空跟随全局设置，或输入模型 ID",
            ))
        });
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let initial_avatar = BotAvatar::random();
        let avatar_hex = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("#FFD84D")
                .default_value(initial_avatar.bg().to_hex_string())
        });
        cx.subscribe_in(
            &avatar_hex,
            window,
            |s, input, event: &InputEvent, _, cx| {
                if !matches!(event, InputEvent::Change) || s.bot_editor.syncing_avatar_hex {
                    return;
                }
                let raw = input.read(cx).value();
                let trimmed = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
                if trimmed.len() == 6
                    && let Some(parsed) = RgbColor::parse_hex(trimmed)
                {
                    let slot = s.bot_editor.color_slot;
                    let link = s.bot_editor.link_eye_colors;
                    if s.bot_editor.avatar.color(slot) != parsed {
                        s.bot_editor.avatar.set_color(slot, parsed, link);
                        cx.notify();
                    }
                }
            },
        )
        .detach();
        Self {
            name,
            prompt,
            agent: Agent::AntigravityChat,
            model,
            effort: DefaultThoughtLevel::Auto,
            fast: None,
            extensions: ExtensionSelection::default(),
            avatar: initial_avatar,
            color_slot: BotAvatarColorSlot::Background,
            link_eye_colors: true,
            eye_pair_mode: initial_avatar.inferred_eye_pair_mode(),
            avatar_hex,
            syncing_avatar_hex: false,
        }
    }
}

impl Workspace {
    pub(super) fn begin_bot_editor(
        &mut self,
        id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bot = id.and_then(|id| self.view.library.global_bot(id));
        self.bot_editor.agent = bot.map_or_else(
            || {
                std::iter::once(self.agent)
                    .chain(Agent::ALL)
                    .find(|agent| self.settings.provider_enabled(*agent))
                    .unwrap_or(self.agent)
            },
            |bot| bot.agent,
        );
        self.bot_editor.name.update(cx, |input, cx| {
            input.set_value(bot.map_or("", |bot| bot.name.as_str()), window, cx);
        });
        self.bot_editor.prompt.update(cx, |input, cx| {
            input.set_value(bot.map_or("", |bot| bot.prompt.as_str()), window, cx);
        });
        let defaults = bot.map(|b| b.defaults.clone()).unwrap_or_default();
        self.bot_editor.effort = defaults.effort;
        self.bot_editor.fast = defaults.fast;
        // New Bots start empty; the picker reloads the catalog and prunes stale names.
        self.bot_editor.extensions = defaults.extensions;
        self.extension_picker.close();
        let avatar = bot.map_or_else(BotAvatar::random, Bot::resolved_avatar);
        self.bot_editor.avatar = avatar;
        self.bot_editor.color_slot = BotAvatarColorSlot::Background;
        self.bot_editor.link_eye_colors =
            avatar.color(BotAvatarColorSlot::LeftEye) == avatar.color(BotAvatarColorSlot::RightEye);
        self.bot_editor.eye_pair_mode = avatar.inferred_eye_pair_mode();
        self.sync_bot_avatar_hex_input(window, cx);
        self.bot_editor.model.update(cx, |input, cx| {
            input.set_value(defaults.model.unwrap_or_default(), window, cx);
        });
        self.load_bot_models(cx);
        self.bot_editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn sync_bot_avatar_hex_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hex = self
            .bot_editor
            .avatar
            .color(self.bot_editor.color_slot)
            .to_hex_string();
        self.bot_editor.syncing_avatar_hex = true;
        self.bot_editor
            .avatar_hex
            .update(cx, |input, cx| input.set_value(hex, window, cx));
        self.bot_editor.syncing_avatar_hex = false;
    }

    pub(super) fn save_bot(&mut self, id: Option<Uuid>, cx: &mut Context<Self>) {
        let model = self.bot_editor.model.read(cx).value();
        let fast = match self.bot_speed_support(cx) {
            Some(true) => self.bot_editor.fast,
            Some(false) => None,
            None => id
                .and_then(|id| self.view.library.global_bot(id))
                .filter(|bot| {
                    bot.agent == self.bot_editor.agent
                        && bot.defaults.model.as_deref().unwrap_or_default() == model.trim()
                })
                .and_then(|bot| bot.defaults.fast),
        };
        let bot = Bot {
            id: id.unwrap_or_else(Uuid::new_v4),
            name: self.bot_editor.name.read(cx).value().to_string(),
            agent: self.bot_editor.agent,
            prompt: self.bot_editor.prompt.read(cx).value().to_string(),
            defaults: BotDefaults {
                model: Some(model.to_string()),
                effort: self.bot_editor.effort,
                fast,
                extensions: self.bot_editor.extensions.clone(),
            },
            avatar: Some(self.bot_editor.avatar.sanitized()),
        };
        if let Err(error) = self.validate_bot_change(&bot) {
            self.error = Some(error.to_string());
            cx.notify();
            return;
        }
        self.run(Command::SaveGlobalBot(bot), cx);
    }

    pub(super) fn open_or_start_bot_chat(
        &mut self,
        id: Uuid,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((latest, _, _)) = self
            .bot_topics(id)
            .into_iter()
            .find(|(_, _, workspace)| workspace.is_none())
        {
            let slug = latest.slug.clone();
            self.form = None;
            self.form_backdrop = None;
            self.click(Click::Run(Command::SelectSession(slug)), window, cx);
            return;
        }
        self.start_bot_chat(id, cx);
    }

    pub(super) fn start_bot_chat(&mut self, id: Uuid, cx: &mut Context<Self>) {
        // Global Bots live in the global scratch workspace so they never pull in
        // unrelated project memory when opened while viewing a repository.
        let Some(target_workspace) = self
            .view
            .library
            .scratch_workspace()
            .map(|w| w.id.clone())
            .or_else(|| {
                self.view
                    .library
                    .workspace()
                    .filter(|_| self.view.work_dir.is_some())
                    .map(|w| w.id.clone())
            })
        else {
            self.push_notice(
                notices::NoticeLevel::Error,
                t(
                    "No available workspace directory to open a Bot chat.",
                    "没有可用的工作区目录来打开 Bot 对话。",
                ),
                cx,
            );
            return;
        };
        self.start_bot_chat_in_workspace(id, target_workspace, cx);
    }

    pub(super) fn start_bot_chat_in_workspace(
        &mut self,
        id: Uuid,
        target_workspace: String,
        cx: &mut Context<Self>,
    ) {
        if self.pending_command.is_some() || self.tx.is_none() {
            return;
        }
        let Some(bot) = self.view.library.global_bot(id).cloned() else {
            self.push_notice(
                notices::NoticeLevel::Error,
                t(
                    "Bot has been removed; please choose another.",
                    "Bot 已移除，请重新选择。",
                ),
                cx,
            );
            return;
        };
        if !self.settings.can_use_provider(bot.agent) {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "{} is currently unavailable. Check Providers settings.",
                    "{} 当前不可用，请在供应商设置中检查。",
                    bot.agent.name()
                ),
                cx,
            );
            return;
        }
        let slug = format!("bot-{}", Uuid::new_v4().simple());
        self.form = None;
        self.form_backdrop = None;
        self.run(
            Command::RunGlobalBot(target_workspace, id, slug, SessionLaunch::Active),
            cx,
        );
    }

    pub(super) fn discard_first_prompt(&mut self, slug: &str, cx: &mut Context<Self>) {
        let result = self.chats.message_queues().and_then(|queues| {
            if let Some(first) = queues.get(slug).and_then(|queue| queue.front()) {
                queues.rollback_dispatch(slug, first.id)?;
            }
            Ok(())
        });
        if let Err(error) = result {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!(
                    "Failed to clear the first queued message. {error:#}",
                    "无法清理首条待发消息。{error:#}"
                ),
                cx,
            );
        }
    }

    fn load_bot_models(&mut self, cx: &mut Context<Self>) {
        if self.bot_editor.agent == Agent::CodexChat
            && self
                .ui_state
                .known_models
                .get(settings::provider_config_key(self.bot_editor.agent))
                .is_none_or(|models| models.iter().all(|m| m.supports_fast.is_none()))
        {
            self.probe_codex_models(cx);
        }
    }

    fn bot_speed_support(&self, cx: &App) -> Option<bool> {
        let agent = self.bot_editor.agent;
        let models = self
            .ui_state
            .known_models
            .get(settings::provider_config_key(agent))?;
        let value = self.bot_editor.model.read(cx).value();
        let selected = value.trim();
        let model = if selected.is_empty() {
            self.settings.chat_defaults.default_model(agent)
        } else {
            Some(selected)
        };
        match model {
            Some(id) => models
                .iter()
                .find(|m| m.value.eq_ignore_ascii_case(id))
                .or_else(|| models.iter().find(|m| m.name.eq_ignore_ascii_case(id)))
                .and_then(|m| m.supports_fast),
            None => {
                let support = models.first()?.supports_fast;
                support.filter(|_| models.iter().all(|m| m.supports_fast == support))
            }
        }
    }

    fn bot_model_field(&self, cx: &Context<Self>) -> Div {
        let model = self.bot_editor.model.clone();
        let agent = self.bot_editor.agent;
        let choices = self
            .ui_state
            .known_models
            .get(settings::provider_config_key(agent))
            .cloned()
            .unwrap_or_default();
        let loading = agent == Agent::CodexChat && self.settings.codex_models_probing;
        let menu = Button::new("bot-choose-model")
            .h(px(ACTION_HEIGHT))
            .label(if loading {
                t("Loading…", "读取中…")
            } else {
                t("Select Model", "选择模型")
            })
            .accessibility_label(t("Select Bot model", "选择 Bot 模型"))
            .dropdown_caret(true)
            .disabled(self.is_processing() || loading)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                menu = menu.scrollable(true).max_h(px(260.));
                let current = model.read(cx).value();
                let input = model.clone();
                menu = menu.item(
                    PopupMenuItem::new(t("Follow global setting", "跟随全局设置"))
                        .checked(current.is_empty())
                        .on_click(move |_, w, cx| input.update(cx, |i, cx| i.set_value("", w, cx))),
                );
                if choices.is_empty() {
                    return menu.label(t(
                        "Connect this agent to select a model, or enter a model ID directly",
                        "连接此智能体后可选择模型，也可直接输入 ID",
                    ));
                }
                for choice in &choices {
                    let input = model.clone();
                    let value = choice.value.clone();
                    menu = menu.item(
                        PopupMenuItem::new(choice.name.clone())
                            .checked(current.eq_ignore_ascii_case(&value))
                            .on_click(move |_, w, cx| {
                                input.update(cx, |i, cx| i.set_value(value.clone(), w, cx))
                            }),
                    );
                }
                menu
            });
        col()
            .gap_1p5()
            .child(hint(t("Default Model", "默认模型"), cx))
            .child(
                row()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.bot_editor.model)
                                .h(px(ACTION_HEIGHT))
                                .aria_label(t("Bot default model", "Bot 默认模型"))
                                .disabled(self.is_processing()),
                        ),
                    )
                    .child(menu),
            )
    }

    fn bot_preference<T: Copy + Eq + 'static>(
        &self,
        label: &'static str,
        current: T,
        options: impl IntoIterator<Item = (T, &'static str)>,
        set: fn(&mut BotEditor, T),
        cx: &Context<Self>,
    ) -> Div {
        let options: Vec<_> = options.into_iter().collect();
        let selected = options
            .iter()
            .find(|(value, _)| *value == current)
            .unwrap()
            .1;
        let weak = cx.weak_entity();
        let menu = Button::new(label)
            .w_full()
            .h(px(ACTION_HEIGHT))
            .dropdown_caret(true)
            .label(selected)
            .accessibility_label(format!("Bot {label} · {selected}"))
            .disabled(self.is_processing())
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                for &(value, title) in &options {
                    let weak = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(title)
                            .checked(value == current)
                            .on_click(move |_, _, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    set(&mut s.bot_editor, value);
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        col()
            .flex_1()
            .min_w_0()
            .gap_1p5()
            .child(hint(label, cx))
            .child(menu)
    }

    fn bot_preferences(&self, cx: &Context<Self>) -> Div {
        let levels = DefaultThoughtLevel::value_variants().iter().map(|&level| {
            let label = if level == DefaultThoughtLevel::Auto {
                t("Follow Global", "跟随全局")
            } else {
                settings::thought_label(level)
            };
            (level, label)
        });
        row()
            .gap_3()
            .child(self.bot_preference(
                t("Thinking Effort", "思考程度"),
                self.bot_editor.effort,
                levels,
                |b, v| b.effort = v,
                cx,
            ))
            .when(self.bot_speed_support(cx) == Some(true), |row| {
                row.child(self.bot_preference(
                    t("Speed", "速度"),
                    self.bot_editor.fast,
                    [
                        (None, t("Agent Default", "智能体默认")),
                        (Some(false), t("Standard", "标准")),
                        (Some(true), t("Fast", "快速")),
                    ],
                    |b, v| b.fast = v,
                    cx,
                ))
            })
    }

    fn bot_avatar_designer(&self, busy: bool, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let theme = cx.theme();
        let avatar = self.bot_editor.avatar;
        let link_eyes = self.bot_editor.link_eye_colors;
        let active_slot = if link_eyes && self.bot_editor.color_slot == BotAvatarColorSlot::RightEye
        {
            BotAvatarColorSlot::LeftEye
        } else {
            self.bot_editor.color_slot
        };
        let eye_mode = self.bot_editor.eye_pair_mode;

        let zone_is_focused = |zone: BotAvatarZone| match active_slot {
            BotAvatarColorSlot::Background => false,
            BotAvatarColorSlot::LeftEye => {
                zone == BotAvatarZone::LeftEye || (link_eyes && zone == BotAvatarZone::RightEye)
            }
            BotAvatarColorSlot::RightEye => zone == BotAvatarZone::RightEye,
            BotAvatarColorSlot::Nose => zone == BotAvatarZone::Nose,
            BotAvatarColorSlot::Mouth => zone == BotAvatarZone::Mouth,
        };

        // 1. Top Bar: Whole-Avatar Randomizers (clear scope: All vs Face-only vs Palette-only)
        let global_bar = row()
            .id("bot-av-global-bar")
            .debug_selector(|| "bot-av-global-bar".into())
            .w_full()
            .pb_2p5()
            .border_b_1()
            .border_color(surfaces.line)
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(surfaces.sub)
                    .child(t("Avatar Generator", "整体随机生成")),
            )
            .child(
                row()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Button::new("bot-avatar-reroll-all")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_2p5()
                            .rounded(px(7.))
                            .bg(surfaces.tint)
                            .border_1()
                            .border_color(surfaces.accent_edge)
                            .icon(
                                Icon::new(Asset::RefreshCw)
                                    .with_size(px(11.5))
                                    .text_color(theme.ring),
                            )
                            .label(t("Random All", "随机整套"))
                            .tooltip(t(
                                "Randomize both facial strokes and Pop-Block colors",
                                "同时随机生成新的五官笔画与潮玩积木配色",
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                let link = s.bot_editor.link_eye_colors;
                                s.bot_editor.avatar.reroll_all(link);
                                s.bot_editor.eye_pair_mode =
                                    s.bot_editor.avatar.inferred_eye_pair_mode();
                                s.sync_bot_avatar_hex_input(w, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-avatar-reroll-pixels")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_2()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(surfaces.line)
                            .icon(Icon::new(Asset::Sparkles).with_size(px(11.5)))
                            .label(t("New Face", "仅换五官"))
                            .tooltip(t(
                                "Keep current colors and randomize eyes, nose, and mouth",
                                "保留当前颜色不变，仅重新随机五官表情",
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.bot_editor.avatar.reroll_pixels();
                                s.bot_editor.eye_pair_mode =
                                    s.bot_editor.avatar.inferred_eye_pair_mode();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-avatar-reroll-palette")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_2()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(surfaces.line)
                            .label(t("New Palette", "仅换配色"))
                            .tooltip(t(
                                "Keep current facial expression and pick a new Pop-Block palette",
                                "保留当前五官形状不变，仅换一组积木配色",
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                let link = s.bot_editor.link_eye_colors;
                                s.bot_editor.avatar.reroll_palette(link);
                                s.sync_bot_avatar_hex_input(w, cx);
                                cx.notify();
                            })),
                    ),
            );

        // 2. Left Column: Interactive 11×11 Pixel Canvas (88×88) + 24px/16px Real-Scale Previews
        let cell_px = 8.0f32;
        let mut grid_rows = col().size(px(cell_px * AVATAR_GRID_SIZE as f32));
        for gy in 0..AVATAR_GRID_SIZE {
            let mut r = row().w_full().h(px(cell_px));
            for gx in 0..AVATAR_GRID_SIZE {
                let hit = BotAvatarZone::locate(gx, gy);
                let cell_color = hit.and_then(|(zone, lx, ly)| {
                    let s = zone.spec();
                    let on = ((avatar.zone_mask(zone) >> (ly * s.w + lx)) & 1) == 1;
                    on.then(|| avatar_rgb_hsla(avatar.zone_color(zone)))
                });
                let mut cell = div()
                    .id(SharedString::from(format!("bot-av-cell-{gx}-{gy}")))
                    .size(px(cell_px))
                    .when_some(cell_color, |d, c| d.bg(c));
                if let Some((zone, _, _)) = hit {
                    let focused = zone_is_focused(zone);
                    cell = cell
                        .border(px(0.5))
                        .border_color(Hsla::from(rgba(if focused {
                            0x18213b40
                        } else {
                            0x18213b1a
                        })))
                        .when(!busy, |d| {
                            d.cursor_pointer()
                                .hover(|s| s.border_color(theme.ring))
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    let mode = s.bot_editor.eye_pair_mode;
                                    if s.bot_editor.avatar.toggle_grid_cell(gx, gy, mode) {
                                        let target_slot = match zone {
                                            BotAvatarZone::LeftEye => BotAvatarColorSlot::LeftEye,
                                            BotAvatarZone::RightEye => {
                                                if s.bot_editor.link_eye_colors {
                                                    BotAvatarColorSlot::LeftEye
                                                } else {
                                                    BotAvatarColorSlot::RightEye
                                                }
                                            }
                                            BotAvatarZone::Nose => BotAvatarColorSlot::Nose,
                                            BotAvatarZone::Mouth => BotAvatarColorSlot::Mouth,
                                        };
                                        if s.bot_editor.color_slot != target_slot {
                                            s.bot_editor.color_slot = target_slot;
                                            s.sync_bot_avatar_hex_input(w, cx);
                                        }
                                        cx.notify();
                                    }
                                }))
                        });
                }
                r = r.child(cell);
            }
            grid_rows = grid_rows.child(r);
        }

        let interactive_preview = col()
            .items_center()
            .gap_1p5()
            .flex_shrink_0()
            .child(
                div()
                    .size(px(cell_px * AVATAR_GRID_SIZE as f32))
                    .rounded(px(20.))
                    .overflow_hidden()
                    .bg(avatar_rgb_hsla(avatar.bg()))
                    .border_1()
                    .border_color(Hsla::from(rgba(0x18213b2e)))
                    .child(grid_rows),
            )
            .child(
                row()
                    .items_center()
                    .gap_1p5()
                    .child(bot_pixel_avatar(avatar, px(24.), px(7.5)))
                    .child(bot_pixel_avatar(avatar, px(16.), px(5.))),
            );

        // 3. Right Column Layer A: Recessed Part Selector Tabs (`底色 | 眼睛 | 鼻子 | 嘴巴`, splitting `眼睛` into `左眼 | 右眼` only in heterochromia mode)
        let part_slots: &[(BotAvatarColorSlot, &'static str)] = if link_eyes {
            &[
                (BotAvatarColorSlot::Background, t("Base", "底色")),
                (BotAvatarColorSlot::LeftEye, t("Eyes", "眼睛")),
                (BotAvatarColorSlot::Nose, t("Nose", "鼻子")),
                (BotAvatarColorSlot::Mouth, t("Mouth", "嘴巴")),
            ]
        } else {
            &[
                (BotAvatarColorSlot::Background, t("Base", "底色")),
                (BotAvatarColorSlot::LeftEye, t("L-Eye", "左眼")),
                (BotAvatarColorSlot::RightEye, t("R-Eye", "右眼")),
                (BotAvatarColorSlot::Nose, t("Nose", "鼻子")),
                (BotAvatarColorSlot::Mouth, t("Mouth", "嘴巴")),
            ]
        };

        let part_tabs = segmented_tabs("bot-avatar-part-tabs", &surfaces)
            .gap_0p5()
            .children(part_slots.iter().map(|&(slot, label)| {
                let selected = active_slot == slot;
                let dot_col = avatar_rgb_hsla(avatar.color(slot));
                tab_item(("bot-av-part-tab", slot as usize), selected, &surfaces, cx)
                    .px_1p5()
                    .disabled(busy)
                    .accessibility_label(label)
                    .child(
                        div()
                            .size(px(10.))
                            .flex_shrink_0()
                            .rounded(px(3.))
                            .bg(dot_col)
                            .border_1()
                            .border_color(Hsla::from(rgba(0x18213b36))),
                    )
                    .child(div().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.bot_editor.color_slot = slot;
                        s.sync_bot_avatar_hex_input(w, cx);
                        cx.notify();
                    }))
            }));

        // 4. Right Column Layer B: Contextual Controls for the Currently Selected Part (constant 26px height, zero jump)
        let active_rgb = avatar.color(active_slot);
        let hex_field = row()
            .debug_selector(|| "bot-av-hex-field".into())
            .items_center()
            .gap_1()
            .flex_shrink_0()
            .child(
                div()
                    .size(px(12.))
                    .rounded(px(3.5))
                    .bg(avatar_rgb_hsla(active_rgb))
                    .border_1()
                    .border_color(Hsla::from(rgba(0x18213b38))),
            )
            .child(
                div().w(px(108.)).flex_shrink_0().child(
                    Input::new(&self.bot_editor.avatar_hex)
                        .h(px(26.))
                        .aria_label(t("Part hex color", "当前部位十六进制色号"))
                        .disabled(busy),
                ),
            );

        let part_actions: Div = match active_slot {
            BotAvatarColorSlot::Background => row().items_center().gap_1().child(
                Button::new("bot-avatar-reroll-bg")
                    .xsmall()
                    .ghost()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(surfaces.line)
                    .icon(Icon::new(Asset::RefreshCw).with_size(px(11.)))
                    .label(t("Re-roll", "换底色"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.bot_editor.avatar.reroll_bg();
                        s.sync_bot_avatar_hex_input(w, cx);
                        cx.notify();
                    })),
            ),
            BotAvatarColorSlot::LeftEye | BotAvatarColorSlot::RightEye => {
                let eye_mode_label = match eye_mode {
                    EyePairMode::Mirror => t("Mirror", "镜像"),
                    EyePairMode::SameDirection => t("Parallel", "同向"),
                };
                let heterochromia_on = !link_eyes;
                row()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("bot-avatar-heterochromia")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_1p5()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(if heterochromia_on {
                                surfaces.accent_edge
                            } else {
                                surfaces.line
                            })
                            .when(heterochromia_on, |b| b.bg(surfaces.tint))
                            .label(t("2-Color", "异色瞳"))
                            .tooltip(t(
                                "Toggle independent left and right eye colors",
                                "开启后可分别为左眼、右眼设置不同颜色",
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.bot_editor.link_eye_colors = !s.bot_editor.link_eye_colors;
                                if s.bot_editor.link_eye_colors {
                                    let c = s.bot_editor.avatar.color(BotAvatarColorSlot::LeftEye);
                                    s.bot_editor.avatar.set_color(
                                        BotAvatarColorSlot::RightEye,
                                        c,
                                        true,
                                    );
                                    s.bot_editor.color_slot = BotAvatarColorSlot::LeftEye;
                                }
                                s.sync_bot_avatar_hex_input(w, cx);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-avatar-eye-mode")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_1p5()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(surfaces.line)
                            .icon(Icon::new(Asset::ArrowRightLeft).with_size(px(11.)))
                            .label(eye_mode_label)
                            .tooltip(t(
                                "Switch between mirror-symmetric eyes and same-direction gaze",
                                "在左右镜像对称与左右同向注视之间切换",
                            ))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                let next = match s.bot_editor.eye_pair_mode {
                                    EyePairMode::Mirror => EyePairMode::SameDirection,
                                    EyePairMode::SameDirection => EyePairMode::Mirror,
                                };
                                s.bot_editor.eye_pair_mode = next;
                                s.bot_editor.avatar.set_eye_pair_mode(next);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-avatar-reroll-eyes")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_1p5()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(surfaces.line)
                            .icon(Icon::new(Asset::RefreshCw).with_size(px(11.)))
                            .label(t("Re-roll", "换眼型"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.bot_editor.avatar.reroll_eyes();
                                s.bot_editor.eye_pair_mode =
                                    s.bot_editor.avatar.inferred_eye_pair_mode();
                                cx.notify();
                            })),
                    )
            }
            BotAvatarColorSlot::Nose => {
                let is_no_nose = avatar.zone_mask(BotAvatarZone::Nose) == 0;
                row()
                    .items_center()
                    .gap_1()
                    .child(
                        Button::new("bot-avatar-no-nose")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_2()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(if is_no_nose {
                                surfaces.accent_edge
                            } else {
                                surfaces.line
                            })
                            .when(is_no_nose, |b| b.bg(surfaces.tint))
                            .label(t("No Nose", "无鼻"))
                            .tooltip(t("Toggle nose visibility", "切换隐藏或显示鼻子"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.bot_editor.avatar.toggle_no_nose();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("bot-avatar-reroll-nose")
                            .xsmall()
                            .ghost()
                            .h(px(26.))
                            .px_2()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(surfaces.line)
                            .icon(Icon::new(Asset::RefreshCw).with_size(px(11.)))
                            .label(t("Re-roll", "换鼻型"))
                            .disabled(busy)
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.bot_editor.avatar.cycle_visible_nose();
                                cx.notify();
                            })),
                    )
            }
            BotAvatarColorSlot::Mouth => row().items_center().gap_1().child(
                Button::new("bot-avatar-reroll-mouth")
                    .xsmall()
                    .ghost()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(surfaces.line)
                    .icon(Icon::new(Asset::RefreshCw).with_size(px(11.)))
                    .label(t("Re-roll", "换嘴型"))
                    .disabled(busy)
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.bot_editor.avatar.reroll_mouth();
                        cx.notify();
                    })),
            ),
        };

        let context_bar = row()
            .id("bot-av-context-bar")
            .debug_selector(|| "bot-av-context-bar".into())
            .w_full()
            .h(px(26.))
            .items_center()
            .justify_between()
            .gap_2()
            .child(hex_field)
            .child(part_actions.debug_selector(|| "bot-av-part-actions".into()));

        // 5. Right Column Layer C: Full-Width 12-Color Pop-Block Swatch Strip (equal-width, zero wrap, contrast checkmark)
        let palette = if active_slot == BotAvatarColorSlot::Background {
            &FACE_BG_SWATCHES
        } else {
            &FEATURE_COLOR_SWATCHES
        };
        let mut swatch_row = row()
            .id("bot-av-swatch-strip")
            .debug_selector(|| "bot-av-swatch-strip".into())
            .w_full()
            .items_center()
            .gap_1();
        for (idx, &sw_color) in palette.iter().enumerate() {
            let is_cur = sw_color == active_rgb;
            let check_fg = Hsla::from(rgb(if sw_color.is_light() {
                0x18213B
            } else {
                0xFFFFFF
            }));
            swatch_row = swatch_row.child(
                div()
                    .id(SharedString::from(format!("bot-av-swatch-{idx}")))
                    .flex_1()
                    .h(px(22.))
                    .rounded(px(6.))
                    .bg(avatar_rgb_hsla(sw_color))
                    .border(if is_cur { px(2.) } else { px(1.) })
                    .border_color(if is_cur {
                        theme.ring
                    } else {
                        Hsla::from(rgba(0x18213b30))
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(is_cur, |d| {
                        d.child(
                            Icon::new(Asset::Check)
                                .with_size(px(11.))
                                .text_color(check_fg),
                        )
                    })
                    .when(!busy, |d| {
                        d.cursor_pointer().on_click(cx.listener(move |s, _, w, cx| {
                            let slot = if s.bot_editor.link_eye_colors
                                && s.bot_editor.color_slot == BotAvatarColorSlot::RightEye
                            {
                                BotAvatarColorSlot::LeftEye
                            } else {
                                s.bot_editor.color_slot
                            };
                            let link = s.bot_editor.link_eye_colors;
                            s.bot_editor.avatar.set_color(slot, sw_color, link);
                            s.sync_bot_avatar_hex_input(w, cx);
                            cx.notify();
                        }))
                    }),
            );
        }

        col()
            .gap_1p5()
            .child(hint(
                t(
                    "Pixel Avatar · Click pixels to paint, or select a part to tune its shape & color",
                    "像素头像 · 点击左侧像素可手绘，切换右侧部位可调色与换造型",
                ),
                cx,
            ))
            .child(
                col()
                    .debug_selector(|| "bot-av-card".into())
                    .p_3()
                    .gap_2p5()
                    .rounded(px(12.))
                    .bg(surfaces.over.opacity(0.45))
                    .border_1()
                    .border_color(surfaces.line)
                    .child(global_bar)
                    .child(
                        row()
                            .w_full()
                            .gap_3p5()
                            .items_center()
                            .child(interactive_preview)
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .child(
                                        div()
                                            .w_full()
                                            .debug_selector(|| "bot-av-part-tabs-wrap".into())
                                            .child(part_tabs),
                                    )
                                    .child(context_bar)
                                    .child(swatch_row),
                            ),
                    ),
            )
    }

    pub(super) fn bot_form(&self, editing: Option<Uuid>, cx: &Context<Self>) -> Div {
        let busy = self.is_processing();
        let agents = agent_tabs(
            "bot-agent",
            t("Bot Agent", "Bot 智能体"),
            self.bot_editor.agent,
            |_| busy,
            |workspace, agent, window, cx| {
                workspace.bot_editor.agent = agent;
                workspace.bot_editor.fast = None;
                workspace
                    .bot_editor
                    .model
                    .update(cx, |input, cx| input.set_value("", window, cx));
                workspace.load_bot_models(cx);
            },
            cx,
        );

        col()
            .gap_2()
            .px_5()
            .py_4()
            .child(div().pr_8().child(heading(if editing.is_some() {
                t("Edit Bot", "编辑 Bot")
            } else {
                t("New Bot", "新建 Bot")
            })))
            .child(hint(
                t(
                    "Bots share dedicated memory across sessions with full access by default. Project sessions can override settings.",
                    "Bot 跨会话共享专属记忆，默认完全访问。项目会话可单独调整。",
                ),
                cx,
            ))
            .child(self.bot_avatar_designer(busy, cx))
            .child(
                col().gap_1p5().child(hint(t("Name", "名称"), cx)).child(
                    Input::new(&self.bot_editor.name)
                        .h(px(ACTION_HEIGHT))
                        .aria_label(t("Bot name", "Bot 名称"))
                        .disabled(busy),
                ),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(hint(t("Agent", "智能体"), cx))
                    .child(agents),
            )
            .child(self.bot_model_field(cx))
            .child(self.bot_preferences(cx))
            .child(self.bot_extension_field(cx))
            .child(
                col()
                    .gap_1p5()
                    .child(hint(
                        t("Role Prompt (System Prompt)", "角色设定（System Prompt）"),
                        cx,
                    ))
                    .child(
                        Textarea::new(&self.bot_editor.prompt)
                            .h(px(100.))
                            .aria_label(t("Bot role prompt", "Bot 角色设定"))
                            .disabled(busy),
                    ),
            )
            .child(
                row()
                    .gap_2()
                    .pt_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .justify_end()
                    .child(self.button("cancel-bot", t("Cancel", "取消"), Click::Cancel, busy, cx))
                    .child(self.action("save-bot", t("Save Bot", "保存 Bot"), Click::Save, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{BotAvatarColorSlot, Form, Language, Store, Workspace, i18n};

    #[gpui::test]
    fn bot_avatar_designer_rows_never_wrap_or_shift_across_tabs(cx: &mut gpui::TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("data");
        let store = Store::open(data).unwrap();
        let library = store.library.clone();
        let unavailable_dir = temp.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable_dir, w, cx);
            ws.error = None;
            ws.view.library = library;
            ws.form = Some(Form::BotEditor(None));
            ws.begin_bot_editor(None, w, cx);
            ws
        });

        let draw = |cx: &mut gpui::VisualTestContext| {
            for _ in 0..3 {
                cx.run_until_parked();
                cx.update(|w, cx| w.draw(cx).clear(cx));
            }
        };

        draw(cx);
        let base_card = cx.debug_bounds("bot-av-card").expect("avatar card bounds");
        let tabs_bounds = cx
            .debug_bounds("bot-av-part-tabs-wrap")
            .expect("part tabs bounds");
        let swatch_bounds = cx
            .debug_bounds("bot-av-swatch-strip")
            .expect("swatch strip bounds");

        // Swatch strip must align flush with the part tabs bar above it
        assert!(
            (f32::from(tabs_bounds.size.width) - f32::from(swatch_bounds.size.width)).abs() <= 1.0,
            "swatch strip width ({:?}) should match part tabs width ({:?})",
            swatch_bounds.size.width,
            tabs_bounds.size.width,
        );
        assert!(
            f32::from(swatch_bounds.size.height) <= 24.0,
            "swatches should stay on a single 22px row, got {:?}",
            swatch_bounds.size.height
        );

        // Verify both English and Chinese locales across all 5 slots (including heterochromia 5-tab mode and widest Eye toolbar)
        for lang in [Language::En, Language::ZhCn] {
            i18n::set_language(lang);
            for (slot, link) in [
                (BotAvatarColorSlot::Background, true),
                (BotAvatarColorSlot::LeftEye, true),
                (BotAvatarColorSlot::LeftEye, false),
                (BotAvatarColorSlot::RightEye, false),
                (BotAvatarColorSlot::Nose, false),
                (BotAvatarColorSlot::Mouth, true),
            ] {
                cx.update(|w, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.bot_editor.color_slot = slot;
                        ws.bot_editor.link_eye_colors = link;
                        ws.sync_bot_avatar_hex_input(w, cx);
                        cx.notify();
                    });
                });
                draw(cx);

                let card = cx.debug_bounds("bot-av-card").expect("card");
                let global_bar = cx.debug_bounds("bot-av-global-bar").expect("global bar");
                let ctx_bar = cx.debug_bounds("bot-av-context-bar").expect("context bar");
                let hex = cx.debug_bounds("bot-av-hex-field").expect("hex field");
                let actions = cx
                    .debug_bounds("bot-av-part-actions")
                    .expect("part actions");

                assert!(
                    f32::from(global_bar.size.height) <= 40.0,
                    "global bar wrapped on {lang:?}: height={:?}",
                    global_bar.size.height
                );
                assert!(
                    (f32::from(card.size.height) - f32::from(base_card.size.height)).abs() <= 1.0,
                    "card height jumped on {lang:?} slot {slot:?} (link={link}): {:?} vs {:?}",
                    card.size.height,
                    base_card.size.height
                );
                let hex_right = f32::from(hex.origin.x) + f32::from(hex.size.width);
                let actions_left = f32::from(actions.origin.x);
                let actions_right = actions_left + f32::from(actions.size.width);
                let ctx_right = f32::from(ctx_bar.origin.x) + f32::from(ctx_bar.size.width);

                assert!(
                    hex_right + 4.0 <= actions_left,
                    "hex input overlapped part actions on {lang:?} {slot:?}: hex_right={hex_right}, actions_left={actions_left}"
                );
                assert!(
                    actions_right <= ctx_right + 0.5,
                    "part actions overflowed context bar on {lang:?} {slot:?}: actions_right={actions_right}, ctx_right={ctx_right}"
                );
            }
        }
        i18n::set_language(Language::En);
    }
}
