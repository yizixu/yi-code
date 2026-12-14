use super::*;
use crate::providers::{self, Action, Installation, Status};
use gpui::component::{progress::Progress, skeleton::Skeleton};
use providers::ResetCredit;

const QUOTA_LABEL_HEIGHT: f32 = 1.4;
const QUOTA_DATE_HEIGHT: f32 = 1.25;
const QUOTA_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(60);

fn format_quota_percent(remaining: f32) -> String {
    if remaining > 0. && remaining < 1. {
        "<1%".to_owned()
    } else {
        format!("{remaining:.0}%")
    }
}

fn quota_color(remaining: f32, surfaces: &Surfaces, cx: &App) -> Hsla {
    if remaining <= 10. {
        surfaces.negative
    } else if remaining <= 20. {
        surfaces.warning
    } else {
        cx.theme().ring
    }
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
                                .child(
                                    row().h(rems(QUOTA_DATE_HEIGHT)).child(
                                        Skeleton::new().secondary().w_1_2().h_2().rounded_md(),
                                    ),
                                )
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
    surfaces: &Surfaces,
    cx: &App,
) -> Div {
    let percent = format_quota_percent(quota.remaining);
    let color = quota_color(quota.remaining, surfaces, cx);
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
                        .text_color(surfaces.sub)
                        .child(format!("{}剩余", quota.label)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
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
                .text_color(surfaces.sub)
                .when_some(quota.resets_at, |row, time| {
                    let local = time.with_timezone(&chrono::Local);
                    row.child(format!("{} 重置", local.format("%m/%d %H:%M")))
                }),
        )
}

fn provider_usage(agent: Agent, info: &Status, disabled: bool, cx: &Context<Workspace>) -> Div {
    let surfaces = Surfaces::new(cx);
    col()
        .border_t_1()
        .border_color(surfaces.line)
        .pt_3()
        .gap_3()
        .when(info.groups.is_empty(), |body| {
            let message = if matches!(info.identity, Some(providers::Identity::ApiKey)) {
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
                        .text_color(surfaces.soft)
                        .child(group.name.clone()),
                )
                .child(row().flex_1().min_w_0().flex_wrap().gap_5().children(
                    group.windows.iter().enumerate().map(|(position, quota)| {
                        let id = format!("quota-{}-{index}-{position}", agent.name());
                        quota_meter(id, &group.name, quota, &surfaces, cx)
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
                                    .disabled(disabled || !credit.valid())
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        s.confirm_reset(credit.clone(), window, cx)
                                    })),
                            )
                        }),
                )
            },
        )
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
}

impl Default for ProviderPreferences {
    fn default() -> Self {
        Self {
            codex: true,
            antigravity: true,
            opencode: true,
            codebuddy: true,
        }
    }
}

#[derive(Default)]
pub(super) struct ProviderCard {
    status: Option<Status>,
    checked_at: Option<std::time::Instant>,
    checking: bool,
    action: Option<Action>,
    feedback: Option<Result<String, String>>,
}

