use super::*;
use crate::providers::{self, Action, Installation, Status};
use gpui::component::{progress::Progress, skeleton::Skeleton, spinner::Spinner};
use providers::ResetCredit;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Instant,
};
use terminal_pane::{TerminalPointerState, TerminalScrollbarHandle, TerminalTarget};
use yi_session::{
    i18n::{is_zh, t},
    tf,
};

pub(in crate::ui) struct ProviderTerminalSession {
    pub(super) agent: Agent,
    pub(super) command: String,
    pub(super) hint: Option<&'static str>,
    pub(super) session: Session,
    pub(super) updates: TerminalUpdate,
    _watcher: Task<()>,
    _auth_watcher: Option<Task<()>>,
    saw_busy: bool,
}

pub(in crate::ui) struct ProviderTerminalPane {
    pub(in crate::ui) focus: FocusHandle,
    pub(in crate::ui) marked: Rc<RefCell<String>>,
    pub(in crate::ui) scroll_remainder: Cell<f32>,
    pub(in crate::ui) scrollbar: TerminalScrollbarHandle,
    pub(in crate::ui) pointer: TerminalPointerState,
    pub(super) active: Option<ProviderTerminalSession>,
}

impl ProviderTerminalPane {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let focus = cx.focus_handle();
        cx.on_blur(&focus, window, |s, _, cx| {
            s.settings.provider_terminal.marked.borrow_mut().clear();
            cx.notify();
        })
        .detach();
        Self {
            focus,
            marked: Default::default(),
            scroll_remainder: Cell::new(0.),
            scrollbar: TerminalScrollbarHandle::new(),
            pointer: TerminalPointerState::new(),
            active: None,
        }
    }

    pub(in crate::ui) fn input(&self) -> Option<&Channel> {
        self.active.as_ref().and_then(|active| {
            matches!(active.updates.status, TerminalStatus::Running)
                .then_some(&active.session.channel)
        })
    }

    pub(in crate::ui) fn is_session(&self, channel: &Channel) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.session.channel.same_session(channel))
    }

    pub(in crate::ui) fn scroll_state(&self) -> crate::terminal::ScrollState {
        self.screen().map_or_default(|g| g.scroll)
    }

    pub(in crate::ui) fn screen(&self) -> Option<&crate::terminal::Screen> {
        self.active
            .as_ref()
            .and_then(|active| active.updates.screen.as_deref())
    }
}

fn provider_terminal_action_spec(
    agent: Agent,
    action: Action,
) -> Option<(&'static str, Option<&'static str>)> {
    match (agent, action) {
        (Agent::OpenCodeChat, Action::Login) => Some(("opencode auth login", None)),
        (Agent::OpenCodeChat, Action::Logout) => Some(("opencode auth logout", None)),
        (Agent::CodeBuddyChat, Action::Login) => Some((
            "codebuddy",
            Some(t(
                "Run /login in the terminal to authenticate",
                "在终端中输入 /login 完成认证",
            )),
        )),
        (Agent::CodeBuddyChat, Action::Logout) => Some((
            "codebuddy",
            Some(t(
                "Run /logout in the terminal to sign out",
                "在终端中输入 /logout 退出登录",
            )),
        )),
        (Agent::PiChat, Action::Login) => Some((
            "pi",
            Some(t(
                "Run /login in the terminal to configure model sources",
                "在终端中输入 /login 配置模型源",
            )),
        )),
        (Agent::PiChat, Action::Logout) => Some((
            "pi",
            Some(t(
                "Run /logout in the terminal to remove auth",
                "在终端中输入 /logout 移除认证",
            )),
        )),
        _ => None,
    }
}

fn provider_setup_command_spec(
    agent: Agent,
    missing: bool,
) -> Option<(&'static str, &'static str, Option<&'static str>)> {
    match (agent, missing) {
        (Agent::OpenCodeChat, true) => {
            Some(("npm i -g @opencode/cli", "npm i -g @opencode/cli", None))
        }
        (Agent::OpenCodeChat, false) => Some(("opencode auth login", "opencode auth login", None)),
        (Agent::CodeBuddyChat, true) => Some((
            "npm i -g @tencent-ai/codebuddy-code",
            "npm i -g @tencent-ai/codebuddy-code",
            None,
        )),
        (Agent::CodeBuddyChat, false) => Some((
            "codebuddy  →  /login",
            "codebuddy",
            Some(t(
                "Run /login in the terminal to authenticate",
                "在终端中输入 /login 完成认证",
            )),
        )),
        (Agent::PiChat, true) => Some((
            "npm i -g @earendil-works/pi-coding-agent",
            "npm i -g @earendil-works/pi-coding-agent",
            None,
        )),
        (Agent::PiChat, false) => Some((
            "pi  →  /login",
            "pi",
            Some(t(
                "Run /login in the terminal to configure model sources",
                "在终端中输入 /login 配置模型源",
            )),
        )),
        _ => None,
    }
}

fn provider_terminal_hint_for_signed_in(
    agent: Agent,
    signed_in: Option<bool>,
) -> Option<&'static str> {
    match (agent, signed_in) {
        (Agent::CodeBuddyChat, Some(true)) => Some(t(
            "Signed in · Run /logout in the terminal to sign out",
            "已登录 · 在终端中输入 /logout 退出登录",
        )),
        (Agent::CodeBuddyChat, Some(false)) => Some(t(
            "Run /login in the terminal to authenticate",
            "在终端中输入 /login 完成认证",
        )),
        (Agent::PiChat, Some(true)) => Some(t(
            "Model source configured · Run /logout in the terminal to remove auth",
            "已配置模型源 · 在终端中输入 /logout 移除认证",
        )),
        (Agent::PiChat, Some(false)) => Some(t(
            "Run /login in the terminal to configure model sources",
            "在终端中输入 /login 配置模型源",
        )),
        _ => None,
    }
}

fn should_refresh_inline_auth(
    last: &providers::AuthSnapshot,
    current: &providers::AuthSnapshot,
    card_signed_in: Option<bool>,
) -> bool {
    current != last || (current.signed_in.is_some() && current.signed_in != card_signed_in)
}

const PROVIDER_AUTH_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(800);
const QUOTA_LABEL_HEIGHT: f32 = 1.4;
const QUOTA_DATE_HEIGHT: f32 = 1.25;
const QUOTA_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(180);
const QUOTA_PREWARM_DELAY: std::time::Duration = std::time::Duration::from_secs(2);
const QUOTA_ACTIVITY_DEBOUNCE: std::time::Duration = std::time::Duration::from_secs(3);
const QUOTA_ACTIVITY_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(45);
const VERSION_CHECK_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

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

pub(super) fn format_relative_updated_public(
    updated_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    format_relative_updated(updated_at, now)
}

fn format_relative_updated(
    updated_at: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let secs = (now - updated_at).num_seconds().max(0);
    if secs < 60 {
        t("Updated just now", "刚刚更新").to_owned()
    } else if secs < 3600 {
        tf!("{}m ago", "{} 分钟前", secs / 60)
    } else if secs < 86_400 {
        tf!("{}h ago", "{} 小时前", secs / 3600)
    } else {
        tf!("{}d ago", "{} 天前", secs / 86_400)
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
                t(
                    "Refresh failed; showing data from just now",
                    "刷新失败，仍显示刚刚的数据",
                )
                .to_owned()
            } else if secs < 3600 {
                tf!(
                    "Refresh failed; showing data from {}m ago",
                    "刷新失败，显示 {} 分钟前数据",
                    secs / 60
                )
            } else if secs < 86_400 {
                tf!(
                    "Refresh failed; showing data from {}h ago",
                    "刷新失败，显示 {} 小时前数据",
                    secs / 3600
                )
            } else {
                tf!(
                    "Refresh failed; showing data from {}d ago",
                    "刷新失败，显示 {} 天前数据",
                    secs / 86_400
                )
            }
        }
        None => t(
            "Refresh failed; showing previous data",
            "刷新失败，仍显示上次数据",
        )
        .to_owned(),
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
            t("Expired · Updating", "已到期 · 更新中").to_owned()
        } else {
            t("Expired", "已到期").to_owned()
        };
        let tip = tf!(
            "Scheduled to reset at {formatted}, waiting for latest data",
            "原定 {formatted} 自动重置，等待最新数据"
        );
        (label, tip)
    } else {
        let label = if with_suffix {
            tf!("Resets {formatted}", "{formatted} 重置")
        } else {
            formatted.clone()
        };
        let tip = tf!(
            "Resets automatically at {formatted}",
            "将于 {formatted} 自动重置"
        );
        (label, tip)
    }
}

fn format_quota_reset_compact(
    time: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
    dimmed: bool,
    checking: bool,
) -> (String, String) {
    let local = time.with_timezone(&chrono::Local);
    let now_local = now.with_timezone(&chrono::Local);
    let formatted = local.format("%m/%d %H:%M").to_string();
    if dimmed && time <= now {
        let label = if checking {
            t("Updating", "更新中").to_owned()
        } else {
            t("Expired", "已到期").to_owned()
        };
        let tip = tf!(
            "Scheduled to reset at {formatted}, waiting for latest data",
            "原定 {formatted} 自动重置，等待最新数据"
        );
        (label, tip)
    } else {
        let label = if local.date_naive() == now_local.date_naive() {
            local.format("%H:%M").to_string()
        } else {
            local.format("%m/%d").to_string()
        };
        let tip = tf!(
            "Resets automatically at {formatted}",
            "将于 {formatted} 自动重置"
        );
        (label, tip)
    }
}

fn is_transient_quota_failure(agent: Agent, next: &Status) -> bool {
    if !agent.supports_quota()
        || next.installation == Installation::Missing
        || next.signed_in == Some(false)
        || !next.groups.is_empty()
        || next.quota_note.is_some()
    {
        return false;
    }
    if agent != Agent::OpenCodeChat
        && matches!(
            next.identity,
            Some(providers::Identity::ApiKey | providers::Identity::Label(_))
        )
    {
        return false;
    }
    true
}

#[derive(Debug, PartialEq)]
pub(super) enum QuotaCacheUpdate {
    None,
    Save(Box<state_store::CachedProviderQuota>),
    Remove,
}

pub(super) fn apply_probe_status_public(
    card: &mut ProviderCard,
    agent: Agent,
    next: Status,
    action: Option<Action>,
    now_instant: std::time::Instant,
    now_utc: chrono::DateTime<chrono::Utc>,
) -> QuotaCacheUpdate {
    apply_probe_status(card, agent, next, action, now_instant, now_utc)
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
        if let (Some(existing), Some(version)) = (card.status.as_mut(), next.version) {
            existing.version = Some(version);
        }
        card.stale = true;
        card.refresh_failed = true;
        card.checked_at = None;
        return QuotaCacheUpdate::None;
    }

    let persist = if !agent.supports_quota() {
        QuotaCacheUpdate::None
    } else if next.signed_in == Some(true) && !next.groups.is_empty() {
        QuotaCacheUpdate::Save(Box::new(state_store::CachedProviderQuota {
            status: next.clone(),
            updated_at: now_utc,
        }))
    } else if next.installation == Installation::Missing
        || next.signed_in == Some(false)
        || next.quota_note.is_some()
        || (agent != Agent::OpenCodeChat
            && matches!(
                next.identity,
                Some(providers::Identity::ApiKey | providers::Identity::Label(_))
            ))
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
    let window_count = if agent == Agent::OpenCodeChat { 3 } else { 2 };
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
                .child(row().flex_1().min_w_0().flex_wrap().gap_5().children(
                    (0..window_count).map(|_| {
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
                            .child(
                                row().h(rems(QUOTA_DATE_HEIGHT)).child(
                                    Skeleton::new().w_1_2().h_2().rounded_md().opacity(0.75),
                                ),
                            )
                    }),
                ))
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
        .map(|time| tf!("Expires {}", "{} 到期", local(time)))
        .unwrap_or_else(|| t("Never expires", "长期有效").into());
    tf!(
        "Granted {}  ·  {expiry}",
        "{} 发放  ·  {expiry}",
        local(credit.granted)
    )
}

