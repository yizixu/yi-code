use super::*;
use crate::providers::{self, Action, Installation, Status};
use gpui::component::{progress::Progress, skeleton::Skeleton};
use providers::ResetCredit;

const QUOTA_LABEL_HEIGHT: f32 = 1.4;
const QUOTA_DATE_HEIGHT: f32 = 1.25;
const QUOTA_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(180);
const QUOTA_PREWARM_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
const QUOTA_ACTIVITY_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(3);
const QUOTA_ACTIVITY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(45);

fn format_quota_percent(remaining: f32) -> String {
    if remaining > 0. && remaining < 1. {
        "<1%".to_owned()
    } else {
        format!("{remaining:.0}%")
    }
}

fn quota_color(remaining: f32, dimmed: bool, surfaces: &Surfaces, cx: &App) -> Hsla {
    if dimmed {
        surfaces.mut_fg.opacity(0.55)
    } else if remaining <= 10. {
        surfaces.negative
    } else if remaining <= 20. {
        surfaces.warning
    } else {
        cx.theme().ring
    }
}

fn format_relative_updated(
    updated_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let secs = (now - updated_at).num_seconds().max(0);
    if secs < 60 {
        "刚刚更新".to_owned()
    } else if secs < 3600 {
        format!("{} 分钟前", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时前", secs / 3600)
    } else {
        format!("{} 天前", secs / 86_400)
    }
}

fn format_stale_age(
    updated_at: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    match updated_at {
        Some(time) => {
            let secs = (now - time).num_seconds().max(0);
            if secs < 60 {
                "刷新失败，仍显示刚刚的数据".to_owned()
            } else if secs < 3600 {
                format!("刷新失败，显示 {} 分钟前数据", secs / 60)
            } else if secs < 86_400 {
                format!("刷新失败，显示 {} 小时前数据", secs / 3600)
            } else {
                format!("刷新失败，显示 {} 天前数据", secs / 86_400)
            }
        }
        None => "刷新失败，仍显示上次数据".to_owned(),
    }
}

fn format_quota_reset(
    time: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    dimmed: bool,
    checking: bool,
    with_suffix: bool,
) -> (String, String) {
    let local = time.with_timezone(&chrono::Local);
    let formatted = local.format("%m/%d %H:%M").to_string();
    if dimmed && time <= now {
        let label = if checking {
            "已到期 · 更新中".to_owned()
        } else {
            "已到期".to_owned()
        };
        let tip = format!("原定 {formatted} 自动重置，等待最新数据");
        (label, tip)
    } else {
        let label = if with_suffix {
            format!("{formatted} 重置")
        } else {
            formatted.clone()
        };
        let tip = format!("将于 {formatted} 自动重置");
        (label, tip)
    }
}

fn is_transient_quota_failure(agent: Agent, next: &Status) -> bool {
    agent.supports_quota()
        && next.installation != Installation::Missing
        && next.signed_in != Some(false)
        && !matches!(next.identity, Some(providers::Identity::ApiKey))
        && next.groups.is_empty()
}

#[derive(Debug, PartialEq)]
enum QuotaCacheUpdate {
    None,
    Save(state_store::CachedProviderQuota),
    Remove,
}

fn apply_probe_status(
    card: &mut ProviderCard,
    agent: Agent,
    next: Status,
    action: Option<Action>,
    now_instant: std::time::Instant,
    now_utc: chrono::DateTime<chrono::Utc>,
) -> QuotaCacheUpdate {
    let had_quota = card.has_quota_data();
    let transient_failure = action.is_none() && is_transient_quota_failure(agent, &next);

    if transient_failure && had_quota {
        card.stale = true;
        card.refresh_failed = true;
        card.checked_at = None;
        return QuotaCacheUpdate::None;
    }

    let persist = if !agent.supports_quota() {
        QuotaCacheUpdate::None
    } else if next.signed_in == Some(true) && !next.groups.is_empty() {
        QuotaCacheUpdate::Save(state_store::CachedProviderQuota {
            status: next.clone(),
            updated_at: now_utc,
        })
    } else if next.installation == Installation::Missing
        || next.signed_in == Some(false)
        || matches!(next.identity, Some(providers::Identity::ApiKey))
    {
        QuotaCacheUpdate::Remove
    } else {
        QuotaCacheUpdate::None
    };

    card.status = Some(next);
    card.stale = transient_failure;
    card.refresh_failed = transient_failure;
    if transient_failure {
        card.checked_at = None;
    } else {
        card.checked_at = Some(now_instant);
        card.updated_at = Some(now_utc);
    }
    persist
}

fn usage_placeholder(agent: Agent, cx: &App) -> Div {
    let count = if agent == Agent::AntigravityChat {
        2
    } else {
        1
    };
    col()
        .border_t_1()
        .border_color(Surfaces::new(cx).line)
        .pt_3()
        .gap_3()
        .children((0..count).map(|_| {
            row()
                .gap_4()
                .child(
                    div()
                        .w(rems(6.75))
                        .flex_shrink_0()
                        .child(Skeleton::new().w_3_4().h_3().rounded_md()),
                )
                .child(
                    row()
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
                        .gap_5()
                        .children((0..2).map(|_| {
                            col()
                                .flex_grow_1()
                                .flex_basis(rems(9.))
                                .min_w_0()
                                .gap_1p5()
                                .child(
                                    row()
                                        .h(rems(QUOTA_LABEL_HEIGHT))
                                        .justify_between()
                                        .child(Skeleton::new().h_3().w_1_3().rounded_md())
                                        .child(Skeleton::new().h_3().w_8().rounded_md()),
                                )
                                .child(Skeleton::new().h(px(6.)).rounded_full())
                                .child(row().h(rems(QUOTA_DATE_HEIGHT)).child(
                                    Skeleton::new().w_1_2().h_2().rounded_md().opacity(0.75),
                                ))
                        })),
                )
        }))
        .when(agent == Agent::CodexChat, |body| {
            body.child(
                row()
                    .h(rems(2.5))
                    .justify_between()
                    .child(Skeleton::new().h_3().w_1_2().rounded_md())
                    .child(Skeleton::new().h(px(28.)).w_20().rounded_lg()),
            )
        })
}

fn credit_dates(credit: &ResetCredit) -> String {
    let local = |time: chrono::DateTime<chrono::Utc>| {
        time.with_timezone(&chrono::Local)
            .format("%Y/%m/%d %H:%M")
            .to_string()
    };
    let expiry = credit
        .expires
        .map(|time| format!("{} 到期", local(time)))
        .unwrap_or_else(|| "长期有效".into());
    format!("{} 发放  ·  {expiry}", local(credit.granted))
}

fn quota_meter(
    id: String,
    name: &str,
    quota: &providers::Quota,
    dimmed: bool,
    checking: bool,
    now: chrono::DateTime<chrono::Utc>,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let percent = format_quota_percent(quota.remaining);
    let color = quota_color(quota.remaining, dimmed, surfaces, cx);
    let label_color = if dimmed { surfaces.mut_fg } else { surfaces.sub };
    let value_color = if dimmed {
        surfaces.sub
    } else if quota.remaining <= 20. {
        color
    } else {
        cx.theme().foreground
    };
    col()
        .flex_grow_1()
        .flex_basis(rems(9.))
        .min_w_0()
        .gap_1p5()
        .child(
            row()
                .justify_between()
                .h(rems(QUOTA_LABEL_HEIGHT))
                .gap_1()
                .text_sm()
                .child(
                    div()
                        .text_color(label_color)
                        .child(format!("{}剩余", quota.label)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(value_color)
                        .child(percent.clone()),
                ),
        )
        .child(
            Progress::new(SharedString::from(id))
                .small()
                .value(quota.remaining)
                .color(color)
                .accessibility_label(format!("{} {}剩余 {percent}", name, quota.label)),
        )
        .child(
            row()
                .h(rems(QUOTA_DATE_HEIGHT))
                .text_xs()
                .text_color(if dimmed { surfaces.mut_fg } else { surfaces.sub })
                .when_some(quota.resets_at, |row, time| {
                    let (label, _) = format_quota_reset(time, now, dimmed, checking, true);
                    row.child(label)
                }),
        )
}

fn provider_usage(
    agent: Agent,
    info: &Status,
    card: &ProviderCard,
    disabled: bool,
    cx: &Context<Workspace>,
) -> Div {
    let surfaces = Surfaces::new(cx);
    let dimmed = card.is_dimmed();
    let now = chrono::Utc::now();
    col()
        .border_t_1()
        .border_color(surfaces.line)
        .pt_3()
        .gap_3()
        .when(info.groups.is_empty(), |body| {
            let message = if card.checking {
                "正在刷新额度…"
            } else if matches!(info.identity, Some(providers::Identity::ApiKey)) {
                "API Key 用量请在供应商控制台查看"
            } else {
                "暂时无法获取额度，请稍后刷新"
            };
            body.child(hint(message, cx))
        })
        .children(info.groups.iter().enumerate().map(|(index, group)| {
            row()
                .gap_4()
                .child(
                    div()
                        .w(rems(6.75))
                        .flex_shrink_0()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(if dimmed { surfaces.mut_fg } else { surfaces.soft })
                        .child(group.name.clone()),
                )
                .child(row().flex_1().min_w_0().flex_wrap().gap_5().children(
                    group.windows.iter().enumerate().map(|(position, quota)| {
                        let id = format!("quota-{}-{index}-{position}", agent.name());
                        quota_meter(id, &group.name, quota, dimmed, card.checking, now, &surfaces, cx)
                    }),
                ))
        }))
        .when_some(info.credits.as_ref(), |body, balance| {
            body.child(hint(format!("点数余额 {balance}"), cx))
        })
        .when(
            agent == Agent::CodexChat && (!info.groups.is_empty() || info.reset_credits > 0),
            |body| {
                body.child(
                    row()
                        .min_h(rems(2.5))
                        .gap_3()
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .child(hint(format!("剩余重置次数  {}", info.reset_credits), cx))
                                .children(
                                    info.resets
                                        .iter()
                                        .map(|credit| hint(credit_dates(credit), cx)),
                                ),
                        )
                        .when_some(info.resets.first(), |row, credit| {
                            let credit = credit.clone();
                            row.child(
                                Button::new("reset-codex-limits")
                                    .small()
                                    .outline()
                                    .rounded(px(8.))
                                    .label("重置额度")
                                    .accessibility_label("重置 Codex 额度")
                                    .disabled(disabled || dimmed || !credit.valid())
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        s.confirm_reset(credit.clone(), window, cx)
                                    })),
                            )
                        }),
                )
            },
        )
        .when(!info.groups.is_empty(), |body| {
            if card.checking {
                body.child(hint("正在更新额度，当前显示上次快照…", cx))
            } else if card.refresh_failed {
                body.child(
                    div()
                        .text_xs()
                        .text_color(surfaces.warning)
                        .child(format_stale_age(card.updated_at, now)),
                )
            } else if let Some(updated_at) = card.updated_at {
                body.child(hint(format_relative_updated(updated_at, now), cx))
            } else {
                body
            }
        })
}

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct ProviderPreferences {
    #[serde(default = "default_true")]
    codex: bool,
    #[serde(default = "default_true")]
    antigravity: bool,
    #[serde(default = "default_true")]
    opencode: bool,
    #[serde(default = "default_true")]
    codebuddy: bool,
    #[serde(default = "default_true")]
    pi: bool,
}