impl Settings {
    pub(in crate::ui) fn provider_enabled(&self, agent: Agent) -> bool {
        match agent {
            Agent::CodexChat => self.providers.codex,
            Agent::AntigravityChat => self.providers.antigravity,
            Agent::OpenCodeChat => self.providers.opencode,
            Agent::CodeBuddyChat => self.providers.codebuddy,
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
                let card = &mut s.settings.provider_cards[agent as usize];
                card.status = Some(status);
                card.checked_at = Some(std::time::Instant::now());
                let notice = match &result {
                    Ok(msg) => (notices::NoticeLevel::Success, format!("Codex · {msg}")),
                    Err(err) => (
                        notices::NoticeLevel::Error,
                        format!("Codex 额度重置失败 · {err}"),
                    ),
                };
                card.feedback = Some(result);
                card.checking = false;
                s.push_notice(notice.0, notice.1, cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn refresh_providers(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            self.run_provider_action(agent, None, cx);
        }
    }

    pub(in crate::ui) fn ensure_quota_fresh(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            if !agent.supports_quota() || !self.settings.provider_enabled(agent) {
                continue;
            }
            let card = &self.settings.provider_cards[agent as usize];
            let stale = card.status.is_none()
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
        let enabled: Vec<Agent> = Agent::ALL
            .into_iter()
            .filter(|&agent| agent.supports_quota() && self.settings.provider_enabled(agent))
            .collect();
        let checking = enabled
            .iter()
            .any(|&agent| self.settings.provider_cards[agent as usize].checking);
        let weak_refresh = weak.clone();
        let weak_reset = weak.clone();
        let popover_reset = popover.clone();
        let weak_manage = weak;

        let body = if enabled.is_empty() {
            col()
                .py_1()
                .child(hint("未启用任何供应商，点击右上角「管理」开启。", cx))
        } else {
            col().gap_2p5().children(enabled.into_iter().enumerate().map(|(idx, agent)| {
                let card = &self.settings.provider_cards[agent as usize];
                let status = card.status.as_ref();
                let installation = status.map(|info| info.installation);
                let signed_in = status.and_then(|info| info.signed_in);
                let subtitle = match installation {
                    None => Some("查询中…".to_owned()),
                    Some(Installation::Missing) => None,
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

                col()
                    .gap_2()
                    .when(idx > 0, |section| {
                        section.pt_2p5().border_t_1().border_color(surfaces.line)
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
                                                    .text_color(surfaces.sub)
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
                                let tip = text.clone();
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
                            let message = if matches!(info.identity, Some(providers::Identity::ApiKey)) {
                                "API Key 用量请在供应商控制台查看"
                            } else {
                                "暂时无法获取额度，请稍后刷新"
                            };
                            col().child(hint(message, cx))
                        }
                        Some(info) => {
                            let show_group_name = info.groups.len() > 1;
                            col()
                                .gap_2()
                                .children(info.groups.iter().enumerate().map(|(gi, group)| {
                                    col()
                                        .gap_1p5()
                                        .when(show_group_name, |g| {
                                            g.child(
                                                div()
                                                    .text_xs()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(surfaces.soft)
                                                    .child(group.name.clone()),
                                            )
                                        })
                                        .children(group.windows.iter().enumerate().map(
                                            |(wi, quota)| {
                                                let percent = format_quota_percent(quota.remaining);
                                                let color =
                                                    quota_color(quota.remaining, &surfaces, cx);
                                                let value_color = if quota.remaining <= 20. {
                                                    color
                                                } else {
                                                    cx.theme().foreground
                                                };
                                                col()
                                                    .gap_1()
                                                    .child(
                                                        row()
                                                            .justify_between()
                                                            .gap_2()
                                                            .text_xs()
                                                            .child(
                                                                div()
                                                                    .text_color(surfaces.sub)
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
                                                                            let local = time
                                                                                .with_timezone(
                                                                                    &chrono::Local,
                                                                                );
                                                                            let formatted = local
                                                                                .format("%m/%d %H:%M")
                                                                                .to_string();
                                                                            let tip = format!(
                                                                                "将于 {formatted} 自动重置"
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
                                                                                    .child(formatted),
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
                                        let card_busy = card.checking || card.action.is_some();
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
                        }
                    })
            }))
        };

        col()
            .w_full()
            .p_3()
            .gap_2p5()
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
                            ),
                    )
                    .child(
                        row()
                            .gap_1()
                            .child(
                                Button::new("quota-hover-refresh")
                                    .ghost()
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
                                    .xsmall()
                                    .rounded(px(7.))
                                    .label("管理")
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
                    .max_h(px(360.))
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
                card.status = Some(status);
                card.checked_at = Some(std::time::Instant::now());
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
                let menu = if signed_in != Some(false) {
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
            .when(agent.supports_quota() && status.is_none() && card.checking, |card| {
                card.child(usage_placeholder(agent, cx))
            })
            .when_some(
                status.filter(|info| agent.supports_quota() && info.signed_in == Some(true)),
                |card, info| card.child(provider_usage(agent, info, disabled, cx)),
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
                    },
                    error,
                    cx,
                )),
            })
    }
}