fn quota_meter(
    id: String,
    name: &str,
    quota: &providers::Quota,
    card: &ProviderCard,
    now: chrono::DateTime<chrono::Utc>,
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let dimmed = card.is_dimmed();
    let percent = format_quota_percent(quota.remaining);
    let color = quota_color(quota.remaining, dimmed, surfaces, cx);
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
                        .child(tf!("{} left", "{}剩余", quota.label)),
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
                .accessibility_label(tf!(
                    "{} {} left {percent}",
                    "{} {}剩余 {percent}",
                    name,
                    quota.label
                )),
        )
        .child(
            row()
                .h(rems(QUOTA_DATE_HEIGHT))
                .text_xs()
                .text_color(if dimmed {
                    surfaces.mut_fg
                } else {
                    surfaces.sub
                })
                .when_some(quota.resets_at, |row, time| {
                    let (label, _) = format_quota_reset(time, now, dimmed, card.checking, true);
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
                t("Refreshing quota…", "正在刷新额度…")
            } else if let Some(note) = info.quota_note.as_deref() {
                note
            } else if matches!(info.identity, Some(providers::Identity::ApiKey)) {
                t(
                    "Check API key usage in the provider console",
                    "API Key 用量请在供应商控制台查看",
                )
            } else {
                t(
                    "Quota unavailable right now. Try refreshing later.",
                    "暂时无法获取额度，请稍后刷新",
                )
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
                        .text_color(if dimmed {
                            surfaces.mut_fg
                        } else {
                            surfaces.soft
                        })
                        .child(group.name.clone()),
                )
                .child(row().flex_1().min_w_0().flex_wrap().gap_5().children(
                    group.windows.iter().enumerate().map(|(position, quota)| {
                        let id = format!("quota-{}-{index}-{position}", agent.name());
                        quota_meter(id, &group.name, quota, card, now, &surfaces, cx)
                    }),
                ))
        }))
        .when_some(info.credits.as_ref(), |body, balance| {
            body.child(hint(
                tf!("Credit balance {balance}", "点数余额 {balance}"),
                cx,
            ))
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
                                .child(hint(
                                    tf!(
                                        "Resets remaining  {}",
                                        "剩余重置次数  {}",
                                        info.reset_credits
                                    ),
                                    cx,
                                ))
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
                                    .label(t("Reset Quota", "重置额度"))
                                    .accessibility_label(t("Reset Codex quota", "重置 Codex 额度"))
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
                body.child(hint(
                    t(
                        "Updating quota, showing last snapshot…",
                        "正在更新额度，当前显示上次快照…",
                    ),
                    cx,
                ))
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

fn provider_busy_feedback() -> &'static str {
    t(
        "A session is currently using this provider. Finish the current turn and try again.",
        "有会话正在使用此供应商，请结束本轮后重试。",
    )
}

fn action_in_progress_label(action: Action) -> String {
    if is_zh() {
        format!("正在{}…", action.label())
    } else {
        match action {
            Action::Install => "Installing…",
            Action::Update => "Updating…",
            Action::Uninstall => "Uninstalling…",
            Action::Login => "Signing in…",
            Action::Logout => "Signing out…",
        }
        .to_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatchUpdateSkip {
    SessionBusy,
    Checking,
    AccountBusy,
    ActionInProgress,
}

impl BatchUpdateSkip {
    fn single_message(self, agent: Agent) -> String {
        let detail = match self {
            Self::SessionBusy => provider_busy_feedback(),
            Self::Checking => t(
                "Refreshing status. Try again later.",
                "正在刷新状态，请稍后重试。",
            ),
            Self::AccountBusy => t(
                "Switching or adding an account. Try again later.",
                "正在切换或添加账号，请稍后重试。",
            ),
            Self::ActionInProgress => t(
                "Another action is in progress. Try again later.",
                "正在处理其他操作，请稍后重试。",
            ),
        };
        format!("{} · {detail}", agent.name())
    }

    fn short_reason(self) -> &'static str {
        match self {
            Self::SessionBusy => t("active session", "有活跃会话"),
            Self::Checking => t("refreshing", "正在刷新状态"),
            Self::AccountBusy => t("account busy", "账号操作中"),
            Self::ActionInProgress => t("busy", "正在处理中"),
        }
    }
}

fn summarize_batch_update_skips(
    started: usize,
    skipped: &[(Agent, BatchUpdateSkip)],
) -> Option<(notices::NoticeLevel, String)> {
    let sep = if is_zh() { "、" } else { ", " };
    match (started, skipped) {
        (_, []) => None,
        (0, [(agent, reason)]) => {
            Some((notices::NoticeLevel::Warning, reason.single_message(*agent)))
        }
        (0, many) => {
            let details = many
                .iter()
                .map(|(agent, reason)| {
                    tf!("{} ({})", "{}（{}）", agent.name(), reason.short_reason())
                })
                .collect::<Vec<_>>()
                .join(sep);
            Some((
                notices::NoticeLevel::Warning,
                tf!("Unable to update: {details}", "暂无法更新：{details}"),
            ))
        }
        (started, many) => {
            let details = many
                .iter()
                .map(|(agent, reason)| {
                    tf!("{} ({})", "{}（{}）", agent.name(), reason.short_reason())
                })
                .collect::<Vec<_>>()
                .join(sep);
            Some((
                notices::NoticeLevel::Warning,
                tf!(
                    "Started updating {started} provider(s); skipped: {details}",
                    "已开始更新 {started} 个供应商；已跳过：{details}"
                ),
            ))
        }
    }
}

#[derive(Default)]
pub(super) struct ProviderCard {
    pub(super) status: Option<Status>,
    checked_at: Option<std::time::Instant>,
    updated_at: Option<chrono::DateTime<chrono::Utc>>,
    pub(super) checking: bool,
    stale: bool,
    refresh_failed: bool,
    activity_refresh_gen: u64,
    pub(super) action: Option<Action>,
    feedback: Option<Result<String, String>>,
    latest_version: Option<String>,
    version_checking: bool,
    version_checked_at: Option<std::time::Instant>,
    version_checked_local: Option<chrono::DateTime<chrono::Local>>,
    version_error: Option<String>,
    version_check_gen: u64,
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

    fn current_version(&self) -> Option<&str> {
        self.status.as_ref().and_then(|s| s.version.as_deref())
    }

    fn is_installed(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.installation != Installation::Missing)
    }

    fn is_managed(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|s| s.installation == Installation::Managed)
    }

    fn has_update(&self) -> bool {
        self.is_installed()
            && matches!(
                (self.current_version(), self.latest_version.as_deref()),
                (Some(current), Some(latest)) if providers::is_newer_version(latest, current)
            )
    }

    fn can_one_click_update(&self) -> bool {
        self.has_update() && self.is_managed()
    }

    fn version_check_stale(&self) -> bool {
        self.latest_version.is_none()
            || self
                .version_checked_at
                .is_none_or(|checked| checked.elapsed() >= VERSION_CHECK_TTL)
    }

    fn clear_version_check(&mut self) {
        self.latest_version = None;
        self.version_checking = false;
        self.version_checked_at = None;
        self.version_checked_local = None;
        self.version_error = None;
        self.version_check_gen = self.version_check_gen.wrapping_add(1);
    }

    fn needs_initial_probe(&self) -> bool {
        !self.checking
            && self.action.is_none()
            && !self.refresh_failed
            && (self.status.is_none() || self.checked_at.is_none())
    }

    fn needs_initial_version_check(&self) -> bool {
        !self.checking
            && !self.version_checking
            && self.action.is_none()
            && !self.refresh_failed
            && self.is_installed()
            && self.latest_version.is_none()
            && self.version_checked_at.is_none()
            && self.version_error.is_none()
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
        self.providers.enabled(agent)
    }

    pub(in crate::ui) fn can_use_provider(&self, agent: Agent) -> bool {
        self.provider_enabled(agent)
            && self.provider_cards[agent as usize].action.is_none()
            && !(agent == Agent::AntigravityChat && self.account_busy())
    }

    pub(in crate::ui) fn can_probe_provider(&self, agent: Agent) -> bool {
        self.can_use_provider(agent)
            && self.provider_cards[agent as usize]
                .status
                .as_ref()
                .is_none_or(|status| status.installation != Installation::Missing)
    }

    pub(in crate::ui) fn reject_codebuddy_token(&mut self) {
        providers::reject_codebuddy_token();
        if let Some(status) = &mut self.provider_cards[Agent::CodeBuddyChat as usize].status {
            status.signed_in = Some(false);
            status.identity = None;
        }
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
        action: yi_engine::cli::Provider,
        sender: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<serde_json::Value> {
        use anyhow::{bail, ensure};
        use serde_json::json;
        use yi_engine::cli::{Provider as P, ProviderOperation as Op};
        use yi_engine::provider_commands::{self, ProviderListEntry};
        match action {
            P::Models { .. } => unreachable!("已处理的供应商模型查询"),
            P::Refresh => {
                self.refresh_providers(cx);
                self.check_all_provider_versions(true, cx);
                Ok(json!({"accepted": true}))
            }
            P::List => Ok(json!(Agent::ALL.map(|agent| {
                let card = &self.settings.provider_cards[agent as usize];
                ProviderListEntry {
                    agent: agent.name(),
                    enabled: self.settings.provider_enabled(agent),
                    installation: card
                        .status
                        .as_ref()
                        .map(|status| match status.installation {
                            Installation::Missing => "missing",
                            Installation::Managed => "managed",
                            Installation::External => "external",
                        }),
                    version: card.current_version(),
                    latest_version: card.latest_version.as_deref(),
                    has_update: Some(card.has_update()),
                    version_checking: card.version_checking,
                    version_error: card.version_error.as_deref(),
                    signed_in: card.status.as_ref().and_then(|status| status.signed_in),
                    busy: card.checking || card.action.is_some(),
                    error: card
                        .feedback
                        .as_ref()
                        .and_then(|result| result.as_ref().err())
                        .map(String::as_str),
                }
            }))),
            P::Enable { agent } | P::Disable { agent } => provider_commands::set_enabled(
                sender,
                agent,
                matches!(action, P::Enable { .. }),
                |agent, enabled| {
                    self.toggle_provider(agent, enabled, cx);
                    if let Some(error) = &self.settings.error {
                        bail!("{error}");
                    }
                    Ok(())
                },
            ),
            P::Manage { agent, operation } => {
                super::super::cli_commands::require_terminal_user(
                    sender,
                    t("manage providers", "管理供应商"),
                )?;
                let agent = agent.into();
                let card = &self.settings.provider_cards[agent as usize];
                ensure!(
                    !card.checking && card.action.is_none(),
                    "{}",
                    t("Provider is currently busy", "供应商正在处理中")
                );
                ensure!(
                    !self.chats.provider_busy(&self.view.library, agent),
                    "{}",
                    t(
                        "A session is currently using this provider",
                        "有会话正在使用此供应商"
                    )
                );
                let operation = match operation {
                    Op::Install => Action::Install,
                    Op::Update => Action::Update,
                    Op::Uninstall => Action::Uninstall,
                    Op::Login => Action::Login,
                    Op::Logout => Action::Logout,
                };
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
            .unwrap_or_else(|| t("Current Codex account", "当前 Codex 账号"));
        let detail = tf!(
            "{identity}\nUses 1 reset credit to reset both 5-hour and weekly quotas. This cannot be undone.\n{}",
            "{identity}\n将消耗 1 次重置机会，同时重置 5 小时和每周额度。此操作无法撤销。\n{}",
            credit_dates(&credit)
        );
        let answer = window.prompt(
            PromptLevel::Warning,
            t("Reset Codex quota?", "重置 Codex 额度？"),
            Some(&detail),
            &[t("Cancel", "取消"), t("Confirm Reset", "确认重置")],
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
                        tf!(
                            "Failed to reset Codex quota · {err}",
                            "Codex 额度重置失败 · {err}"
                        ),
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

    pub(super) fn apply_quota_cache_update_public(
        &mut self,
        agent: Agent,
        update: QuotaCacheUpdate,
        cx: &mut Context<Self>,
    ) {
        self.apply_quota_cache_update(agent, update, cx);
    }

    fn apply_quota_cache_update(
        &mut self,
        agent: Agent,
        update: QuotaCacheUpdate,
        cx: &mut Context<Self>,
    ) {
        let changed = match update {
            QuotaCacheUpdate::None => false,
            QuotaCacheUpdate::Save(snapshot) => self
                .ui_state
                .set_provider_quota(agent.name(), Some(*snapshot)),
            QuotaCacheUpdate::Remove => self.ui_state.set_provider_quota(agent.name(), None),
        };
        if changed {
            self.schedule_ui_state_save(cx);
        }
    }

    pub(super) fn has_provider_update(&self) -> bool {
        Agent::ALL
            .into_iter()
            .any(|agent| self.settings.provider_cards[agent as usize].has_update())
    }

    pub(super) fn on_enter_providers_page(&mut self, cx: &mut Context<Self>) {
        #[cfg(windows)]
        if !self.settings.antigravity_accounts.loaded {
            self.reload_antigravity_accounts();
        }
        if !self.settings.pi_relays.loaded {
            self.reload_pi_relays();
        }
        self.ensure_providers_loaded(cx);
        if self.settings.selected_provider == Agent::CodexChat
            && !self
                .ui_state
                .known_models
                .contains_key(provider_config_key(Agent::CodexChat))
        {
            self.probe_codex_models(cx);
        }
    }

    pub(super) fn ensure_providers_loaded(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            let (needs_probe, needs_version) = {
                let card = &self.settings.provider_cards[agent as usize];
                (
                    card.needs_initial_probe(),
                    card.needs_initial_version_check(),
                )
            };
            if needs_probe {
                self.run_provider_action(agent, None, cx);
            } else if needs_version {
                self.check_provider_version(agent, false, cx);
            }
        }
    }

    pub(super) fn refresh_providers(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            self.run_provider_action(agent, None, cx);
        }
    }

    pub(super) fn check_provider_version(
        &mut self,
        agent: Agent,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) {
            return;
        }
        let card = &mut self.settings.provider_cards[agent as usize];
        if card.version_checking || card.action.is_some() {
            return;
        }
        if !force && !card.version_check_stale() {
            return;
        }
        if card
            .status
            .as_ref()
            .is_some_and(|status| status.installation == Installation::Missing)
        {
            return;
        }
        card.version_checking = true;
        card.version_error = None;
        card.version_check_gen = card.version_check_gen.wrapping_add(1);
        let generation = card.version_check_gen;
        cx.notify();

        let task = cx.background_executor().spawn(async move {
            let local = providers::local_version(agent);
            let latest = providers::check_latest_version(agent);
            (local, latest)
        });
        cx.spawn(async move |this, cx| {
            let (local, outcome) = task.await;
            let _ = this.update(cx, |s, cx| {
                let card = &mut s.settings.provider_cards[agent as usize];
                if card.version_check_gen != generation {
                    return;
                }
                card.version_checking = false;
                if card
                    .status
                    .as_ref()
                    .is_some_and(|status| status.installation == Installation::Missing)
                {
                    card.clear_version_check();
                    cx.notify();
                    return;
                }
                if let (Some(status), Some(ver)) = (card.status.as_mut(), local) {
                    status.version = Some(ver);
                }
                match outcome {
                    Ok(latest) => {
                        card.latest_version = Some(latest);
                        card.version_checked_at = Some(std::time::Instant::now());
                        card.version_checked_local = Some(chrono::Local::now());
                        card.version_error = None;
                    }
                    Err(error) => {
                        card.version_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn check_all_provider_versions(&mut self, force: bool, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            let card = &self.settings.provider_cards[agent as usize];
            if card
                .status
                .as_ref()
                .is_none_or(|status| status.installation != Installation::Missing)
            {
                self.check_provider_version(agent, force, cx);
            }
        }
    }

    fn update_all_providers(&mut self, cx: &mut Context<Self>) {
        let mut ready = Vec::new();
        let mut skipped = Vec::new();
        let mut updated_feedback = false;
        let antigravity_account_busy = self.settings.account_busy();

        for agent in Agent::ALL {
            let card = &mut self.settings.provider_cards[agent as usize];
            if !card.can_one_click_update() {
                continue;
            }
            if card.action.is_some() {
                skipped.push((agent, BatchUpdateSkip::ActionInProgress));
            } else if card.checking {
                skipped.push((agent, BatchUpdateSkip::Checking));
            } else if agent == Agent::AntigravityChat && antigravity_account_busy {
                skipped.push((agent, BatchUpdateSkip::AccountBusy));
            } else if self.chats.provider_busy(&self.view.library, agent) {
                card.feedback = Some(Err(provider_busy_feedback().into()));
                updated_feedback = true;
                skipped.push((agent, BatchUpdateSkip::SessionBusy));
            } else {
                ready.push(agent);
            }
        }

        let started = ready.len();
        for agent in ready {
            self.run_provider_action(agent, Some(Action::Update), cx);
        }

        if let Some((level, message)) = summarize_batch_update_skips(started, &skipped) {
            self.push_notice(level, message, cx);
        }
        if updated_feedback {
            cx.notify();
        }
    }

    pub(in crate::ui) fn start_quota_prewarm(&mut self, cx: &mut Context<Self>) {
        if cfg!(test) {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(QUOTA_PREWARM_DELAY).await;
            let _ = this.update(cx, |s, cx| s.ensure_quota_fresh(cx));
        })
        .detach();
    }

    pub(in crate::ui) fn note_quota_activity(&mut self, agent: Agent, cx: &mut Context<Self>) {
        if cfg!(test) || !agent.supports_quota() || !self.settings.provider_enabled(agent) {
            return;
        }
        let account_busy = agent == Agent::AntigravityChat && self.settings.account_busy();
        let card = &mut self.settings.provider_cards[agent as usize];
        if card.checking || card.action.is_some() || account_busy {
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

    pub(in crate::ui) fn quota_popover_max_body_height(viewport_height: f32) -> f32 {
        (viewport_height - 104.).clamp(240., 560.)
    }

    pub(in crate::ui) fn quota_popover_panel(
        &self,
        weak: gpui::WeakEntity<Workspace>,
        popover: gpui::WeakEntity<gpui::component::popover::PopoverState>,
        max_body_h: f32,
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
            Some(t("Updating…", "更新中…").to_owned())
        } else {
            latest_updated.map(|time| format_relative_updated(time, now))
        };
        let weak_refresh = weak.clone();
        let weak_reset = weak.clone();
        #[cfg(windows)]
        let weak_agy = weak.clone();
        let popover_reset = popover.clone();
        let weak_manage = weak;

        let tile_bg = if cx.theme().is_dark() {
            surfaces.inset
        } else {
            cx.theme().popover
        };
        let body = if enabled.is_empty() {
            col().w_full().px_3().py_3().child(hint(
                t(
                    "No providers enabled. Click the settings icon in the top right to enable one.",
                    "未启用任何供应商，点击右上角设置图标开启。",
                ),
                cx,
            ))
        } else {
            col()
                .w_full()
                .px_2p5()
                .pt_2()
                .pb_2p5()
                .gap_2()
                .children(enabled.into_iter().map(|agent| {
                let card = &self.settings.provider_cards[agent as usize];
                let status = card.status.as_ref();
                let dimmed = card.is_dimmed();
                let installation = status.map(|info| info.installation);
                let signed_in = status.and_then(|info| info.signed_in);
                let identity_sub = match installation {
                    None | Some(Installation::Missing) => None,
                    Some(_) => status
                        .and_then(|info| info.credits.as_ref().map(|c| tf!("Balance {c}", "余额 {c}")))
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
                    (
                        Some(t("Checking…", "查询中…").to_owned()),
                        Some(t("Checking account and quota…", "正在查询账号与额度…").to_owned()),
                    )
                } else if card.checking {
                    let tip = match (&identity_sub, card.updated_at) {
                        (Some(id), Some(updated)) => tf!(
                            "{id} · Last updated: {}",
                            "{id} · 上次更新：{}",
                            format_relative_updated(updated, now)
                        ),
                        (Some(id), None) => tf!("{id} · Updating quota", "{id} · 正在更新额度"),
                        (None, Some(updated)) => tf!(
                            "Updating quota · Last updated: {}",
                            "正在更新额度 · 上次更新：{}",
                            format_relative_updated(updated, now)
                        ),
                        (None, None) => t("Updating quota…", "正在更新额度…").to_owned(),
                    };
                    (Some(t("Updating…", "更新中…").to_owned()), Some(tip))
                } else {
                    (identity_sub.clone(), identity_sub)
                };

                #[cfg(windows)]
                let agy_switcher = if agent == Agent::AntigravityChat && status.is_some() {
                    self.quota_popover_agy_switcher(
                        weak_agy.clone(),
                        subtitle.as_deref(),
                        &surfaces,
                    )
                } else {
                    None
                };
                #[cfg(not(windows))]
                let agy_switcher: Option<Div> = None;

                let header_right = agy_switcher.or_else(|| {
                    subtitle.map(|text| {
                        let tip = subtitle_tip.unwrap_or_else(|| text.clone());
                        div()
                            .id(SharedString::from(format!(
                                "quota-sub-{}",
                                agent.name()
                            )))
                            .max_w(px(152.))
                            .truncate()
                            .text_size(px(11.))
                            .text_color(surfaces.mut_fg)
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            .child(text)
                            .into_any_element()
                    })
                    .map(|el| div().min_w_0().flex_shrink_1().child(el))
                });

                col()
                    .w_full()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(surfaces.line)
                    .bg(surfaces.over)
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                row()
                                    .min_w_0()
                                    .items_center()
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
                                                    .bg(surfaces.on)
                                                    .text_size(px(10.5))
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
                            .when_some(header_right, |r, right| r.child(right)),
                    )
                    .child(match status {
                        None => row().w_full().gap_1p5().children((0..2).map(|_| {
                            col()
                                .flex_1()
                                .min_w_0()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(surfaces.line)
                                .bg(tile_bg)
                                .px_2()
                                .py_1p5()
                                .gap_1p5()
                                .child(
                                    row()
                                        .justify_between()
                                        .child(Skeleton::new().h(px(9.)).w(px(40.)).rounded_sm())
                                        .child(Skeleton::new().h(px(9.)).w(px(28.)).rounded_sm()),
                                )
                                .child(Skeleton::new().h(px(14.)).w(px(44.)).rounded_sm())
                                .child(Skeleton::new().h(px(5.)).rounded_full())
                        })),
                        Some(info) if info.installation == Installation::Missing => col()
                            .w_full()
                            .rounded(px(8.))
                            .bg(tile_bg)
                            .px_2()
                            .py_1p5()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(surfaces.mut_fg)
                                    .child(t("CLI not installed", "尚未安装 CLI")),
                            ),
                        Some(info) if info.signed_in == Some(false) => col()
                            .w_full()
                            .rounded(px(8.))
                            .bg(tile_bg)
                            .px_2()
                            .py_1p5()
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(surfaces.mut_fg)
                                    .child(t("Not signed in", "尚未登录账号")),
                            ),
                        Some(info) if info.groups.is_empty() => {
                            let message = if card.checking {
                                t("Refreshing quota…", "正在刷新额度…")
                            } else if let Some(note) = info.quota_note.as_deref() {
                                note
                            } else if matches!(info.identity, Some(providers::Identity::ApiKey)) {
                                t(
                                    "Check API key usage in the provider console",
                                    "API Key 用量请在供应商控制台查看",
                                )
                            } else {
                                t(
                                    "Quota unavailable right now. Try refreshing later.",
                                    "暂时无法获取额度，请稍后刷新",
                                )
                            };
                            col()
                                .w_full()
                                .rounded(px(8.))
                                .bg(tile_bg)
                                .px_2()
                                .py_1p5()
                                .child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(surfaces.mut_fg)
                                        .child(message.to_owned()),
                                )
                        }
                        Some(info) => {
                            let mut content = col().w_full().gap_1p5();
                            if info.groups.len() > 1 {
                                for (row_idx, group_pair) in info.groups.chunks(2).enumerate() {
                                    content = content.child(
                                        row()
                                            .w_full()
                                            .gap_1p5()
                                            .items_stretch()
                                            .children(group_pair.iter().enumerate().map(
                                                |(offset, group)| {
                                                    let gi = row_idx * 2 + offset;
                                                    col()
                                                        .flex_1()
                                                        .min_w_0()
                                                        .rounded(px(8.))
                                                        .border_1()
                                                        .border_color(surfaces.line)
                                                        .bg(tile_bg)
                                                        .px_2()
                                                        .py_1p5()
                                                        .gap_1p5()
                                                        .child(
                                                            div()
                                                                .text_size(px(11.))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .truncate()
                                                                .text_color(if dimmed {
                                                                    surfaces.mut_fg
                                                                } else {
                                                                    surfaces.soft
                                                                })
                                                                .child(group.name.clone()),
                                                        )
                                                        .children(
                                                            group.windows.iter().enumerate().map(
                                                                |(wi, quota)| {
                                                                    let percent =
                                                                        format_quota_percent(
                                                                            quota.remaining,
                                                                        );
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
                                                                    } else if quota.remaining <= 20.
                                                                    {
                                                                        color
                                                                    } else {
                                                                        cx.theme().foreground
                                                                    };
                                                                    col()
                                                                        .gap_1()
                                                                        .child(
                                                                            row()
                                                                                .w_full()
                                                                                .justify_between()
                                                                                .items_baseline()
                                                                                .gap_1()
                                                                                .child(
                                                                                    div()
                                                                                        .min_w_0()
                                                                                        .truncate()
                                                                                        .text_size(px(11.))
                                                                                        .text_color(label_color)
                                                                                        .child(quota.label.clone()),
                                                                                )
                                                                                .child(
                                                                                    row()
                                                                                        .flex_shrink_0()
                                                                                        .items_baseline()
                                                                                        .gap_1()
                                                                                        .when_some(
                                                                                            quota.resets_at,
                                                                                            |r, time| {
                                                                                                let (label, tip) =
                                                                                                    format_quota_reset_compact(
                                                                                                        time,
                                                                                                        now,
                                                                                                        dimmed,
                                                                                                        card.checking,
                                                                                                    );
                                                                                                r.child(
                                                                                                    div()
                                                                                                        .id(SharedString::from(format!(
                                                                                                            "quota-reset-at-{}-{gi}-{wi}",
                                                                                                            agent.name()
                                                                                                        )))
                                                                                                        .text_size(px(10.))
                                                                                                        .text_color(surfaces.mut_fg)
                                                                                                        .tooltip(move |w, cx| {
                                                                                                            Tooltip::new(tip.clone()).build(w, cx)
                                                                                                        })
                                                                                                        .child(label),
                                                                                                )
                                                                                            },
                                                                                        )
                                                                                        .child(
                                                                                            div()
                                                                                                .text_size(px(11.5))
                                                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                                                .text_color(value_color)
                                                                                                .child(percent.clone()),
                                                                                        ),
                                                                                ),
                                                                        )
                                                                        .child(
                                                                            Progress::new(
                                                                                SharedString::from(
                                                                                    format!(
                                                                                        "hover-quota-{}-{gi}-{wi}",
                                                                                        agent.name()
                                                                                    ),
                                                                                ),
                                                                            )
                                                                            .small()
                                                                            .value(quota.remaining)
                                                                            .color(color)
                                                                            .accessibility_label(tf!(
                                                                                "{} {} left {percent}",
                                                                                "{} {}剩余 {percent}",
                                                                                group.name,
                                                                                quota.label
                                                                            )),
                                                                        )
                                                                },
                                                            ),
                                                        )
                                                },
                                            )),
                                    );
                                }
                            } else if let Some(group) = info.groups.first() {
                                let cols = if group.windows.len() <= 3 {
                                    group.windows.len().max(1)
                                } else {
                                    2
                                };
                                for (row_idx, win_row) in group.windows.chunks(cols).enumerate() {
                                    content = content.child(
                                        row()
                                            .w_full()
                                            .gap_1p5()
                                            .items_stretch()
                                            .children(win_row.iter().enumerate().map(
                                                |(offset, quota)| {
                                                    let wi = row_idx * cols + offset;
                                                    let percent =
                                                        format_quota_percent(quota.remaining);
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
                                                        .flex_1()
                                                        .min_w_0()
                                                        .rounded(px(8.))
                                                        .border_1()
                                                        .border_color(surfaces.line)
                                                        .bg(tile_bg)
                                                        .px_2()
                                                        .py_1p5()
                                                        .gap_1()
                                                        .child(
                                                            row()
                                                                .w_full()
                                                                .justify_between()
                                                                .items_center()
                                                                .gap_1()
                                                                .child(
                                                                    div()
                                                                        .min_w_0()
                                                                        .truncate()
                                                                        .text_size(px(11.))
                                                                        .text_color(label_color)
                                                                        .child(quota.label.clone()),
                                                                )
                                                                .when_some(
                                                                    quota.resets_at,
                                                                    |r, time| {
                                                                        let (label, tip) =
                                                                            format_quota_reset_compact(
                                                                                time,
                                                                                now,
                                                                                dimmed,
                                                                                card.checking,
                                                                            );
                                                                        r.child(
                                                                            div()
                                                                                .id(SharedString::from(format!(
                                                                                    "quota-reset-at-{}-0-{wi}",
                                                                                    agent.name()
                                                                                )))
                                                                                .flex_shrink_0()
                                                                                .text_size(px(10.))
                                                                                .text_color(surfaces.mut_fg)
                                                                                .tooltip(move |w, cx| {
                                                                                    Tooltip::new(tip.clone()).build(w, cx)
                                                                                })
                                                                                .child(label),
                                                                        )
                                                                    },
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_sm()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(value_color)
                                                                .child(percent.clone()),
                                                        )
                                                        .child(
                                                            Progress::new(SharedString::from(
                                                                format!(
                                                                    "hover-quota-{}-0-{wi}",
                                                                    agent.name()
                                                                ),
                                                            ))
                                                            .small()
                                                            .value(quota.remaining)
                                                            .color(color)
                                                            .accessibility_label(tf!(
                                                                "{} {} left {percent}",
                                                                "{} {}剩余 {percent}",
                                                                group.name,
                                                                quota.label
                                                            )),
                                                        )
                                                },
                                            )),
                                    );
                                }
                            }

                            content
                                .when(
                                    agent == Agent::CodexChat && info.reset_credits > 0,
                                    |section| {
                                        let card_busy =
                                            card.checking || card.action.is_some() || dimmed;
                                        let weak_reset = weak_reset.clone();
                                        let popover_reset = popover_reset.clone();
                                        section.child(
                                            row()
                                                .w_full()
                                                .justify_between()
                                                .items_center()
                                                .gap_2()
                                                .pt_1p5()
                                                .border_t_1()
                                                .border_color(surfaces.line)
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(surfaces.mut_fg)
                                                        .child(tf!(
                                                            "Reset credits {}",
                                                            "可用重置次数 {}",
                                                            info.reset_credits
                                                        )),
                                                )
                                                .when_some(info.resets.first(), |r, credit| {
                                                    let credit = credit.clone();
                                                    let tip = credit_dates(&credit);
                                                    r.child(
                                                        Button::new("popover-reset-codex-limits")
                                                            .xsmall()
                                                            .outline()
                                                            .rounded(px(6.))
                                                            .label(t("Reset", "重置"))
                                                            .accessibility_label(t(
                                                                "Reset Codex quota",
                                                                "重置 Codex 额度",
                                                            ))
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
                                            .text_size(px(11.))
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
            .child(
                row()
                    .w_full()
                    .px_3()
                    .py_2()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        row()
                            .items_center()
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
                                    .child(t("Quota Overview", "额度概览")),
                            )
                            .when_some(header_status, |r, text| {
                                r.child(div().text_xs().text_color(surfaces.mut_fg).child(text))
                            }),
                    )
                    .child(
                        row()
                            .gap_1()
                            .child(
                                Button::new("quota-hover-refresh")
                                    .ghost()
                                    .small()
                                    .size(px(24.))
                                    .rounded(px(7.))
                                    .icon(IconName::RefreshCw)
                                    .loading(checking)
                                    .disabled(checking)
                                    .accessibility_label(t("Refresh quota", "刷新额度"))
                                    .tooltip(t("Refresh quota", "刷新额度"))
                                    .on_click(move |_, _, cx| {
                                        let _ = weak_refresh
                                            .update(cx, |s, cx| s.refresh_enabled_providers(cx));
                                    }),
                            )
                            .child(
                                Button::new("quota-hover-manage")
                                    .ghost()
                                    .small()
                                    .size(px(24.))
                                    .rounded(px(7.))
                                    .icon(IconName::Settings)
                                    .accessibility_label(t(
                                        "Manage provider quotas",
                                        "管理供应商额度",
                                    ))
                                    .tooltip(t("Open Provider Settings", "前往供应商设置"))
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
                scroll_edges::VerticalScroll::new(
                    col().id("quota-hover-scroll").w_full().child(body),
                )
                .w_full()
                .max_h(px(max_body_h))
                .scrollbar(),
            )
    }

    fn toggle_provider(&mut self, agent: Agent, enabled: bool, cx: &mut Context<Self>) {
        let old = self.settings.providers;
        self.settings.providers.set_enabled(agent, enabled);
        let result = self
            .settings
            .save(self.settings.appearance.clone(), self.settings.general);
        if let Err(error) = result {
            self.settings.providers = old;
            self.settings.error = Some(tf!(
                "Failed to save provider settings · {error:#}",
                "保存供应商设置失败 · {error:#}"
            ));
        } else {
            self.settings.error = None;
        }
        cx.notify();
    }

    pub(super) fn open_provider_terminal(
        &mut self,
        agent: Agent,
        command: impl Into<String>,
        tip_hint: Option<&'static str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let command = command.into();
        if let Some(prev) = self.settings.provider_terminal.active.take()
            && prev.agent != agent
        {
            if prev.agent == Agent::PiChat {
                self.reload_pi_relays();
            }
            self.run_provider_action(prev.agent, None, cx);
        }
        self.settings.provider_terminal.marked.borrow_mut().clear();
        self.settings.provider_terminal.scroll_remainder.set(0.);
        self.settings.provider_terminal.scrollbar.reset();
        self.settings.provider_terminal.pointer.reset();

        let theme = terminal_pane::terminal_theme(cx);
        let preferred = self.settings.general.terminal_shell;
        let shell = self.settings.resolve_terminal_shell();
        let state_path = UiState::path(&self.ui_state_dir);
        let dir = std::env::home_dir()
            .or_else(|| self.view.work_dir.clone())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(std::env::temp_dir);

        let session = Session::start(dir, theme, shell, preferred, state_path);
        let worker_id = session.worker_id;
        let channel = session.channel.clone();
        let mut updates = session.updates.clone();
        let mut send_updates = session.updates.clone();
        let initial = updates.borrow().clone();

        let watcher = cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let latest = updates.borrow().clone();
                let keep = this.update(cx, |s, cx| {
                    let Some(active) = s.settings.provider_terminal.active.as_mut() else {
                        return false;
                    };
                    if active.session.worker_id != worker_id {
                        return false;
                    }
                    let was_running = !matches!(active.updates.status, TerminalStatus::Exited(_));
                    let exited_now =
                        was_running && matches!(latest.status, TerminalStatus::Exited(_));
                    let finished_cmd = active.saw_busy && !latest.busy;
                    if latest.busy {
                        active.saw_busy = true;
                    }
                    active.updates = latest;
                    if finished_cmd || exited_now {
                        active.saw_busy = false;
                        if agent == Agent::PiChat {
                            s.reload_pi_relays();
                        }
                        s.run_provider_action(agent, None, cx);
                    }
                    cx.notify();
                    true
                });
                if !matches!(keep, Ok(true)) {
                    break;
                }
            }
        });

        let mut normalized = command.replace("\r\n", "\r").replace('\n', "\r");
        if !normalized.ends_with('\r') {
            normalized.push('\r');
        }
        cx.spawn(async move |this, cx| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                let status = send_updates.borrow().status.clone();
                match status {
                    TerminalStatus::Running => break,
                    TerminalStatus::Exited(_) => return,
                    TerminalStatus::Starting => {
                        if Instant::now() >= deadline || send_updates.changed().await.is_err() {
                            return;
                        }
                    }
                }
            }
            cx.background_executor()
                .timer(Duration::from_millis(120))
                .await;
            let still_active = this
                .update(cx, |s, _| {
                    s.settings
                        .provider_terminal
                        .active
                        .as_ref()
                        .is_some_and(|active| active.session.worker_id == worker_id)
                })
                .unwrap_or(false);
            if still_active {
                let _ = channel.send(TerminalInput::Text(normalized));
            }
        })
        .detach();

        let auth_watcher = providers::supports_auth_watch(agent).then(|| {
            cx.spawn(async move |this, cx| {
                let (watch_key, mut last) = cx
                    .background_executor()
                    .spawn(async move {
                        let key = providers::auth_watch_key(agent);
                        let snap = providers::auth_snapshot(agent, key.as_deref());
                        (key, snap)
                    })
                    .await;
                let mut pending_refresh = this
                    .update(cx, |s, _| {
                        let card_signed_in = s.settings.provider_cards[agent as usize]
                            .status
                            .as_ref()
                            .and_then(|st| st.signed_in);
                        should_refresh_inline_auth(&last, &last, card_signed_in)
                    })
                    .unwrap_or(false);
                loop {
                    if !pending_refresh {
                        cx.background_executor()
                            .timer(PROVIDER_AUTH_WATCH_INTERVAL)
                            .await;
                    }
                    let key_for_poll = watch_key.clone();
                    let current = cx
                        .background_executor()
                        .spawn(
                            async move { providers::auth_snapshot(agent, key_for_poll.as_deref()) },
                        )
                        .await;
                    let keep = this.update(cx, |s, cx| {
                        let Some(active) = s.settings.provider_terminal.active.as_ref() else {
                            return false;
                        };
                        if active.session.worker_id != worker_id
                            || matches!(active.updates.status, TerminalStatus::Exited(_))
                        {
                            return false;
                        }
                        let card = &s.settings.provider_cards[agent as usize];
                        let card_signed_in = card.status.as_ref().and_then(|st| st.signed_in);
                        let needs_refresh = pending_refresh
                            || should_refresh_inline_auth(&last, &current, card_signed_in);
                        if needs_refresh {
                            if card.checking || card.action.is_some() {
                                pending_refresh = true;
                            } else {
                                // Inline login bypasses the normal login action. Idle ACP
                                // workers still hold the credentials they started with.
                                if agent == Agent::CodeBuddyChat
                                    && current.signed_in == Some(true)
                                    && (current != last || card_signed_in == Some(false))
                                {
                                    s.chats.release_provider(&s.view.library, agent);
                                }
                                last = current;
                                pending_refresh = false;
                                if agent == Agent::PiChat {
                                    s.reload_pi_relays();
                                }
                                s.run_provider_action(agent, None, cx);
                            }
                        }
                        true
                    });
                    if !matches!(keep, Ok(true)) {
                        break;
                    }
                    if pending_refresh {
                        cx.background_executor()
                            .timer(PROVIDER_AUTH_WATCH_INTERVAL)
                            .await;
                    }
                }
            })
        });

        self.settings.provider_terminal.active = Some(ProviderTerminalSession {
            agent,
            command,
            hint: tip_hint,
            session,
            updates: initial,
            _watcher: watcher,
            _auth_watcher: auth_watcher,
            saw_busy: false,
        });
        self.settings.provider_terminal.focus.focus(w, cx);
        cx.notify();
    }

    pub(super) fn close_provider_terminal(
        &mut self,
        refresh: bool,
        return_focus: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let Some(prev) = self.settings.provider_terminal.active.take() else {
            return;
        };
        self.settings.provider_terminal.marked.borrow_mut().clear();
        self.settings.provider_terminal.scroll_remainder.set(0.);
        self.settings.provider_terminal.scrollbar.reset();
        self.settings.provider_terminal.pointer.reset();
        if let Some(window) = return_focus {
            self.settings.focus.focus(window, cx);
        }
        if refresh {
            if prev.agent == Agent::PiChat {
                self.reload_pi_relays();
            }
            self.run_provider_action(prev.agent, None, cx);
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
        let inline_terminal = if self.settings.open && self.settings.page == Page::Providers {
            provider_terminal_action_spec(agent, action)
        } else {
            None
        };
        if matches!(action, Action::Uninstall | Action::Logout) {
            let title = tf!("{} {}?", "{} {}？", action.label(), agent.name());
            let detail = if action == Action::Uninstall {
                t(
                    "This removes the local CLI. Projects and session history will be preserved.",
                    "将移除本机 CLI。项目和会话记录会保留。",
                )
            } else {
                t(
                    "This signs out the local CLI account. You can sign back in anytime.",
                    "将退出本机 CLI 的账号，重新登录后可继续使用。",
                )
            };
            let answer = w.prompt(
                PromptLevel::Warning,
                &title,
                Some(detail),
                &[t("Cancel", "取消"), action.label()],
                cx,
            );
            cx.spawn_in(w, async move |this, cx| {
                if answer.await == Ok(1) {
                    let _ = this.update_in(cx, |s, w, cx| {
                        if let Some((cmd, tip)) = inline_terminal {
                            s.open_provider_terminal(agent, cmd, tip, w, cx);
                        } else {
                            s.run_provider_action(agent, Some(action), cx);
                        }
                    });
                }
            })
            .detach();
        } else if let Some((cmd, tip)) = inline_terminal {
            self.open_provider_terminal(agent, cmd, tip, w, cx);
        } else {
            self.run_provider_action(agent, Some(action), cx);
        }
    }

    pub(super) fn run_provider_action(
        &mut self,
        agent: Agent,
        action: Option<Action>,
        cx: &mut Context<Self>,
    ) {
        let account_busy = agent == Agent::AntigravityChat && self.settings.account_busy();
        let card = &mut self.settings.provider_cards[agent as usize];
        if card.checking || card.action.is_some() || account_busy {
            return;
        }
        let previous_version = card.current_version().map(str::to_owned);
        if let Some(action) = action {
            if self.chats.provider_busy(&self.view.library, agent) {
                let busy_msg = provider_busy_feedback();
                card.feedback = Some(Err(busy_msg.into()));
                self.push_notice(
                    notices::NoticeLevel::Warning,
                    format!("{} · {busy_msg}", agent.name()),
                    cx,
                );
                cx.notify();
                return;
            }
            if matches!(
                action,
                Action::Login | Action::Logout | Action::Uninstall | Action::Update
            ) {
                self.chats.release_provider(&self.view.library, agent);
            }
            card.action = Some(action);
            card.feedback = None;
            if matches!(action, Action::Update | Action::Install | Action::Uninstall) {
                card.version_error = None;
            }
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
                let mut action_succeeded = false;
                if let Some((action, result)) = action.zip(result) {
                    let outcome = result.and_then(|()| {
                        let confirmed = match action {
                            Action::Install | Action::Update => {
                                status.installation != Installation::Missing
                            }
                            Action::Uninstall => status.installation == Installation::Missing,
                            Action::Login => {
                                !agent.uses_browser_login() || status.signed_in == Some(true)
                            }
                            Action::Logout => {
                                !agent.uses_browser_login() || status.signed_in == Some(false)
                            }
                        };
                        anyhow::ensure!(
                            confirmed,
                            "{}",
                            t(
                                "Could not confirm status update after CLI exited",
                                "CLI 返回后未能确认状态已更新"
                            )
                        );
                        let msg = match action {
                            Action::Login => None,
                            Action::Update => Some(
                                match (previous_version.as_deref(), status.version.as_deref()) {
                                    (Some(old), Some(new))
                                        if providers::is_newer_version(new, old) =>
                                    {
                                        tf!(
                                            "Updated from {} to {}",
                                            "已从 {} 更新至 {}",
                                            providers::format_version_tag(old),
                                            providers::format_version_tag(new)
                                        )
                                    }
                                    (_, Some(new)) => {
                                        tf!(
                                            "Already on latest version {}",
                                            "已是最新版本 {}",
                                            providers::format_version_tag(new)
                                        )
                                    }
                                    _ => t("Update complete", "更新完成").into(),
                                },
                            ),
                            _ => Some(tf!("{} complete", "{}完成", action.label())),
                        };
                        Ok(msg)
                    });
                    action_succeeded = outcome.is_ok();
                    card.feedback = outcome
                        .map_err(|error| {
                            tf!(
                                "{} failed · {error:#}",
                                "{}失败 · {error:#}",
                                action.label()
                            )
                        })
                        .transpose();
                }
                if status.installation == Installation::Missing {
                    card.clear_version_check();
                } else if matches!(action, Some(Action::Install | Action::Update))
                    && action_succeeded
                    && let Some(ver) = status.version.as_deref()
                    && card
                        .latest_version
                        .as_deref()
                        .is_none_or(|lat| !providers::is_newer_version(lat, ver))
                {
                    card.latest_version = Some(ver.to_owned());
                    card.version_checked_at = Some(std::time::Instant::now());
                    card.version_checked_local = Some(chrono::Local::now());
                    card.version_error = None;
                }
                let should_check_version = action.is_none()
                    && s.settings.open
                    && s.settings.page == Page::Providers
                    && status.installation != Installation::Missing
                    && card.version_check_stale()
                    && !card.version_checking;
                let signed_in_now = status.signed_in;
                let login_succeeded = action == Some(Action::Login)
                    && signed_in_now == Some(true)
                    && card.feedback.as_ref().is_none_or(Result::is_ok);
                let login_failure = if action == Some(Action::Login) && !s.settings.open {
                    card.feedback
                        .as_ref()
                        .and_then(|res| res.as_ref().err().cloned())
                } else {
                    None
                };
                #[cfg(windows)]
                let agy_sync_status = (agent == Agent::AntigravityChat
                    && matches!(signed_in_now, Some(true) | Some(false)))
                .then(|| status.clone());
                let cache_update = apply_probe_status(
                    card,
                    agent,
                    status,
                    action,
                    std::time::Instant::now(),
                    chrono::Utc::now(),
                );
                if let Some(active) = s.settings.provider_terminal.active.as_mut()
                    && active.agent == agent
                    && let Some(updated_hint) =
                        provider_terminal_hint_for_signed_in(agent, signed_in_now)
                {
                    active.hint = Some(updated_hint);
                }
                s.apply_quota_cache_update(agent, cache_update, cx);
                #[cfg(windows)]
                if let Some(agy_status) = agy_sync_status {
                    s.sync_antigravity_account_from_status(&agy_status, cx);
                }
                if login_succeeded || signed_in_now == Some(true) {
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
                                tf!(
                                    "{} · {} complete",
                                    "{} · {}完成",
                                    agent.name(),
                                    action.label()
                                ),
                                cx,
                            );
                        }
                        None => {}
                    }
                }
                if should_check_version {
                    s.check_provider_version(agent, false, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn provider_options(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let checking = self
            .settings
            .provider_cards
            .iter()
            .any(|card| card.checking || card.version_checking);
        let updatable_count = Agent::ALL
            .into_iter()
            .filter(|&agent| self.settings.provider_cards[agent as usize].can_one_click_update())
            .count();
        let any_updating = self
            .settings
            .provider_cards
            .iter()
            .any(|card| card.action == Some(Action::Update));
        let selected = self.settings.selected_provider;
        let surfaces = Surfaces::new(cx);

        col()
            .w_full()
            .max_w(px(1020.))
            .mx_auto()
            .gap_4()
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        col()
                            .gap_0p5()
                            .child(heading(t("Providers", "供应商")))
                            .child(
                                hint(
                                    t(
                                        "Manage local CLI providers, updates, account quotas, and custom Pi relays.",
                                        "管理本地 CLI 供应商、版本更新、账号额度与 Pi 中转站自定义模型。",
                                    ),
                                    cx,
                                )
                                .text_xs(),
                            ),
                    )
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .when(updatable_count > 0, |r| {
                                r.child(
                                    Button::new("update-all-providers")
                                        .small()
                                        .primary()
                                        .rounded(px(8.))
                                        .icon(gpui::assets::IconName::Sparkles)
                                        .loading(any_updating)
                                        .disabled(any_updating)
                                        .label(if any_updating {
                                            t("Updating…", "正在更新…").to_owned()
                                        } else {
                                            tf!(
                                                "Update All ({updatable_count})",
                                                "一键更新全部 ({updatable_count})"
                                            )
                                        })
                                        .accessibility_label(t(
                                            "Update all eligible providers",
                                            "一键更新全部可更新供应商",
                                        ))
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.update_all_providers(cx);
                                        })),
                                )
                            })
                            .child(
                                Button::new("refresh-providers")
                                    .small()
                                    .ghost()
                                    .icon(IconName::RefreshCw)
                                    .loading(checking)
                                    .disabled(checking)
                                    .label(t("Refresh All", "刷新全部"))
                                    .accessibility_label(t(
                                        "Refresh all provider statuses and versions",
                                        "刷新全部供应商状态与版本",
                                    ))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        #[cfg(windows)]
                                        s.reload_antigravity_accounts();
                                        s.reload_pi_relays();
                                        s.refresh_providers(cx);
                                        s.check_all_provider_versions(true, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
            .child(
                row()
                    .items_start()
                    .gap_4()
                    .w_full()
                    .child(col().w(px(236.)).flex_shrink_0().gap_1p5().children(
                        Agent::ALL.map(|agent| self.provider_rail_item(agent, &surfaces, cx)),
                    ))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_4()
                            .child(self.provider_detail_panel(selected, &surfaces, window, cx)),
                    ),
            )
    }

    fn provider_rail_item(
        &self,
        agent: Agent,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let card = &self.settings.provider_cards[agent as usize];
        let status = card.status.as_ref();
        let installation = status.map(|info| info.installation);
        let signed_in = status.and_then(|info| info.signed_in);
        let enabled = self.settings.provider_enabled(agent);
        let active = self.settings.selected_provider == agent;

        let has_update = card.has_update();
        let current_ver = card.current_version().map(providers::format_version_tag);
        let latest_ver = card
            .latest_version
            .as_deref()
            .map(providers::format_version_tag);
        let (dot_color, status_text): (Hsla, String) = if let Some(action) = card.action {
            (cx.theme().ring, action_in_progress_label(action))
        } else if installation.is_none() && card.checking {
            (surfaces.soft, t("Checking…", "检测中…").into())
        } else if installation == Some(Installation::Missing) {
            (surfaces.soft, t("Not installed", "未安装").into())
        } else if has_update
            && let (Some(cur), Some(lat)) = (current_ver.as_deref(), latest_ver.as_deref())
        {
            let color = match signed_in {
                Some(true) => cx.theme().success,
                Some(false) => cx.theme().warning,
                None => cx.theme().ring,
            };
            (color, format!("{cur} → {lat}"))
        } else if signed_in == Some(true) {
            let label = match current_ver.as_deref() {
                Some(ver) => tf!("Ready · {ver}", "已就绪 · {ver}"),
                None => t("Ready", "已就绪").into(),
            };
            (cx.theme().success, label)
        } else if signed_in == Some(false) {
            let label = match current_ver.as_deref() {
                Some(ver) => tf!("Signed out · {ver}", "未登录 · {ver}"),
                None => t("Signed out", "未登录").into(),
            };
            (cx.theme().warning, label)
        } else {
            (surfaces.soft, t("Pending", "待检测").into())
        };

        let pi_relay_count = if agent == Agent::PiChat {
            self.settings.pi_relays.providers.len()
        } else {
            0
        };
        #[cfg(unix)]
        let agy_account_count: usize = 0;
        #[cfg(windows)]
        let agy_account_count = if agent == Agent::AntigravityChat {
            self.settings.antigravity_accounts.count()
        } else {
            0
        };
        let feedback_error = card
            .feedback
            .as_ref()
            .and_then(|result| result.as_ref().err())
            .cloned();

        Button::new(("provider-nav", agent as usize))
            .ghost()
            .w_full()
            .h(px(58.))
            .px_3()
            .rounded(px(12.))
            .cursor_pointer()
            .border_1()
            .border_color(if active {
                surfaces.accent_edge
            } else {
                transparent_black()
            })
            .when(active, |b| b.bg(surfaces.tint))
            .accessibility_label(tf!("Select provider {}", "选择供应商 {}", agent.name()))
            .child(
                row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2p5()
                    .child(
                        row()
                            .justify_center()
                            .items_center()
                            .flex_shrink_0()
                            .size(px(32.))
                            .rounded(px(9.))
                            .bg(if active { surfaces.card } else { surfaces.over })
                            .when(!enabled, |tile| tile.opacity(0.5))
                            .child(agent_icon(agent, cx).with_size(px(18.))),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                row()
                                    .justify_between()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .when(active, |d| d.font_weight(FontWeight::MEDIUM))
                                            .when(!enabled, |d| d.text_color(surfaces.soft))
                                            .child(agent.name()),
                                    )
                                    .when(!enabled, |r| {
                                        r.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.))
                                                .text_color(surfaces.soft)
                                                .bg(surfaces.over)
                                                .rounded(px(5.))
                                                .px_1p5()
                                                .py_0p5()
                                                .child(t("Disabled", "已停用")),
                                        )
                                    })
                                    .when(enabled && has_update, |r| {
                                        r.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().ring)
                                                .bg(surfaces.tint)
                                                .border_1()
                                                .border_color(surfaces.accent_edge)
                                                .rounded(px(5.))
                                                .px_1p5()
                                                .py(px(1.))
                                                .child(t("Update", "可更新")),
                                        )
                                    })
                                    .when(enabled && !has_update && pi_relay_count > 0, |r| {
                                        r.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.))
                                                .text_color(cx.theme().ring)
                                                .bg(surfaces.tint)
                                                .rounded(px(5.))
                                                .px_1p5()
                                                .py_0p5()
                                                .child(tf!(
                                                    "{pi_relay_count} relays",
                                                    "{pi_relay_count} 中转"
                                                )),
                                        )
                                    })
                                    .when(enabled && !has_update && agy_account_count >= 2, |r| {
                                        r.child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(px(10.))
                                                .text_color(cx.theme().ring)
                                                .bg(surfaces.tint)
                                                .rounded(px(5.))
                                                .px_1p5()
                                                .py_0p5()
                                                .child(tf!(
                                                    "{agy_account_count} accounts",
                                                    "{agy_account_count} 账号"
                                                )),
                                        )
                                    }),
                            )
                            .child(
                                row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .size(px(6.))
                                            .rounded_full()
                                            .flex_shrink_0()
                                            .bg(dot_color),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_xs()
                                            .text_color(surfaces.soft)
                                            .child(status_text),
                                    )
                                    .when_some(feedback_error, |r, err| {
                                        r.child(
                                            div()
                                                .id(("provider-rail-err", agent as usize))
                                                .flex_shrink_0()
                                                .tooltip(move |window, cx| {
                                                    Tooltip::new(err.clone()).build(window, cx)
                                                })
                                                .child(
                                                    Icon::new(
                                                        gpui::assets::IconName::TriangleAlert,
                                                    )
                                                    .with_size(px(12.))
                                                    .text_color(surfaces.warning),
                                                ),
                                        )
                                    }),
                            ),
                    ),
            )
            .on_click(cx.listener(move |s, _, _, cx| {
                if s.settings.selected_provider != agent {
                    s.close_provider_terminal(true, None, cx);
                }
                s.settings.selected_provider = agent;
                if agent == Agent::PiChat && !s.settings.pi_relays.loaded {
                    s.reload_pi_relays();
                } else if agent == Agent::CodexChat
                    && !s
                        .ui_state
                        .known_models
                        .contains_key(provider_config_key(Agent::CodexChat))
                {
                    s.probe_codex_models(cx);
                }
                cx.notify();
            }))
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
            .accessibility_label(tf!("Manage {}", "管理 {}", agent.name()))
            .tooltip(t("More actions", "更多操作"))
            .disabled(disabled)
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let item = |action: Action| {
                    let weak = weak.clone();
                    let icon = match action {
                        Action::Install | Action::Update => gpui::assets::IconName::Download,
                        Action::Login => gpui::assets::IconName::LogIn,
                        Action::Logout => gpui::assets::IconName::LogOut,
                        Action::Uninstall => gpui::assets::IconName::Trash,
                    };
                    PopupMenuItem::new(action.label())
                        .icon(icon)
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |s, cx| {
                                s.request_provider_action(agent, action, window, cx)
                            });
                        })
                };
                let weak_refresh = weak.clone();
                let mut menu = menu.item(
                    PopupMenuItem::new(t("Refresh status & version", "刷新状态与版本"))
                        .icon(gpui::assets::IconName::RotateCw)
                        .on_click(move |_, _, cx| {
                            let _ = weak_refresh.update(cx, |s, cx| {
                                #[cfg(windows)]
                                if agent == Agent::AntigravityChat {
                                    s.reload_antigravity_accounts();
                                }
                                if agent == Agent::PiChat {
                                    s.reload_pi_relays();
                                }
                                s.run_provider_action(agent, None, cx);
                                s.check_provider_version(agent, true, cx);
                            });
                        }),
                );
                if installation == Some(Installation::Managed) {
                    let weak_update = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Update to latest", "更新到最新"))
                            .icon(gpui::assets::IconName::Download)
                            .on_click(move |_, window, cx| {
                                let _ = weak_update.update(cx, |s, cx| {
                                    s.request_provider_action(agent, Action::Update, window, cx)
                                });
                            }),
                    );
                }
                menu = menu.separator();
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
                        PopupMenuItem::new(t("System Uninstall", "系统卸载"))
                            .icon(gpui::assets::IconName::Trash)
                            .on_click(|_, _, cx| cx.open_url("ms-settings:appsfeatures")),
                    )
                } else {
                    menu.item(item(Action::Uninstall))
                }
            })
    }

    fn provider_detail_panel(
        &self,
        agent: Agent,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let card = &self.settings.provider_cards[agent as usize];
        let status = card.status.as_ref();
        let installation = status.map(|info| info.installation);
        let signed_in = status.and_then(|info| info.signed_in);
        let enabled = self.settings.provider_enabled(agent);
        let identity = match installation {
            None => {
                if agent.supports_quota() {
                    t("Loading account and quota…", "正在读取账号和额度…")
                } else {
                    t("Checking local CLI status…", "正在检测本地 CLI 状态…")
                }
            }
            Some(Installation::Missing) => t("Local CLI not installed", "尚未安装本地 CLI"),
            Some(_) => match signed_in {
                Some(true) => status
                    .and_then(|info| info.identity.as_ref().map(providers::Identity::label))
                    .unwrap_or_else(|| t("Signed in", "已登录")),
                Some(false) => match agent {
                    Agent::OpenCodeChat => t(
                        "Installed · Click Sign in to configure models (opencode auth login)",
                        "已安装 · 点击登录配置模型（opencode auth login）",
                    ),
                    Agent::CodeBuddyChat => t(
                        "Installed · Click Sign in and run /login in the terminal",
                        "已安装 · 点击登录并在终端输入 /login",
                    ),
                    Agent::PiChat => t(
                        "Installed · Add a relay below, or run /login in the terminal for official sources",
                        "已安装 · 可在下方直接添加中转站，或通过终端 /login 登录官方模型源",
                    ),
                    _ => t("Installed · Not signed in", "已安装 · 尚未登录"),
                },
                None => t(
                    "Installed · Unable to confirm sign-in status",
                    "已安装 · 无法确认登录状态",
                ),
            },
        }
        .to_owned();
        let protocol_tag = match agent {
            Agent::AntigravityChat => "Antigravity CLI",
            Agent::CodexChat => "Codex App Server",
            Agent::OpenCodeChat => "ACP · opencode",
            Agent::CodeBuddyChat => "ACP · codebuddy",
            Agent::PiChat => "RPC · pi",
        };
        let disabled = card.checking
            || card.action.is_some()
            || (agent == Agent::AntigravityChat && self.settings.account_busy());
        let current_version_tag = card.current_version().map(providers::format_version_tag);
        let latest_version_tag = card
            .latest_version
            .as_deref()
            .map(providers::format_version_tag);
        let has_update = card.has_update();
        let can_one_click_update = card.can_one_click_update();
        let is_installed = installation.is_some_and(|kind| kind != Installation::Missing);
        let is_updating = card.action == Some(Action::Update);

        let version_strip: Option<Div> = if !is_installed {
            None
        } else if is_updating {
            Some(
                row()
                    .w_full()
                    .border_t_1()
                    .border_color(surfaces.line)
                    .pt_3()
                    .gap_2()
                    .items_center()
                    .child(Spinner::new().xsmall().color(cx.theme().ring))
                    .child(div().text_xs().text_color(surfaces.sub).child(tf!(
                        "Updating {} CLI to the latest version, please wait…",
                        "正在将 {} CLI 更新至最新版本，请稍候…",
                        agent.name()
                    ))),
            )
        } else if has_update {
            let version_arrow = match (
                current_version_tag.as_deref(),
                latest_version_tag.as_deref(),
            ) {
                (Some(cur), Some(lat)) => format!("{cur} → {lat}"),
                (_, Some(lat)) => lat.to_owned(),
                _ => t("latest version", "最新版本").to_owned(),
            };
            let external_note = (installation == Some(Installation::External)).then_some(t(
                "Externally installed — update via your original package manager",
                "外部安装，请通过原安装渠道更新",
            ));
            Some(
                row()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2p5()
                    .rounded(px(10.))
                    .bg(surfaces.tint)
                    .border_1()
                    .border_color(surfaces.accent_edge)
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(gpui::assets::IconName::Sparkles)
                                    .with_size(px(14.))
                                    .text_color(cx.theme().ring)
                                    .flex_shrink_0(),
                            )
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(tf!(
                                                "Update available  {version_arrow}",
                                                "发现新版本  {version_arrow}"
                                            )),
                                    )
                                    .when_some(external_note, |c, note| {
                                        c.child(
                                            div().text_xs().text_color(surfaces.sub).child(note),
                                        )
                                    }),
                            ),
                    )
                    .when(can_one_click_update, |r| {
                        r.child(
                            Button::new(("provider-one-click-update", agent as usize))
                                .primary()
                                .small()
                                .rounded(px(8.))
                                .flex_shrink_0()
                                .label(t("Update Now", "一键更新"))
                                .accessibility_label(tf!(
                                    "Update {} now",
                                    "一键更新 {}",
                                    agent.name()
                                ))
                                .disabled(disabled)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.request_provider_action(agent, Action::Update, w, cx);
                                })),
                        )
                    }),
            )
        } else {
            let checked_suffix = card
                .version_checked_local
                .map(|t| format!(" · {}", t.format("%H:%M:%S")))
                .unwrap_or_default();
            let left = if card.version_checking {
                row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(Spinner::new().xsmall().color(cx.theme().ring))
                    .child(div().text_xs().text_color(surfaces.sub).truncate().child(
                        match current_version_tag.as_deref() {
                            Some(ver) => tf!(
                                "Current {ver} · Checking for updates…",
                                "当前版本 {ver} · 正在检测最新版本…"
                            ),
                            None => t("Checking for updates…", "正在检测最新版本…").to_owned(),
                        },
                    ))
            } else if let Some(err) = card.version_error.as_ref() {
                let err_tip = err.clone();
                row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(gpui::assets::IconName::TriangleAlert)
                            .with_size(px(13.))
                            .text_color(surfaces.warning)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .id(("provider-version-err", agent as usize))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(surfaces.warning)
                            .tooltip(move |window, cx| {
                                Tooltip::new(err_tip.clone()).build(window, cx)
                            })
                            .child(tf!("Version check failed · {err}", "版本检测失败 · {err}")),
                    )
            } else if let Some(latest) = latest_version_tag.as_deref() {
                row()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_1p5()
                    .child(
                        Icon::new(gpui::assets::IconName::CircleCheck)
                            .with_size(px(13.))
                            .text_color(surfaces.positive_badge_fg)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(surfaces.soft)
                            .child(match current_version_tag.as_deref() {
                                Some(cur) => tf!(
                                    "Up to date ({cur}){checked_suffix}",
                                    "当前已是最新（{cur}）{checked_suffix}"
                                ),
                                None => tf!(
                                    "Latest {latest}{checked_suffix}",
                                    "最新版本 {latest}{checked_suffix}"
                                ),
                            }),
                    )
            } else {
                row().flex_1().min_w_0().items_center().child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(surfaces.soft)
                        .child(match current_version_tag.as_deref() {
                            Some(cur) => tf!(
                                "Current {cur} · Not checked for updates yet",
                                "当前版本 {cur} · 尚未检测远程更新"
                            ),
                            None => t(
                                "Unable to read current CLI version",
                                "未能读取当前 CLI 版本",
                            )
                            .to_owned(),
                        }),
                )
            };

            Some(
                row()
                    .w_full()
                    .border_t_1()
                    .border_color(surfaces.line)
                    .pt_2p5()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(left)
                    .when(
                        card.version_error.is_some() && !card.version_checking,
                        |r| {
                            r.child(
                                Button::new(("provider-check-version", agent as usize))
                                    .ghost()
                                    .small()
                                    .rounded(px(8.))
                                    .disabled(disabled)
                                    .label(t("Retry", "重试"))
                                    .accessibility_label(tf!(
                                        "Recheck latest version for {}",
                                        "重新检测 {} 最新版本",
                                        agent.name()
                                    ))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.check_provider_version(agent, true, cx);
                                    })),
                            )
                        },
                    ),
            )
        };

        let hero = col()
            .w_full()
            .rounded(px(16.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .p_5()
            .gap_3()
            .child(
                row()
                    .gap_3()
                    .items_center()
                    .child(
                        row()
                            .justify_center()
                            .items_center()
                            .flex_shrink_0()
                            .size(px(46.))
                            .rounded(px(13.))
                            .bg(surfaces.tint)
                            .child(agent_icon(agent, cx).with_size(px(25.))),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                row()
                                    .gap_2()
                                    .flex_wrap()
                                    .items_center()
                                    .child(heading(agent.name()).text_base())
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(surfaces.soft)
                                            .bg(surfaces.over)
                                            .rounded(px(6.))
                                            .px_2()
                                            .py_0p5()
                                            .child(protocol_tag),
                                    )
                                    .when_some(current_version_tag.clone(), |row, version| {
                                        row.child(
                                            div()
                                                .text_xs()
                                                .text_color(surfaces.soft)
                                                .bg(surfaces.over)
                                                .rounded(px(6.))
                                                .px_2()
                                                .py_0p5()
                                                .child(version),
                                        )
                                    })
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
                                    .items_center()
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
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .flex_shrink_0()
                            .when_some(installation, |row, installation| {
                                let action = if installation == Installation::Missing {
                                    Some(Action::Install)
                                } else if signed_in != Some(true) {
                                    Some(Action::Login)
                                } else {
                                    None
                                };
                                row.when_some(action, |row, action| {
                                    let cta_label = if agent == Agent::PiChat
                                        && action == Action::Login
                                    {
                                        t("Terminal Sign In", "终端登录")
                                    } else {
                                        action.label()
                                    };
                                    row.child(
                                        Button::new((agent.name(), action as usize))
                                            .small()
                                            .primary()
                                            .rounded(px(8.))
                                            .label(cta_label)
                                            .accessibility_label(format!(
                                                "{cta_label} {}",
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
                                    .accessibility_label(tf!(
                                        "Enable {}",
                                        "启用 {}",
                                        agent.name()
                                    ))
                                    .checked(enabled)
                                    .on_click(cx.listener(move |s, on: &bool, _, cx| {
                                        s.toggle_provider(agent, *on, cx)
                                    })),
                            )
                            .when(is_installed, |row| {
                                row.child(Self::provider_menu(
                                    agent,
                                    installation,
                                    signed_in,
                                    disabled,
                                    cx,
                                ))
                            }),
                    ),
            )
            .children(version_strip)
            .when_some(
                card.action.filter(|action| *action != Action::Update),
                |d, action| {
                    d.child(
                        div()
                            .border_t_1()
                            .border_color(surfaces.line)
                            .pt_2p5()
                            .child(hint(
                                if action == Action::Login {
                                    if agent.uses_browser_login() {
                                        t(
                                            "Complete sign-in in the browser window opened by the provider.",
                                            "请在供应商打开的浏览器中完成登录。",
                                        )
                                        .into()
                                    } else {
                                        t(
                                            "Complete sign-in in the terminal below. Status will refresh automatically once authenticated.",
                                            "请在弹出的终端窗口中完成登录配置，认证成功后将自动关闭终端并刷新状态。",
                                        )
                                        .into()
                                    }
                                } else {
                                    action_in_progress_label(action)
                                },
                                cx,
                            )),
                    )
                },
            )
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
            });

        let mut panel = col().w_full().gap_4().child(hero);

        if agent.supports_quota() {
            if status.is_none() && card.checking {
                panel = panel.child(
                    col()
                        .w_full()
                        .rounded(px(16.))
                        .border_1()
                        .border_color(surfaces.line)
                        .bg(surfaces.card)
                        .p_5()
                        .gap_3()
                        .child(heading(t("Account Quota", "账号额度")).text_base())
                        .child(usage_placeholder(agent, cx)),
                );
            } else if let Some(info) = status.filter(|info| info.signed_in == Some(true)) {
                panel = panel.child(
                    col()
                        .w_full()
                        .rounded(px(16.))
                        .border_1()
                        .border_color(surfaces.line)
                        .bg(surfaces.card)
                        .p_5()
                        .gap_3()
                        .child(heading(t("Account Quota", "账号额度")).text_base())
                        .child(provider_usage(agent, info, card, disabled, cx)),
                );
            }
            #[cfg(windows)]
            if agent == Agent::AntigravityChat && is_installed {
                panel = panel.child(self.antigravity_accounts_card(surfaces, cx));
            }
            panel = panel.child(self.provider_default_model_card(agent, surfaces, cx));
            if !agent.uses_browser_login()
                || status.is_some_and(|info| info.signed_in != Some(true))
            {
                panel = panel.child(self.provider_setup_card(
                    agent,
                    installation,
                    surfaces,
                    window,
                    cx,
                ));
            }
        } else if agent == Agent::PiChat {
            panel = panel.child(self.provider_default_model_card(agent, surfaces, cx));
            panel = panel.child(self.pi_relays_section(cx));
            panel =
                panel.child(self.provider_setup_card(agent, installation, surfaces, window, cx));
        } else {
            panel = panel.child(self.provider_default_model_card(agent, surfaces, cx));
            panel =
                panel.child(self.provider_setup_card(agent, installation, surfaces, window, cx));
        }

        panel
    }

    fn provider_default_model_card(
        &self,
        agent: Agent,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let key = provider_config_key(agent);
        let choices = self
            .ui_state
            .known_models
            .get(key)
            .cloned()
            .unwrap_or_default();
        let current_val = self
            .settings
            .chat_defaults
            .default_model(agent)
            .map(str::to_owned);
        let current_label = match &current_val {
            None => t("Follow provider default", "跟随供应商默认").to_owned(),
            Some(val) => choices
                .iter()
                .find(|c| c.value.eq_ignore_ascii_case(val))
                .map_or_else(|| val.clone(), |c| c.name.clone()),
        };
        let tip_label = current_label.clone();
        let weak_model = cx.weak_entity();
        let is_codex = agent == Agent::CodexChat;
        let probing_codex = is_codex && self.settings.codex_models_probing;
        let can_refresh_codex = is_codex && self.settings.can_probe_provider(Agent::CodexChat);

        let dropdown_label = if probing_codex && choices.is_empty() && current_val.is_none() {
            t("Loading models…", "读取模型列表中…").to_owned()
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
            .accessibility_label(tf!(
                "{} default model · {dropdown_label}",
                "{} 默认模型 · {dropdown_label}",
                agent.name()
            ))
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
                    PopupMenuItem::new(t("Follow provider default", "跟随供应商默认"))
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
                        t(
                            "Click refresh or start a Codex session to load models",
                            "点击刷新按钮或新建一次 Codex 会话以载入模型",
                        )
                    } else {
                        t(
                            "Start a session with this provider to auto-load models",
                            "打开一次该供应商会话后将自动载入可选模型",
                        )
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
            .flex_shrink_0()
            .when(is_codex, |r| {
                r.child(
                    Button::new("settings-refresh-codex-models")
                        .ghost()
                        .icon(IconName::RefreshCw)
                        .size(px(30.))
                        .rounded(px(8.))
                        .loading(probing_codex)
                        .tooltip(t(
                            "Refresh available Codex models",
                            "刷新 Codex 可选模型列表",
                        ))
                        .accessibility_label(t(
                            "Refresh available Codex models",
                            "刷新 Codex 可选模型列表",
                        ))
                        .disabled(probing_codex || !can_refresh_codex)
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.probe_codex_models(cx);
                        })),
                )
            })
            .child(dropdown);

        let subtitle = if choices.is_empty() {
            Some(if is_codex {
                t("Click refresh to load models", "点击刷新获取模型列表")
            } else {
                t(
                    "Auto-loads after opening a session",
                    "打开一次会话后自动载入",
                )
            })
        } else {
            None
        };

        col()
            .w_full()
            .rounded(px(16.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .p_5()
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_4()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(heading(t("Default Model", "默认模型")).text_base())
                            .when_some(subtitle, |c, text| c.child(hint(text, cx).text_sm())),
                    )
                    .child(right_controls),
            )
    }

    fn provider_setup_card(
        &self,
        agent: Agent,
        installation: Option<Installation>,
        surfaces: &Surfaces,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let missing = installation == Some(Installation::Missing);
        let (title, summary) = match (agent, missing) {
            (Agent::AntigravityChat, true) => (
                t("Install & Sign In", "安装与登录"),
                t(
                    "Click \"Install\" in the top right, then sign in with your Google account.",
                    "点击右上角「安装」后登录 Google 账号。",
                ),
            ),
            (Agent::AntigravityChat, false) => (
                t("Sign In", "登录"),
                t(
                    "Click \"Sign In\" in the top right to authorize your Google account.",
                    "点击右上角「登录」完成 Google 账号授权。",
                ),
            ),
            (Agent::CodexChat, true) => (
                t("Install & Sign In", "安装与登录"),
                t(
                    "Click \"Install\" in the top right, then sign in with your ChatGPT account.",
                    "点击右上角「安装」后登录 ChatGPT 账号。",
                ),
            ),
            (Agent::CodexChat, false) => (
                t("Sign In", "登录"),
                t(
                    "Click \"Sign In\" in the top right to authorize your ChatGPT account.",
                    "点击右上角「登录」完成 ChatGPT 账号授权。",
                ),
            ),
            (Agent::OpenCodeChat, true) => (
                t("Install", "安装"),
                t(
                    "Click \"Install\" in the top right or run the command below to install OpenCode CLI.",
                    "点击右上角「安装」或下方命令安装 OpenCode CLI。",
                ),
            ),
            (Agent::OpenCodeChat, false) => (
                t("Sign In & Model Sources", "登录与模型源"),
                t(
                    "Click the command below to sign in and manage model sources in the built-in terminal.",
                    "点击下方命令在内置终端登录管理模型源。",
                ),
            ),
            (Agent::CodeBuddyChat, true) => (
                t("Install", "安装"),
                t(
                    "Click \"Install\" in the top right or run the command below to install CodeBuddy CLI.",
                    "点击右上角「安装」或下方命令安装 CodeBuddy CLI。",
                ),
            ),
            (Agent::CodeBuddyChat, false) => (
                t("Sign In", "登录"),
                t(
                    "Click the command below to launch, then type /login to authenticate.",
                    "点击下方命令启动后输入 /login 完成认证。",
                ),
            ),
            (Agent::PiChat, true) => (
                t("Install", "安装"),
                t(
                    "Click \"Install\" in the top right or run the command below to install Pi CLI.",
                    "点击右上角「安装」或下方命令安装 Pi CLI。",
                ),
            ),
            (Agent::PiChat, false) => (
                t("Built-in Sign In", "内置登录"),
                t(
                    "Besides the relays above, you can also run /login for official sources or set system API key env vars.",
                    "除上方中转站外，也可运行 /login 登录官方源或使用系统 API Key 环境变量。",
                ),
            ),
        };
        let command_spec = provider_setup_command_spec(agent, missing);
        let active_terminal = self
            .settings
            .provider_terminal
            .active
            .as_ref()
            .filter(|active| active.agent == agent);
        let configured_shell_label = self
            .settings
            .resolve_terminal_shell()
            .map(|shell| shell.tab_title)
            .unwrap_or_else(|| self.settings.general.terminal_shell.tab_title());

        let mono = self.settings.appearance.resolved_mono_font().to_owned();
        col()
            .w_full()
            .rounded(px(16.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .p_5()
            .gap_3()
            .child(heading(title).text_sm())
            .child(hint(summary, cx).text_sm())
            .when_some(command_spec, |card, (display_cmd, run_cmd, tip_hint)| {
                let running_this = active_terminal.is_some();
                let run_tooltip = tf!(
                    "Click to run directly here in {configured_shell_label}",
                    "点击使用 {configured_shell_label} 直接在此运行"
                );
                card.child(
                    div()
                        .id(("provider-run-cmd", agent as usize))
                        .w_full()
                        .cursor_pointer()
                        .rounded(px(10.))
                        .bg(surfaces.content)
                        .border_1()
                        .border_color(if running_this {
                            surfaces.accent_edge
                        } else {
                            surfaces.line
                        })
                        .hover(|d| d.border_color(surfaces.accent_edge).bg(surfaces.tint))
                        .px_3()
                        .py_2()
                        .tooltip(move |window, cx| {
                            Tooltip::new(run_tooltip.clone()).build(window, cx)
                        })
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.open_provider_terminal(agent, run_cmd, tip_hint, w, cx);
                        }))
                        .child(
                            row()
                                .w_full()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .child(
                                    row()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            Icon::new(gpui::assets::IconName::Terminal)
                                                .xsmall()
                                                .text_color(if running_this {
                                                    cx.theme().ring
                                                } else {
                                                    surfaces.soft
                                                })
                                                .flex_shrink_0(),
                                        )
                                        .child(
                                            div()
                                                .font_family(mono.clone())
                                                .text_xs()
                                                .text_color(if running_this {
                                                    cx.theme().foreground
                                                } else {
                                                    surfaces.soft
                                                })
                                                .truncate()
                                                .child(display_cmd),
                                        ),
                                )
                                .child(
                                    row()
                                        .items_center()
                                        .gap_1p5()
                                        .flex_shrink_0()
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(if running_this {
                                                    cx.theme().ring
                                                } else {
                                                    surfaces.soft
                                                })
                                                .child(if running_this {
                                                    tf!(
                                                        "Rerun in {configured_shell_label}",
                                                        "重新在 {configured_shell_label} 运行"
                                                    )
                                                } else {
                                                    tf!(
                                                        "Run in {configured_shell_label}",
                                                        "在 {configured_shell_label} 运行"
                                                    )
                                                }),
                                        )
                                        .child(
                                            Icon::new(gpui::assets::IconName::CornerDownLeft)
                                                .xsmall()
                                                .text_color(if running_this {
                                                    cx.theme().ring
                                                } else {
                                                    surfaces.soft
                                                }),
                                        ),
                                ),
                        ),
                )
            })
            .when_some(active_terminal, |card, active| {
                let is_running = matches!(active.updates.status, TerminalStatus::Running);
                let dot_color = if is_running {
                    cx.theme().success
                } else {
                    surfaces.soft
                };
                let rerun_cmd = active.command.clone();
                let rerun_hint = active.hint;
                let shell_name = active.session.shell_name.clone();
                let status_label = match &active.updates.status {
                    TerminalStatus::Starting => t("Starting…", "启动中…"),
                    TerminalStatus::Running => t("Running", "运行中"),
                    TerminalStatus::Exited(_) => t("Exited", "已退出"),
                };
                let grid = self.render_terminal_grid(
                    TerminalTarget::Provider,
                    "provider-inline-terminal",
                    &active.session,
                    &active.updates,
                    window,
                    cx,
                );
                card.child(
                    col()
                        .w_full()
                        .rounded(px(12.))
                        .border_1()
                        .border_color(surfaces.line)
                        .bg(surfaces.terminal)
                        .overflow_hidden()
                        .child(
                            row()
                                .w_full()
                                .h(px(34.))
                                .px_3()
                                .justify_between()
                                .items_center()
                                .gap_2()
                                .bg(surfaces.content)
                                .border_b_1()
                                .border_color(surfaces.line)
                                .child(
                                    row()
                                        .items_center()
                                        .gap_2()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .size(px(6.))
                                                .rounded_full()
                                                .flex_shrink_0()
                                                .bg(dot_color),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().foreground)
                                                .flex_shrink_0()
                                                .child(shell_name),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(surfaces.soft)
                                                .flex_shrink_0()
                                                .child(status_label),
                                        )
                                        .when_some(active.hint, |r, tip| {
                                            r.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(surfaces.soft)
                                                    .truncate()
                                                    .child(format!("· {tip}")),
                                            )
                                        }),
                                )
                                .child(
                                    row()
                                        .items_center()
                                        .gap_1()
                                        .flex_shrink_0()
                                        .child(
                                            Button::new("provider-inline-terminal-refresh")
                                                .ghost()
                                                .xsmall()
                                                .rounded(px(6.))
                                                .icon(IconName::RefreshCw)
                                                .tooltip(t(
                                                    "Refresh current provider sign-in status",
                                                    "刷新当前供应商登录状态",
                                                ))
                                                .accessibility_label(t(
                                                    "Refresh current provider sign-in status",
                                                    "刷新当前供应商登录状态",
                                                ))
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    if agent == Agent::PiChat {
                                                        s.reload_pi_relays();
                                                    }
                                                    s.run_provider_action(agent, None, cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("provider-inline-terminal-rerun")
                                                .ghost()
                                                .xsmall()
                                                .rounded(px(6.))
                                                .icon(gpui::assets::IconName::RotateCcw)
                                                .tooltip(t(
                                                    "Restart terminal and rerun",
                                                    "重新启动终端并运行",
                                                ))
                                                .accessibility_label(t(
                                                    "Restart terminal and rerun",
                                                    "重新启动终端并运行",
                                                ))
                                                .on_click(cx.listener(move |s, _, w, cx| {
                                                    s.open_provider_terminal(
                                                        agent,
                                                        rerun_cmd.clone(),
                                                        rerun_hint,
                                                        w,
                                                        cx,
                                                    );
                                                })),
                                        )
                                        .child(
                                            Button::new("provider-inline-terminal-close")
                                                .ghost()
                                                .xsmall()
                                                .rounded(px(6.))
                                                .icon(gpui::assets::IconName::X)
                                                .tooltip(t(
                                                    "Close terminal and refresh status",
                                                    "关闭终端并刷新状态",
                                                ))
                                                .accessibility_label(t(
                                                    "Close terminal and refresh status",
                                                    "关闭终端并刷新状态",
                                                ))
                                                .on_click(cx.listener(|s, _, w, cx| {
                                                    s.close_provider_terminal(true, Some(w), cx);
                                                })),
                                        ),
                                ),
                        )
                        .child(col().w_full().h(px(420.)).child(grid)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Agent, Installation, ProviderCard, QuotaCacheUpdate, Status, apply_probe_status,
        format_quota_reset, format_quota_reset_compact, format_relative_updated, format_stale_age,
        providers,
    };
    use chrono::Duration as ChronoDuration;

    fn sample_quota_status(remaining: f32) -> Status {
        Status {
            installation: Installation::Managed,
            version: Some("0.179.0".into()),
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
            quota_note: None,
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
            version: Some("0.180.0".into()),
            signed_in: None,
            identity: None,
            plan: None,
            groups: Vec::new(),
            quota_note: None,
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        let utc1 = utc0 + ChronoDuration::minutes(5);
        let update =
            apply_probe_status(&mut card, Agent::CodexChat, timeout_status, None, t0, utc1);
        assert_eq!(update, QuotaCacheUpdate::None);
        assert!(card.is_dimmed());
        assert!(card.stale);
        assert!(card.refresh_failed);
        assert!(card.checked_at.is_none());
        assert_eq!(card.updated_at, Some(utc0));
        assert_eq!(card.current_version(), Some("0.180.0"));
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
            version: Some("1.6.1".into()),
            signed_in: Some(false),
            identity: None,
            plan: None,
            groups: Vec::new(),
            quota_note: None,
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
        assert_eq!(
            format_relative_updated(now - ChronoDuration::seconds(30), now),
            "Updated just now"
        );
        assert_eq!(
            format_relative_updated(now - ChronoDuration::minutes(4), now),
            "4m ago"
        );
        assert_eq!(
            format_relative_updated(now - ChronoDuration::hours(2), now),
            "2h ago"
        );
        assert_eq!(
            format_stale_age(Some(now - ChronoDuration::minutes(7)), now),
            "Refresh failed; showing data from 7m ago"
        );

        let past = now - ChronoDuration::minutes(10);
        let (label_checking, tip) = format_quota_reset(past, now, true, true, false);
        assert_eq!(label_checking, "Expired · Updating");
        assert!(tip.contains("waiting for latest data"));

        let (label_idle, _) = format_quota_reset(past, now, true, false, false);
        assert_eq!(label_idle, "Expired");

        let same_day = now + ChronoDuration::minutes(30);
        let same_day_local = same_day.with_timezone(&chrono::Local);
        let (compact_same, compact_same_tip) =
            format_quota_reset_compact(same_day, now, false, false);
        if same_day_local.date_naive() == now.with_timezone(&chrono::Local).date_naive() {
            assert_eq!(compact_same, same_day_local.format("%H:%M").to_string());
        } else {
            assert_eq!(compact_same, same_day_local.format("%m/%d").to_string());
        }
        assert!(compact_same_tip.contains(&same_day_local.format("%m/%d %H:%M").to_string()));

        let next_week = now + ChronoDuration::days(4);
        let next_week_local = next_week.with_timezone(&chrono::Local);
        let (compact_future, _) = format_quota_reset_compact(next_week, now, false, false);
        assert_eq!(compact_future, next_week_local.format("%m/%d").to_string());

        let (compact_expired_checking, _) = format_quota_reset_compact(past, now, true, true);
        assert_eq!(compact_expired_checking, "Updating");
        let (compact_expired, _) = format_quota_reset_compact(past, now, true, false);
        assert_eq!(compact_expired, "Expired");
    }

    #[test]
    fn quota_popover_max_body_height_scales_with_viewport() {
        assert_eq!(super::Workspace::quota_popover_max_body_height(300.), 240.);
        assert_eq!(super::Workspace::quota_popover_max_body_height(560.), 456.);
        assert_eq!(super::Workspace::quota_popover_max_body_height(664.), 560.);
        assert_eq!(super::Workspace::quota_popover_max_body_height(900.), 560.);
    }

    #[test]
    fn inline_provider_terminal_maps_setup_and_auth_commands() {
        assert_eq!(
            super::provider_setup_command_spec(Agent::OpenCodeChat, false),
            Some(("opencode auth login", "opencode auth login", None))
        );
        assert_eq!(
            super::provider_setup_command_spec(Agent::OpenCodeChat, true),
            Some(("npm i -g @opencode/cli", "npm i -g @opencode/cli", None))
        );
        assert_eq!(
            super::provider_setup_command_spec(Agent::CodeBuddyChat, false).map(|(d, c, _)| (d, c)),
            Some(("codebuddy  →  /login", "codebuddy"))
        );
        assert_eq!(
            super::provider_setup_command_spec(Agent::PiChat, true),
            Some((
                "npm i -g @earendil-works/pi-coding-agent",
                "npm i -g @earendil-works/pi-coding-agent",
                None
            ))
        );
        assert_eq!(
            super::provider_setup_command_spec(Agent::PiChat, false).map(|(d, c, _)| (d, c)),
            Some(("pi  →  /login", "pi"))
        );
        assert_eq!(
            super::provider_setup_command_spec(Agent::CodexChat, false),
            None
        );

        assert_eq!(
            super::provider_terminal_action_spec(Agent::OpenCodeChat, super::Action::Login),
            Some(("opencode auth login", None))
        );
        assert_eq!(
            super::provider_terminal_action_spec(Agent::OpenCodeChat, super::Action::Logout),
            Some(("opencode auth logout", None))
        );
        assert_eq!(
            super::provider_terminal_action_spec(Agent::CodexChat, super::Action::Login),
            None
        );
    }

    #[test]
    fn inline_provider_auth_watch_tracks_changes_and_updates_hints() {
        let t1 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
        let t2 = std::time::UNIX_EPOCH + std::time::Duration::from_secs(200);
        let logged_out = providers::AuthSnapshot {
            signed_in: Some(false),
            modified: Some(t1),
        };
        let logged_in = providers::AuthSnapshot {
            signed_in: Some(true),
            modified: Some(t2),
        };
        let relogged_in = providers::AuthSnapshot {
            signed_in: Some(true),
            modified: Some(t2 + std::time::Duration::from_secs(10)),
        };

        assert!(!super::should_refresh_inline_auth(
            &logged_out,
            &logged_out,
            Some(false)
        ));
        assert!(super::should_refresh_inline_auth(
            &logged_out,
            &logged_in,
            Some(false)
        ));
        // Card still shows stale signed_in=false even if auth file was already updated before terminal opened.
        assert!(super::should_refresh_inline_auth(
            &logged_in,
            &logged_in,
            Some(false)
        ));
        // Account switch updates mtime even while signed_in stays true.
        assert!(super::should_refresh_inline_auth(
            &logged_in,
            &relogged_in,
            Some(true)
        ));

        assert_eq!(
            super::provider_terminal_hint_for_signed_in(Agent::CodeBuddyChat, Some(true)),
            Some("Signed in · Run /logout in the terminal to sign out")
        );
        assert_eq!(
            super::provider_terminal_hint_for_signed_in(Agent::CodeBuddyChat, Some(false)),
            Some("Run /login in the terminal to authenticate")
        );
        assert_eq!(
            super::provider_terminal_hint_for_signed_in(Agent::PiChat, Some(true)),
            Some("Model source configured · Run /logout in the terminal to remove auth")
        );
        assert_eq!(
            super::provider_terminal_hint_for_signed_in(Agent::CodexChat, Some(true)),
            None
        );
    }

    #[test]
    fn provider_card_detects_managed_and_external_updates() {
        let mut card = ProviderCard {
            status: Some(Status {
                installation: Installation::Managed,
                version: Some("2.191.1".into()),
                signed_in: Some(true),
                identity: None,
                plan: None,
                groups: Vec::new(),
                quota_note: None,
                credits: None,
                reset_credits: 0,
                resets: Vec::new(),
            }),
            latest_version: Some("2.191.3".into()),
            ..Default::default()
        };
        assert!(card.has_update());
        assert!(card.can_one_click_update());

        // External installation detects updates but does not claim one-click managed update.
        card.status.as_mut().unwrap().installation = Installation::External;
        assert!(card.has_update());
        assert!(!card.can_one_click_update());

        // Equal or older remote version is not an update.
        card.status.as_mut().unwrap().installation = Installation::Managed;
        card.latest_version = Some("2.191.1".into());
        assert!(!card.has_update());
        assert!(!card.can_one_click_update());

        // Clearing version state resets update flags.
        card.latest_version = Some("2.192.0".into());
        assert!(card.has_update());
        card.clear_version_check();
        assert!(!card.has_update());
        assert!(card.latest_version.is_none());
    }

    #[test]
    fn batch_update_skip_summary_covers_single_multi_and_partial_skips() {
        use super::{BatchUpdateSkip, notices::NoticeLevel, summarize_batch_update_skips};

        assert_eq!(summarize_batch_update_skips(2, &[]), None);

        assert_eq!(
            summarize_batch_update_skips(
                0,
                &[(Agent::AntigravityChat, BatchUpdateSkip::SessionBusy)]
            ),
            Some((
                NoticeLevel::Warning,
                "Antigravity · A session is currently using this provider. Finish the current turn and try again.".to_owned(),
            ))
        );

        assert_eq!(
            summarize_batch_update_skips(0, &[(Agent::AntigravityChat, BatchUpdateSkip::Checking)]),
            Some((
                NoticeLevel::Warning,
                "Antigravity · Refreshing status. Try again later.".to_owned(),
            ))
        );

        assert_eq!(
            summarize_batch_update_skips(
                0,
                &[
                    (Agent::AntigravityChat, BatchUpdateSkip::SessionBusy),
                    (Agent::CodexChat, BatchUpdateSkip::Checking),
                ]
            ),
            Some((
                NoticeLevel::Warning,
                "Unable to update: Antigravity (active session), Codex (refreshing)".to_owned(),
            ))
        );

        assert_eq!(
            summarize_batch_update_skips(
                1,
                &[(Agent::AntigravityChat, BatchUpdateSkip::AccountBusy)]
            ),
            Some((
                NoticeLevel::Warning,
                "Started updating 1 provider(s); skipped: Antigravity (account busy)".to_owned(),
            ))
        );
    }

    #[test]
    fn provider_card_only_triggers_initial_load_once() {
        let t0 = std::time::Instant::now();
        let utc0 = chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap();

        // Unprobed card needs an initial status probe and defers version check until status arrives.
        let mut card = ProviderCard::default();
        assert!(card.needs_initial_probe());
        assert!(!card.needs_initial_version_check());

        // Hydrated disk cache without a live check in this session still runs one initial probe.
        card.status = Some(sample_quota_status(70.));
        card.updated_at = Some(utc0);
        card.stale = true;
        assert!(card.needs_initial_probe());

        // Once probed (e.g. via startup prewarm or first visit), re-entering does not re-probe status,
        // and only runs a one-time version check if not checked yet.
        let _ = apply_probe_status(
            &mut card,
            Agent::CodexChat,
            sample_quota_status(70.),
            None,
            t0,
            utc0,
        );
        assert!(!card.needs_initial_probe());
        assert!(card.needs_initial_version_check());

        // After version check completes (or errors), re-entering triggers neither probe nor version check.
        card.latest_version = Some("0.179.0".into());
        card.version_checked_at = Some(t0);
        assert!(!card.needs_initial_probe());
        assert!(!card.needs_initial_version_check());

        card.latest_version = None;
        card.version_checked_at = None;
        card.version_error = Some("network error".into());
        assert!(!card.needs_initial_version_check());

        // Transient probe failure does not auto-retry on every page entry.
        let failed = Status {
            installation: Installation::Managed,
            version: Some("0.179.0".into()),
            signed_in: None,
            identity: None,
            plan: None,
            groups: Vec::new(),
            quota_note: None,
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        card.version_error = None;
        let _ = apply_probe_status(&mut card, Agent::CodexChat, failed, None, t0, utc0);
        assert!(card.refresh_failed);
        assert!(!card.needs_initial_probe());
        assert!(!card.needs_initial_version_check());

        // Missing CLI does not need a remote version check after initial probe.
        let mut missing = ProviderCard::default();
        let _ = apply_probe_status(
            &mut missing,
            Agent::PiChat,
            Status {
                installation: Installation::Missing,
                version: None,
                signed_in: None,
                identity: None,
                plan: None,
                groups: Vec::new(),
                quota_note: None,
                credits: None,
                reset_credits: 0,
                resets: Vec::new(),
            },
            None,
            t0,
            utc0,
        );
        assert!(!missing.needs_initial_probe());
        assert!(!missing.needs_initial_version_check());
    }

    #[test]
    fn opencode_go_quota_preserves_snapshot_on_transient_error_and_clears_without_subscription() {
        let mut card = ProviderCard::default();
        let t0 = std::time::Instant::now();
        let utc0 = chrono::DateTime::from_timestamp(1_765_000_000, 0).unwrap();

        let go_ok = Status {
            installation: Installation::External,
            version: Some("2.6.7".into()),
            signed_in: Some(true),
            identity: Some(providers::Identity::ApiKey),
            plan: Some("OpenCode Go".into()),
            groups: vec![providers::QuotaGroup {
                name: "OpenCode Go".into(),
                windows: vec![providers::Quota {
                    label: "5 小时".into(),
                    remaining: 70.,
                    resets_at: None,
                }],
            }],
            quota_note: None,
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        let update = apply_probe_status(&mut card, Agent::OpenCodeChat, go_ok, None, t0, utc0);
        assert!(matches!(update, QuotaCacheUpdate::Save(_)));
        assert!(!card.refresh_failed);

        // Transient network error for API-key Go user preserves the last valid snapshot.
        let transient = Status {
            installation: Installation::External,
            version: Some("2.6.7".into()),
            signed_in: Some(true),
            identity: Some(providers::Identity::ApiKey),
            plan: None,
            groups: Vec::new(),
            quota_note: None,
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        let update = apply_probe_status(
            &mut card,
            Agent::OpenCodeChat,
            transient,
            None,
            t0,
            utc0 + ChronoDuration::minutes(1),
        );
        assert_eq!(update, QuotaCacheUpdate::None);
        assert!(card.refresh_failed);
        assert_eq!(
            card.status.as_ref().unwrap().groups[0].windows[0].remaining,
            70.
        );

        // Definitive non-Go subscription (quota_note set) clears stale cache without error state.
        let no_sub = Status {
            installation: Installation::External,
            version: Some("2.6.7".into()),
            signed_in: Some(true),
            identity: Some(providers::Identity::Email("dev@example.com".into())),
            plan: None,
            groups: Vec::new(),
            quota_note: Some(
                "当前账号未开通 OpenCode Go 订阅（仅 Go 订阅支持官方额度查询）".into(),
            ),
            credits: None,
            reset_credits: 0,
            resets: Vec::new(),
        };
        let update = apply_probe_status(
            &mut card,
            Agent::OpenCodeChat,
            no_sub,
            None,
            t0,
            utc0 + ChronoDuration::minutes(2),
        );
        assert_eq!(update, QuotaCacheUpdate::Remove);
        assert!(!card.refresh_failed);
        assert!(card.status.as_ref().unwrap().groups.is_empty());
        assert!(card.status.as_ref().unwrap().quota_note.is_some());
    }
}