impl Default for ProviderPreferences {
    fn default() -> Self {
        Self {
            codex: true,
            antigravity: true,
            opencode: true,
            codebuddy: true,
            pi: true,
        }
    }
}

#[derive(Default)]
pub(super) struct ProviderCard {
    status: Option<Status>,
    checked_at: Option<std::time::Instant>,
    updated_at: Option<chrono::DateTime<chrono::Utc>>,
    checking: bool,
    stale: bool,
    refresh_failed: bool,
    activity_refresh_gen: u64,
    action: Option<Action>,
    feedback: Option<Result<String, String>>,
}

impl ProviderCard {
    fn is_dimmed(&self) -> bool {
        self.checking || self.stale || self.refresh_failed
    }

    fn has_quota_data(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|info| info.signed_in == Some(true) && !info.groups.is_empty())
    }
}

impl Settings {
    pub(in crate::ui) fn hydrate_cached_quotas(
        &mut self,
        cached: &BTreeMap<String, state_store::CachedProviderQuota>,
    ) {
        for agent in Agent::ALL {
            if !agent.supports_quota() {
                continue;
            }
            if let Some(entry) = cached.get(agent.name())
                && entry.status.signed_in == Some(true)
                && !entry.status.groups.is_empty()
            {
                let card = &mut self.provider_cards[agent as usize];
                if card.status.is_none() {
                    card.status = Some(entry.status.clone());
                    card.updated_at = Some(entry.updated_at);
                    card.checked_at = None;
                    card.stale = true;
                }
            }
        }
    }
    pub(in crate::ui) fn provider_enabled(&self, agent: Agent) -> bool {
        match agent {
            Agent::CodexChat => self.providers.codex,
            Agent::AntigravityChat => self.providers.antigravity,
            Agent::OpenCodeChat => self.providers.opencode,
            Agent::CodeBuddyChat => self.providers.codebuddy,
            Agent::PiChat => self.providers.pi,
        }
    }

    pub(in crate::ui) fn can_use_provider(&self, agent: Agent) -> bool {
        self.provider_enabled(agent) && self.provider_cards[agent as usize].action.is_none()
    }

    pub(in crate::ui) fn can_probe_provider(&self, agent: Agent) -> bool {
        self.can_use_provider(agent)
            && self.provider_cards[agent as usize]
                .status
                .as_ref()
                .is_none_or(|status| status.installation != Installation::Missing)
    }

    pub(in crate::ui) fn provider_login_state(&self, agent: Agent) -> (bool, bool) {
        let card = &self.provider_cards[agent as usize];
        let logging_in = card.action == Some(Action::Login);
        let busy = card.checking || card.action.is_some();
        (logging_in, busy)
    }
}

impl Workspace {
    pub(in crate::ui) fn cli_provider(
        &mut self,
        action: yi_code::cli::Provider,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value> {
        use anyhow::{bail, ensure};
        use serde_json::json;
        use yi_code::cli::{Provider as P, ProviderOperation as Op};
        match action {
            P::Models { .. } => unreachable!("已处理的供应商模型查询"),
            P::Refresh => {
                self.refresh_providers(cx);
                Ok(json!({"accepted": true}))
            }
            P::List => Ok(json!(Agent::ALL.map(|agent| {
                let card = &self.settings.provider_cards[agent as usize];
                json!({"agent": agent.name(), "enabled": self.settings.provider_enabled(agent),
                    "installation": card.status.as_ref().map(|status| match status.installation { Installation::Missing => "missing", Installation::Managed => "managed", Installation::External => "external" }),
                    "signed_in": card.status.as_ref().and_then(|status| status.signed_in),
                    "busy": card.checking || card.action.is_some(),
                    "error": card.feedback.as_ref().and_then(|result| result.as_ref().err()),
                })
            }))),
            P::Enable { agent } | P::Disable { agent } => {
                super::super::cli_commands::require_terminal_user(sender, "修改供应商状态")?;
                let enabled = matches!(action, P::Enable { .. });
                self.toggle_provider(agent.into(), enabled, cx);
                if let Some(error) = &self.settings.error { bail!("{error}"); }
                Ok(json!({"enabled": enabled}))
            }
            P::Manage { agent, operation } => {
                super::super::cli_commands::require_terminal_user(sender, "管理供应商")?;
                let agent = agent.into();
                let card = &self.settings.provider_cards[agent as usize];
                ensure!(!card.checking && card.action.is_none(), "供应商正在处理中");
                ensure!(!self.chats.provider_busy(&self.view.library, agent), "有会话正在使用此供应商");
                let operation = match operation { Op::Install => Action::Install, Op::Uninstall => Action::Uninstall, Op::Login => Action::Login, Op::Logout => Action::Logout };
                self.request_provider_action(agent, operation, w, cx);
                Ok(json!({"accepted": true}))
            }
        }
    }

    fn confirm_reset(&mut self, credit: ResetCredit, window: &mut Window, cx: &mut Context<Self>) {
        let card = &self.settings.provider_cards[Agent::CodexChat as usize];
        let Some(info) = &card.status else { return };
        let identity = info
            .identity
            .as_ref()
            .map(providers::Identity::label)
            .unwrap_or("当前 Codex 账号");
        let detail = format!(
            "{identity}\n将消耗 1 次重置机会，同时重置 5 小时和每周额度。此操作无法撤销。\n{}",
            credit_dates(&credit)
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            "重置 Codex 额度？",
            Some(&detail),
            &["取消", "确认重置"],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |s, cx| s.reset_codex(credit, cx));
            }
        })
        .detach();
    }

    fn reset_codex(&mut self, credit: ResetCredit, cx: &mut Context<Self>) {
        let agent = Agent::CodexChat;
        let card = &mut self.settings.provider_cards[agent as usize];
        if card.checking || card.action.is_some() {
            return;
        }
        if !credit.valid()
            || !card
                .status
                .as_ref()
                .is_some_and(|info| info.resets.contains(&credit))
        {
            self.run_provider_action(agent, None, cx);
            return;
        }
        card.checking = true;
        card.feedback = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let result =
                crate::codex_chat::reset_limits(&credit.id).map_err(|error| error.to_string());
            (providers::status(agent), result)
        });
        cx.spawn(async move |this, cx| {
            let (status, result) = task.await;
            let _ = this.update(cx, |s, cx| {
                let cache_update = apply_probe_status(
                    &mut s.settings.provider_cards[agent as usize],
                    agent,
                    status,
                    None,
                    std::time::Instant::now(),
                    chrono::Utc::now(),
                );
                let notice = match &result {
                    Ok(msg) => (notices::NoticeLevel::Success, format!("Codex · {msg}")),
                    Err(err) => (
                        notices::NoticeLevel::Error,
                        format!("Codex 额度重置失败 · {err}"),
                    ),
                };
                let card = &mut s.settings.provider_cards[agent as usize];
                card.feedback = Some(result);
                card.checking = false;
                s.apply_quota_cache_update(agent, cache_update, cx);
                s.push_notice(notice.0, notice.1, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_quota_cache_update(
        &mut self,
        agent: Agent,
        update: QuotaCacheUpdate,
        cx: &mut Context<Self>,
    ) {
        let changed = match update {
            QuotaCacheUpdate::None => false,
            QuotaCacheUpdate::Save(snapshot) => {
                self.ui_state
                    .set_provider_quota(agent.name(), Some(snapshot))
            }
            QuotaCacheUpdate::Remove => self.ui_state.set_provider_quota(agent.name(), None),
        };
        if changed {
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn refresh_providers(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            self.run_provider_action(agent, None, cx);
        }
    }

    pub(in crate::ui) fn start_quota_prewarm(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) || self.cli_host {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(QUOTA_PREWARM_DELAY).await;
            let _ = this.update(cx, |s, cx| s.ensure_quota_fresh(cx));
        })
        .detach();
    }

    pub(in crate::ui) fn note_quota_activity(&mut self, agent: Agent, cx: &mut Context<Self>) {
        if cfg!(test)
            || self.cli_host
            || !agent.supports_quota()
            || !self.settings.provider_enabled(agent)
        {
            return;
        }
        let card = &mut self.settings.provider_cards[agent as usize];
        if card.checking || card.action.is_some() {
            return;
        }
        if card
            .checked_at
            .is_some_and(|checked| checked.elapsed() < QUOTA_ACTIVITY_COOLDOWN)
        {
            return;
        }
        card.activity_refresh_gen = card.activity_refresh_gen.wrapping_add(1);
        let expected = card.activity_refresh_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(QUOTA_ACTIVITY_DEBOUNCE)
                .await;
            let _ = this.update(cx, |s, cx| {
                if !s.settings.provider_enabled(agent) {
                    return;
                }
                let card = &s.settings.provider_cards[agent as usize];
                if card.activity_refresh_gen != expected
                    || card.checking
                    || card.action.is_some()
                    || card
                        .checked_at
                        .is_some_and(|checked| checked.elapsed() < QUOTA_ACTIVITY_COOLDOWN)
                {
                    return;
                }
                s.run_provider_action(agent, None, cx);
            });
        })
        .detach();
    }

    pub(in crate::ui) fn ensure_quota_fresh(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            if !agent.supports_quota() || !self.settings.provider_enabled(agent) {
                continue;
            }
            let card = &self.settings.provider_cards[agent as usize];
            let stale = card.status.is_none()
                || card.stale
                || card
                    .checked_at
                    .is_none_or(|checked| checked.elapsed() >= QUOTA_CACHE_TTL);
            if stale && !card.checking && card.action.is_none() {
                self.run_provider_action(agent, None, cx);
            }
        }
    }

    pub(in crate::ui) fn refresh_enabled_providers(&mut self, cx: &mut Context<Self>) {
        let mut refreshed = false;
        for agent in Agent::ALL {
            if agent.supports_quota() && self.settings.provider_enabled(agent) {
                self.run_provider_action(agent, None, cx);
                refreshed = true;
            }
        }
        if !refreshed {
            self.refresh_providers(cx);
        }
    }

    pub(in crate::ui) fn quota_lowest_remaining(&self) -> Option<f32> {
        Agent::ALL
            .into_iter()
            .filter(|&agent| agent.supports_quota() && self.settings.provider_enabled(agent))
            .filter_map(|agent| self.settings.provider_cards[agent as usize].status.as_ref())
            .flat_map(|status| status.groups.iter())
            .flat_map(|group| group.windows.iter())
            .map(|quota| quota.remaining)
            .reduce(f32::min)
    }

    pub(in crate::ui) fn quota_popover_panel(
        &self,
        weak: gpui::WeakEntity<Workspace>,
        popover: gpui::WeakEntity<gpui::component::popover::PopoverState>,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let now = chrono::Utc::now();
        let enabled: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|&agent| agent.supports_quota() && self.settings.provider_enabled(agent))
            .collect();
        let checking = enabled
            .iter()
            .any(|&agent| self.settings.provider_cards[agent as usize].checking);
        let latest_updated = enabled
            .iter()
            .filter_map(|&agent| self.settings.provider_cards[agent as usize].updated_at)
            .max();
        let header_status = if checking {
            Some("更新中…".to_owned())
        } else {
            latest_updated.map(|time| format_relative_updated(time, now))
        };
        let weak_refresh = weak.clone();
        let weak_reset = weak.clone();
        let popover_reset = popover.clone();
        let weak_manage = weak;

        let body = if enabled.is_empty() {
            col()
                .py_1p5()
                .child(hint("未启用任何供应商，点击右上角设置图标开启。", cx))
        } else {
            col()
                .py_0p5()
                .gap_3p5()
                .children(enabled.into_iter().enumerate().map(|(idx, agent)| {
                let card = &self.settings.provider_cards[agent as usize];
                let status = card.status.as_ref();
                let dimmed = card.is_dimmed();
                let installation = status.map(|info| info.installation);
                let signed_in = status.and_then(|info| info.signed_in);
                let identity_sub = match installation {
                    None | Some(Installation::Missing) => None,
                    Some(_) => status
                        .and_then(|info| info.credits.as_ref().map(|c| format!("余额 {c}")))
                        .or_else(|| {
                            (signed_in == Some(true)).then(|| {
                                status
                                    .and_then(|info| info.identity.as_ref())
                                    .map(|id| id.label().to_owned())
                                    .unwrap_or_default()
                            })
                        })
                        .filter(|text| !text.is_empty()),
                };
                let (subtitle, subtitle_tip) = if status.is_none() {
                    (Some("查询中…".to_owned()), Some("正在查询账号与额度…".to_owned()))
                } else if card.checking {
                    let tip = match (&identity_sub, card.updated_at) {
                        (Some(id), Some(updated)) => {
                            format!("{id} · 上次更新：{}", format_relative_updated(updated, now))
                        }
                        (Some(id), None) => format!("{id} · 正在更新额度"),
                        (None, Some(updated)) => {
                            format!("正在更新额度 · 上次更新：{}", format_relative_updated(updated, now))
                        }
                        (None, None) => "正在更新额度…".to_owned(),
                    };
                    (Some("更新中…".to_owned()), Some(tip))
                } else {
                    (identity_sub.clone(), identity_sub)
                };

                col()
                    .gap_3()
                    .when(idx > 0, |section| {
                        section.pt_3p5().border_t_1().border_color(surfaces.line)
                    })
                    .child(
                        row()
                            .justify_between()
                            .gap_2()
                            .child(
                                row()
                                    .min_w_0()
                                    .gap_1p5()
                                    .child(agent_icon(agent, cx).with_size(px(14.)))
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child(agent.name()),
                                    )
                                    .when_some(
                                        status.and_then(|info| info.plan.as_ref()),
                                        |r, plan| {
                                            let tip = plan.clone();
                                            r.child(
                                                div()
                                                    .id(SharedString::from(format!(
                                                        "quota-plan-{}",
                                                        agent.name()
                                                    )))
                                                    .px_1p5()
                                                    .py(px(1.))
                                                    .rounded(px(5.))
                                                    .bg(surfaces.over)
                                                    .text_xs()
                                                    .text_color(if dimmed {
                                                        surfaces.mut_fg
                                                    } else {
                                                        surfaces.sub
                                                    })
                                                    .truncate()
                                                    .tooltip(move |w, cx| {
                                                        Tooltip::new(tip.clone()).build(w, cx)
                                                    })
                                                    .child(plan.clone()),
                                            )
                                        },
                                    ),
                            )
                            .when_some(subtitle, |r, text| {
                                let tip = subtitle_tip.unwrap_or_else(|| text.clone());
                                r.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "quota-sub-{}",
                                            agent.name()
                                        )))
                                        .max_w(px(130.))
                                        .truncate()
                                        .text_xs()
                                        .text_color(surfaces.mut_fg)
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(tip.clone()).build(w, cx)
                                        })
                                        .child(text),
                                )
                            }),
                    )
                    .child(match status {
                        None => col()
                            .gap_2()
                            .children((0..2).map(|_| {
                                col()
                                    .gap_1()
                                    .child(
                                        row()
                                            .justify_between()
                                            .child(Skeleton::new().h(px(10.)).w_1_3().rounded_sm())
                                            .child(Skeleton::new().h(px(10.)).w_8().rounded_sm()),
                                    )
                                    .child(Skeleton::new().h(px(5.)).rounded_full())
                            })),
                        Some(info) if info.installation == Installation::Missing => {
                            col().child(hint("尚未安装 CLI", cx))
                        }
                        Some(info) if info.signed_in == Some(false) => {
                            col().child(hint("尚未登录账号", cx))
                        }
                        Some(info) if info.groups.is_empty() => {
                            let message = if card.checking {
                                "正在刷新额度…"
                            } else if matches!(info.identity, Some(providers::Identity::ApiKey)) {
                                "API Key 用量请在供应商控制台查看"
                            } else {
                                "暂时无法获取额度，请稍后刷新"
                            };
                            col().child(hint(message, cx))
                        }
                        Some(info) => {
                            let show_group_name = info.groups.len() > 1;
                            col()
                                .gap_3p5()
                                .children(info.groups.iter().enumerate().map(|(gi, group)| {
                                    col()
                                        .gap_2p5()
                                        .when(show_group_name, |g| {
                                            g.child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(if dimmed {
                                                        surfaces.mut_fg
                                                    } else {
                                                        surfaces.soft
                                                    })
                                                    .child(group.name.clone()),
                                            )
                                        })
                                        .children(group.windows.iter().enumerate().map(
                                            |(wi, quota)| {
                                                let percent = format_quota_percent(quota.remaining);
                                                let color = quota_color(
                                                    quota.remaining,
                                                    dimmed,
                                                    &surfaces,
                                                    cx,
                                                );
                                                let label_color = if dimmed {
                                                    surfaces.mut_fg
                                                } else {
                                                    surfaces.sub
                                                };
                                                let value_color = if dimmed {
                                                    surfaces.sub
                                                } else if quota.remaining <= 20. {
                                                    color
                                                } else {
                                                    cx.theme().foreground
                                                };
                                                col()
                                                    .gap_1p5()
                                                    .child(
                                                        row()
                                                            .justify_between()
                                                            .gap_2()
                                                            .text_xs()
                                                            .child(
                                                                div()
                                                                    .text_color(label_color)
                                                                    .child(format!(
                                                                        "{}剩余",
                                                                        quota.label
                                                                    )),
                                                            )
                                                            .child(
                                                                row()
                                                                    .gap_1p5()
                                                                    .when_some(
                                                                        quota.resets_at,
                                                                        |r, time| {
                                                                            let (label, tip) =
                                                                                format_quota_reset(
                                                                                    time,
                                                                                    now,
                                                                                    dimmed,
                                                                                    card.checking,
                                                                                    false,
                                                                                );
                                                                            r.child(
                                                                                div()
                                                                                    .id(SharedString::from(format!(
                                                                                        "quota-reset-at-{}-{gi}-{wi}",
                                                                                        agent.name()
                                                                                    )))
                                                                                    .text_color(
                                                                                        surfaces
                                                                                            .mut_fg,
                                                                                    )
                                                                                    .tooltip(move |w, cx| {
                                                                                        Tooltip::new(tip.clone()).build(w, cx)
                                                                                    })
                                                                                    .child(label),
                                                                            )
                                                                        },
                                                                    )
                                                                    .child(
                                                                        div()
                                                                            .font_weight(
                                                                                FontWeight::SEMIBOLD,
                                                                            )
                                                                            .text_color(value_color)
                                                                            .child(percent.clone()),
                                                                    ),
                                                            ),
                                                    )
                                                    .child(
                                                        Progress::new(SharedString::from(format!(
                                                            "hover-quota-{}-{gi}-{wi}",
                                                            agent.name()
                                                        )))
                                                        .small()
                                                        .value(quota.remaining)
                                                        .color(color)
                                                        .accessibility_label(format!(
                                                            "{} {}剩余 {percent}",
                                                            group.name, quota.label
                                                        )),
                                                    )
                                            },
                                        ))
                                }))
                                .when(
                                    agent == Agent::CodexChat && info.reset_credits > 0,
                                    |section| {
                                        let card_busy =
                                            card.checking || card.action.is_some() || dimmed;
                                        let weak_reset = weak_reset.clone();
                                        let popover_reset = popover_reset.clone();
                                        section.child(
                                            row()
                                                .justify_between()
                                                .items_center()
                                                .gap_2()
                                                .pt_0p5()
                                                .child(hint(
                                                    format!("可用重置次数 {}", info.reset_credits),
                                                    cx,
                                                ))
                                                .when_some(info.resets.first(), |r, credit| {
                                                    let credit = credit.clone();
                                                    let tip = credit_dates(&credit);
                                                    r.child(
                                                        Button::new("popover-reset-codex-limits")
                                                            .xsmall()
                                                            .outline()
                                                            .rounded(px(7.))
                                                            .label("重置")
                                                            .accessibility_label("重置 Codex 额度")
                                                            .tooltip(tip)
                                                            .disabled(card_busy || !credit.valid())
                                                            .on_click(move |_, window, cx| {
                                                                let _ = popover_reset.update(
                                                                    cx,
                                                                    |state, cx| {
                                                                        state.dismiss(window, cx);
                                                                    },
                                                                );
                                                                let _ = weak_reset.update(
                                                                    cx,
                                                                    |s, cx| {
                                                                        s.confirm_reset(
                                                                            credit.clone(),
                                                                            window,
                                                                            cx,
                                                                        );
                                                                    },
                                                                );
                                                            }),
                                                    )
                                                }),
                                        )
                                    },
                                )
                                .when(card.refresh_failed && !card.checking, |section| {
                                    section.child(
                                        div()
                                            .text_xs()
                                            .text_color(surfaces.warning)
                                            .child(format_stale_age(card.updated_at, now)),
                                    )
                                })
                        }
                    })
            }))
        };

        col()
            .w_full()
            .p_3p5()
            .gap_3()
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_1p5()
                            .child(
                                Icon::new(gpui::assets::IconName::Gauge)
                                    .with_size(px(14.))
                                    .text_color(cx.theme().ring),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("额度概览"),
                            )
                            .when_some(header_status, |r, text| {
                                r.child(
                                    div()
                                        .text_xs()
                                        .text_color(surfaces.mut_fg)
                                        .child(text),
                                )
                            }),
                    )
                    .child(
                        row()
                            .gap_1()
                            .child(
                                Button::new("quota-hover-refresh")
                                    .ghost()
                                    .small()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .icon(IconName::RefreshCw)
                                    .loading(checking)
                                    .disabled(checking)
                                    .accessibility_label("刷新额度")
                                    .tooltip("刷新额度")
                                    .on_click(move |_, _, cx| {
                                        let _ = weak_refresh
                                            .update(cx, |s, cx| s.refresh_enabled_providers(cx));
                                    }),
                            )
                            .child(
                                Button::new("quota-hover-manage")
                                    .ghost()
                                    .small()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .icon(IconName::Settings)
                                    .accessibility_label("管理供应商额度")
                                    .tooltip("前往供应商设置")
                                    .on_click(move |_, window, cx| {
                                        let _ = popover.update(cx, |state, cx| {
                                            state.dismiss(window, cx);
                                        });
                                        let _ = weak_manage.update(cx, |s, cx| {
                                            s.open_providers_settings(window, cx)
                                        });
                                    }),
                            ),
                    ),
            )
            .child(div().h(px(1.)).bg(surfaces.line))
            .child(
                scroll_edges::VerticalScroll::new(body.id("quota-hover-scroll"))
                    .max_h(px(440.))
                    .scrollbar(),
            )
    }

    fn toggle_provider(&mut self, agent: Agent, enabled: bool, cx: &mut Context<Self>) {
        let old = self.settings.providers;
        match agent {
            Agent::CodexChat => self.settings.providers.codex = enabled,
            Agent::AntigravityChat => self.settings.providers.antigravity = enabled,
            Agent::OpenCodeChat => self.settings.providers.opencode = enabled,
            Agent::CodeBuddyChat => self.settings.providers.codebuddy = enabled,
            Agent::PiChat => self.settings.providers.pi = enabled,
        }
        let result = self
            .settings
            .save(self.settings.appearance.clone(), self.settings.general);
        if let Err(error) = result {
            self.settings.providers = old;
            self.settings.error = Some(format!("保存供应商设置失败 · {error:#}"));
        } else {
            self.settings.error = None;
        }
        cx.notify();
    }

    pub(in crate::ui) fn request_provider_action(
        &mut self,
        agent: Agent,
        action: Action,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(action, Action::Uninstall | Action::Logout) {
            let title = format!("{} {}？", action.label(), agent.name());
            let detail = if action == Action::Uninstall {
                "将移除本机 CLI。项目和会话记录会保留。"
            } else {
                "将退出本机 CLI 的账号，重新登录后可继续使用。"
            };
            let answer = w.prompt(
                PromptLevel::Warning,
                &title,
                Some(detail),
                &["取消", action.label()],
                cx,
            );
            cx.spawn(async move |this, cx| {
                if answer.await == Ok(1) {
                    let _ = this.update(cx, |s, cx| s.run_provider_action(agent, Some(action), cx));
                }
            })
            .detach();
        } else {
            self.run_provider_action(agent, Some(action), cx);
        }
    }

    fn run_provider_action(
        &mut self,
        agent: Agent,
        action: Option<Action>,
        cx: &mut Context<Self>,
    ) {
        let card = &mut self.settings.provider_cards[agent as usize];
        if card.checking || card.action.is_some() {
            return;
        }
        if let Some(action) = action {
            if self.chats.provider_busy(&self.view.library, agent) {
                card.feedback = Some(Err("有会话正在使用此供应商，请结束本轮后重试。".into()));
                cx.notify();
                return;
            }
            if matches!(action, Action::Login | Action::Logout | Action::Uninstall) {
                self.chats.release_provider(&self.view.library, agent);
            }
            card.action = Some(action);
            card.feedback = None;
        } else {
            card.checking = true;
        }
        let task = cx.background_executor().spawn(async move {
            let result = action.map(|action| providers::perform(agent, action));
            (providers::status(agent), result)
        });
        cx.spawn(async move |this, cx| {
            let (status, result) = task.await;
            let _ = this.update(cx, |s, cx| {
                let card = &mut s.settings.provider_cards[agent as usize];
                card.checking = false;
                card.action = None;
                if let Some((action, result)) = action.zip(result) {
                    card.feedback = result
                        .and_then(|()| {
                            let confirmed = match action {
                                Action::Install => status.installation != Installation::Missing,
                                Action::Uninstall => status.installation == Installation::Missing,
                                Action::Login => {
                                    !agent.supports_quota() || status.signed_in == Some(true)
                                }
                                Action::Logout => {
                                    !agent.supports_quota() || status.signed_in == Some(false)
                                }
                            };
                            anyhow::ensure!(confirmed, "CLI 返回后未能确认状态已更新");
                            Ok(
                                (action != Action::Login)
                                    .then(|| format!("{}完成", action.label())),
                            )
                        })
                        .map_err(|error| format!("{}失败 · {error:#}", action.label()))
                        .transpose();
                }
                let login_succeeded = action == Some(Action::Login)
                    && status.signed_in == Some(true)
                    && card.feedback.as_ref().is_none_or(Result::is_ok);
                let login_failure = if action == Some(Action::Login) && !s.settings.open {
                    card.feedback
                        .as_ref()
                        .and_then(|res| res.as_ref().err().cloned())
                } else {
                    None
                };
                let cache_update = apply_probe_status(
                    card,
                    agent,
                    status,
                    action,
                    std::time::Instant::now(),
                    chrono::Utc::now(),
                );
                s.apply_quota_cache_update(agent, cache_update, cx);
                if login_succeeded {
                    s.chats.clear_auth_errors(&s.view.library, agent);
                } else if let Some(error) = login_failure {
                    s.chats
                        .report_provider_login_error(&s.view.library, agent, error);
                }
                if let Some(action) = action {
                    match s.settings.provider_cards[agent as usize].feedback.clone() {
                        Some(Err(err)) => {
                            s.push_notice(
                                notices::NoticeLevel::Error,
                                format!("{} · {err}", agent.name()),
                                cx,
                            );
                        }
                        Some(Ok(msg)) => {
                            s.push_notice(
                                notices::NoticeLevel::Success,
                                format!("{} · {msg}", agent.name()),
                                cx,
                            );
                        }
                        None if login_succeeded => {
                            s.push_notice(
                                notices::NoticeLevel::Success,
                                format!("{} · {}完成", agent.name(), action.label()),
                                cx,
                            );
                        }
                        None => {}
                    }
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn provider_options(&self, cx: &Context<Self>) -> Div {
        let checking = self
            .settings
            .provider_cards
            .iter()
            .any(|card| card.checking);
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(
                row().justify_between().child(heading("供应商")).child(
                    Button::new("refresh-providers")
                        .small()
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .loading(checking)
                        .disabled(checking)
                        .label("刷新状态")
                        .accessibility_label("刷新状态")
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_providers(cx))),
                ),
            )
            .children(Agent::ALL.map(|agent| self.provider_card(agent, cx)))
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
    }

    fn provider_menu(
        agent: Agent,
        installation: Option<Installation>,
        signed_in: Option<bool>,
        disabled: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let weak = cx.weak_entity();
        Button::new(("provider-actions", agent as usize))
            .ghost()
            .size(px(30.))
            .rounded(px(8.))
            .icon(gpui::assets::IconName::Ellipsis)
            .accessibility_label(format!("管理 {}", agent.name()))
            .tooltip("更多操作")
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let item = |action: Action| {
                    let weak = weak.clone();
                    PopupMenuItem::new(action.label()).on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |s, cx| {
                            s.request_provider_action(agent, action, window, cx)
                        });
                    })
                };
                let menu = if matches!(agent, Agent::PiChat | Agent::OpenCodeChat)
                    && signed_in == Some(true)
                {
                    menu.item(item(Action::Login))
                        .item(item(Action::Logout))
                        .separator()
                } else if signed_in != Some(false) {
                    menu.item(item(Action::Logout)).separator()
                } else {
                    menu
                };
                if installation == Some(Installation::External) {
                    menu.item(
                        PopupMenuItem::new("系统卸载")
                            .on_click(|_, _, cx| cx.open_url("ms-settings:appsfeatures")),
                    )
                } else {
                    menu.item(item(Action::Uninstall))
                }
            })
    }

    fn provider_card(&self, agent: Agent, cx: &Context<Self>) -> Div {
        let card = &self.settings.provider_cards[agent as usize];
        let status = card.status.as_ref();
        let installation = status.map(|info| info.installation);
        let signed_in = status.and_then(|info| info.signed_in);
        let identity = match installation {
            None => {
                if agent.supports_quota() {
                    "正在读取账号和额度…"
                } else {
                    "正在检测本地 CLI 状态…"
                }
            }
            Some(Installation::Missing) => "尚未安装 CLI",
            Some(_) => match signed_in {
                Some(true) => status
                    .and_then(|info| info.identity.as_ref().map(providers::Identity::label))
                    .unwrap_or("已登录"),
                Some(false) => match agent {
                    Agent::OpenCodeChat => "已安装 · 点击登录配置模型（opencode auth login）",
                    Agent::CodeBuddyChat => "已安装 · 点击登录并在终端输入 /login",
                    Agent::PiChat => "已安装 · 点击登录并在终端输入 /login（支持 DeepSeek 等模型）",
                    _ => "已安装 · 尚未登录",
                },
                None => "已安装 · 无法确认登录状态",
            },
        }
        .to_owned();
        let disabled = card.checking || card.action.is_some();
        let surfaces = Surfaces::new(cx);
        col()
            .w_full()
            .rounded(px(16.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .px_4()
            .py_3()
            .gap_3()
            .child(
                row()
                    .gap_3()
                    .child(
                        row()
                            .justify_center()
                            .flex_shrink_0()
                            .size(px(42.))
                            .rounded(px(12.))
                            .bg(surfaces.tint)
                            .child(agent_icon(agent, cx).with_size(px(23.))),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(heading(agent.name()).text_base())
                                    .when_some(
                                        status.and_then(|info| info.plan.as_ref()),
                                        |row, plan| {
                                            row.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(surfaces.soft)
                                                    .bg(surfaces.over)
                                                    .rounded(px(6.))
                                                    .px_2()
                                                    .py_0p5()
                                                    .child(plan.clone()),
                                            )
                                        },
                                    ),
                            )
                            .child(
                                row()
                                    .gap_1p5()
                                    .when(signed_in == Some(true), |row| {
                                        row.child(dot(true, cx).flex_shrink_0())
                                    })
                                    .child(
                                        hint(identity.clone(), cx).text_sm().truncate().tooltip(
                                            move |window, cx| {
                                                Tooltip::new(identity.clone()).build(window, cx)
                                            },
                                        ),
                                    ),
                            ),
                    )
                    .when_some(installation, |row, installation| {
                        let action = if installation == Installation::Missing {
                            Some(Action::Install)
                        } else if signed_in != Some(true) {
                            Some(Action::Login)
                        } else {
                            None
                        };
                        row.when_some(action, |row, action| {
                            row.child(
                                Button::new((agent.name(), action as usize))
                                    .small()
                                    .primary()
                                    .rounded(px(8.))
                                    .label(action.label())
                                    .accessibility_label(format!(
                                        "{} {}",
                                        action.label(),
                                        agent.name()
                                    ))
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.request_provider_action(agent, action, w, cx)
                                    })),
                            )
                        })
                    })
                    .child(
                        Switch::new(("enable-provider", agent as usize))
                            .accessibility_label(format!("启用 {}", agent.name()))
                            .checked(self.settings.provider_enabled(agent))
                            .on_click(cx.listener(move |s, on: &bool, _, cx| {
                                s.toggle_provider(agent, *on, cx)
                            })),
                    )
                    .when(
                        installation.is_some_and(|kind| kind != Installation::Missing),
                        |row| {
                            row.child(Self::provider_menu(
                                agent,
                                installation,
                                signed_in,
                                disabled,
                                cx,
                            ))
                        },
                    ),
            )
            .when(agent.supports_quota() && status.is_none() && card.checking, |d| {
                d.child(usage_placeholder(agent, cx))
            })
            .when_some(
                status.filter(|info| agent.supports_quota() && info.signed_in == Some(true)),
                |d, info| d.child(provider_usage(agent, info, card, disabled, cx)),
            )
            .when_some(
                (status.is_some() && !agent.supports_quota() && signed_in != Some(true)).then(|| {
                    let missing = installation == Some(Installation::Missing);
                    match (agent, missing) {
                        (Agent::OpenCodeChat, true) => {
                            "通过标准 ACP（opencode acp）接入多模型，可点击「安装」一键全局安装 opencode-ai。"
                        }
                        (Agent::OpenCodeChat, false) => {
                            "点击「登录」或在终端运行 opencode auth login 配置模型源后即可使用。"
                        }
                        (Agent::CodeBuddyChat, true) => {
                            "通过标准 ACP（codebuddy --acp）接入腾讯 CodeBuddy，可点击「安装」全局安装 @tencent-ai/codebuddy-code。"
                        }
                        (Agent::CodeBuddyChat, false) => {
                            "点击「登录」并在终端输入 /login 完成认证后即可使用。"
                        }
                        (Agent::PiChat, true) => {
                            "通过 Pi RPC（pi --mode rpc）接入 DeepSeek 及多模型，可点击「安装」全局安装 @mariozechner/pi-coding-agent。"
                        }
                        (Agent::PiChat, false) => {
                            "点击「登录」并在终端输入 /login 配置 DeepSeek 等模型源，或设置 DEEPSEEK_API_KEY 环境变量后即可使用。"
                        }
                        _ => "",
                    }
                })
                .filter(|note| !note.is_empty()),
                |card, note| {
                    card.child(
                        div()
                            .border_t_1()
                            .border_color(surfaces.line)
                            .pt_2p5()
                            .child(hint(note, cx)),
                    )
                },
            )
            .when_some(card.action, |d, action| {
                d.child(hint(
                    if action == Action::Login {
                        if agent.supports_quota() {
                            "请在供应商打开的浏览器中完成登录。".into()
                        } else {
                            "请在弹出的终端窗口中完成登录配置，认证成功后将自动关闭终端并刷新状态。"
                                .into()
                        }
                    } else {
                        format!("正在{}…", action.label())
                    },
                    cx,
                ))
            })
            .when_some(card.feedback.as_ref(), |d, result| match result {
                Ok(message) => d.child(hint(message.clone(), cx)),
                Err(error) => d.child(error_message(
                    match agent {
                        Agent::CodexChat => "codex-provider-error",
                        Agent::AntigravityChat => "antigravity-provider-error",
                        Agent::OpenCodeChat => "opencode-provider-error",
                        Agent::CodeBuddyChat => "codebuddy-provider-error",
                        Agent::PiChat => "pi-provider-error",
                    },
                    error,
                    cx,
                )),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Agent, Installation, ProviderCard, QuotaCacheUpdate, Status, apply_probe_status,
        format_quota_reset, format_relative_updated, format_stale_age, providers,
    };
    use chrono::Duration as ChronoDuration;

    fn sample_quota_status(remaining: f32) -> Status {
        Status {
            installation: Installation::Managed,
            signed_in: Some(true),
            identity: Some(providers::Identity::Email("user@example.com".into())),
            plan: Some("ChatGPT Plus".into()),
            groups: vec![providers::QuotaGroup {
                name: "通用额度".into(),
                windows: vec![providers::Quota {
                    label: "5 小时".into(),
                    remaining,
                    resets_at: None,
                }],
            }],
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        }
    }

    #[test]
    fn transient_failure_preserves_last_good_quota_snapshot() {
        let mut card = ProviderCard::default();
        let t0 = std::time::Instant::now();
        let utc0 = chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap();

        let update = apply_probe_status(
            &mut card,
            Agent::CodexChat,
            sample_quota_status(80.),
            None,
            t0,
            utc0,
        );
        assert!(matches!(update, QuotaCacheUpdate::Save(_)));
        assert!(!card.is_dimmed());
        assert_eq!(card.updated_at, Some(utc0));

        // Probe timeout / empty groups must NOT wipe out the valid quota.
        let timeout_status = Status {
            installation: Installation::Managed,
            signed_in: None,
            identity: None,
            plan: None,
            groups: Vec::new(),
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        let utc1 = utc0 + ChronoDuration::minutes(5);
        let update = apply_probe_status(
            &mut card,
            Agent::CodexChat,
            timeout_status,
            None,
            t0,
            utc1,
        );
        assert_eq!(update, QuotaCacheUpdate::None);
        assert!(card.is_dimmed());
        assert!(card.stale);
        assert!(card.refresh_failed);
        assert!(card.checked_at.is_none());
        assert_eq!(card.updated_at, Some(utc0));
        assert_eq!(
            card.status.as_ref().unwrap().groups[0].windows[0].remaining,
            80.
        );

        // Next successful probe refreshes values and clears dimmed/error flags.
        let utc2 = utc0 + ChronoDuration::minutes(6);
        let update = apply_probe_status(
            &mut card,
            Agent::CodexChat,
            sample_quota_status(64.),
            None,
            t0,
            utc2,
        );
        assert!(matches!(update, QuotaCacheUpdate::Save(_)));
        assert!(!card.is_dimmed());
        assert!(!card.refresh_failed);
        assert!(card.checked_at.is_some());
        assert_eq!(card.updated_at, Some(utc2));
        assert_eq!(
            card.status.as_ref().unwrap().groups[0].windows[0].remaining,
            64.
        );
    }

    #[test]
    fn definitive_sign_out_or_uninstall_clears_cached_quota() {
        let mut card = ProviderCard::default();
        let t0 = std::time::Instant::now();
        let utc0 = chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap();

        let _ = apply_probe_status(
            &mut card,
            Agent::AntigravityChat,
            sample_quota_status(55.),
            None,
            t0,
            utc0,
        );

        let signed_out = Status {
            installation: Installation::Managed,
            signed_in: Some(false),
            identity: None,
            plan: None,
            groups: Vec::new(),
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        let update = apply_probe_status(
            &mut card,
            Agent::AntigravityChat,
            signed_out,
            None,
            t0,
            utc0 + ChronoDuration::minutes(1),
        );
        assert_eq!(update, QuotaCacheUpdate::Remove);
        assert_eq!(card.status.as_ref().unwrap().signed_in, Some(false));
        assert!(!card.refresh_failed);
    }

    #[test]
    fn formats_relative_times_and_expired_reset_windows() {
        let now = chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap();
        assert_eq!(format_relative_updated(now - ChronoDuration::seconds(30), now), "刚刚更新");
        assert_eq!(format_relative_updated(now - ChronoDuration::minutes(4), now), "4 分钟前");
        assert_eq!(format_relative_updated(now - ChronoDuration::hours(2), now), "2 小时前");
        assert_eq!(
            format_stale_age(Some(now - ChronoDuration::minutes(7)), now),
            "刷新失败，显示 7 分钟前数据"
        );

        let past = now - ChronoDuration::minutes(10);
        let (label_checking, tip) = format_quota_reset(past, now, true, true, false);
        assert_eq!(label_checking, "已到期 · 更新中");
        assert!(tip.contains("等待最新数据"));

        let (label_idle, _) = format_quota_reset(past, now, true, false, false);
        assert_eq!(label_idle, "已到期");
    }
}
