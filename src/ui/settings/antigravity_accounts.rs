use super::*;
use crate::antigravity_accounts::{self, AccountPool, AntigravityAccount};
use crate::providers::{self, Status};
use gpui::component::spinner::Spinner;
use std::time::Instant;
use yi_session::{
    i18n::{is_zh, t},
    tf,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AntigravityAccountOp {
    Adding,
    Switching(Uuid),
}

impl AntigravityAccountOp {
    fn label(self) -> &'static str {
        match self {
            Self::Adding => t(
                "Waiting for browser sign-in to complete…",
                "等待新账号完成浏览器登录…",
            ),
            Self::Switching(_) => t(
                "Switching Antigravity account…",
                "正在切换 Antigravity 账号…",
            ),
        }
    }
}

#[derive(Default)]
pub(super) struct AntigravityAccountsState {
    pub(super) pool: AccountPool,
    pub(super) loaded: bool,
    pub(super) busy: Option<AntigravityAccountOp>,
    pub(super) feedback: Option<Result<String, String>>,
}

impl AntigravityAccountsState {
    pub(super) fn load_from(dir: &Path) -> Self {
        match AccountPool::load(dir) {
            Ok(pool) => Self {
                pool,
                loaded: true,
                ..Self::default()
            },
            Err(error) => Self {
                loaded: true,
                feedback: Some(Err(tf!(
                    "Failed to load account list · {error:#}",
                    "读取账号列表失败 · {error:#}"
                ))),
                ..Self::default()
            },
        }
    }

    pub(super) fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    pub(super) fn count(&self) -> usize {
        self.pool.accounts.len()
    }
}

fn format_account_quota_summary(
    account: &AntigravityAccount,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<(String, f32)> {
    let mut parts = Vec::new();
    for group in &account.groups {
        let short_group = if group.name.to_ascii_lowercase().contains("gemini") {
            "Gemini"
        } else if group.name.to_ascii_lowercase().contains("claude")
            || group.name.to_ascii_lowercase().contains("gpt")
        {
            "Claude/GPT"
        } else {
            group.name.as_str()
        };
        let mut window_labels = Vec::new();
        let mut group_min: Option<f32> = None;
        for window in &group.windows {
            let remaining = if window.resets_at.is_some_and(|t| t <= now) {
                100.
            } else {
                window.remaining.clamp(0., 100.)
            };
            group_min = Some(group_min.map_or(remaining, |prev| prev.min(remaining)));
            let short_win = match window.label.as_str() {
                "5 小时" | "5 hours" | "5h" => "5h",
                "每周" | "Weekly" | "weekly" => t("wk", "周"),
                other => other,
            };
            let pct = if remaining > 0. && remaining < 1. {
                "<1%".to_owned()
            } else {
                format!("{remaining:.0}%")
            };
            window_labels.push(format!("{short_win} {pct}"));
        }
        if let Some(min_val) = group_min {
            parts.push((
                format!("{short_group} {}", window_labels.join(" · ")),
                min_val,
            ));
        }
    }
    parts
}

impl Workspace {
    pub(super) fn reload_antigravity_accounts(&mut self) {
        if self.settings.antigravity_accounts.is_busy() {
            return;
        }
        match AccountPool::load(&self.ui_state_dir) {
            Ok(pool) => {
                self.settings.antigravity_accounts.pool = pool;
                self.settings.antigravity_accounts.loaded = true;
            }
            Err(error) => {
                self.settings.antigravity_accounts.feedback = Some(Err(tf!(
                    "Failed to load account list · {error:#}",
                    "读取账号列表失败 · {error:#}"
                )));
                self.settings.antigravity_accounts.loaded = true;
            }
        }
    }

    pub(super) fn sync_antigravity_account_from_status(
        &mut self,
        status: &Status,
        cx: &mut Context<Self>,
    ) {
        if cfg!(test) || self.settings.antigravity_accounts.is_busy() {
            return;
        }
        let should_sync = match status.signed_in {
            Some(true) => antigravity_accounts::status_email(status).is_some(),
            Some(false) => self.settings.antigravity_accounts.pool.active_id.is_some(),
            None => false,
        };
        if !should_sync {
            return;
        }
        let dir = self.ui_state_dir.clone();
        let status_clone = status.clone();
        let task = cx
            .background_executor()
            .spawn(async move { antigravity_accounts::sync_active_default(&dir, &status_clone) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.settings.antigravity_accounts.is_busy() {
                    return;
                }
                if let Ok(pool) = result {
                    s.settings.antigravity_accounts.pool = pool;
                    s.settings.antigravity_accounts.loaded = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn add_antigravity_account(&mut self, cx: &mut Context<Self>) {
        let card = &self.settings.provider_cards[Agent::AntigravityChat as usize];
        if card.checking || card.action.is_some() || self.settings.antigravity_accounts.is_busy() {
            return;
        }
        if self
            .chats
            .provider_busy(&self.view.library, Agent::AntigravityChat)
        {
            self.settings.antigravity_accounts.feedback = Some(Err(t(
                "An Antigravity session is currently running. Please wait for the current turn to finish before adding an account.",
                "有 Antigravity 会话正在运行，请等待本轮结束后再添加账号。",
            )
            .into()));
            cx.notify();
            return;
        }
        self.chats
            .release_provider(&self.view.library, Agent::AntigravityChat);
        let current_status = self.settings.provider_cards[Agent::AntigravityChat as usize]
            .status
            .clone();
        let dir = self.ui_state_dir.clone();
        self.settings.antigravity_accounts.busy = Some(AntigravityAccountOp::Adding);
        self.settings.antigravity_accounts.feedback = None;
        cx.notify();

        let task = cx.background_executor().spawn(async move {
            antigravity_accounts::add_account_default(&dir, current_status.as_ref())
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.settings.antigravity_accounts.busy = None;
                match result {
                    Ok(outcome) => {
                        s.settings.antigravity_accounts.pool = outcome.pool;
                        s.settings.antigravity_accounts.loaded = true;
                        let msg = if outcome.updated_existing {
                            tf!(
                                "Updated and switched to account {}",
                                "已更新并切换至账号 {}",
                                outcome.email
                            )
                        } else {
                            tf!(
                                "Added and switched to account {}",
                                "已添加并切换至账号 {}",
                                outcome.email
                            )
                        };
                        s.settings.antigravity_accounts.feedback = Some(Ok(msg.clone()));
                        s.apply_antigravity_account_status(outcome.status, cx);
                        s.push_notice(
                            notices::NoticeLevel::Success,
                            format!("Antigravity · {msg}"),
                            cx,
                        );
                    }
                    Err(error) => {
                        let msg = tf!(
                            "Failed to add account · {error:#}",
                            "添加账号失败 · {error:#}"
                        );
                        s.settings.antigravity_accounts.feedback = Some(Err(msg.clone()));
                        s.push_notice(
                            notices::NoticeLevel::Error,
                            format!("Antigravity · {msg}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn switch_antigravity_account(&mut self, account_id: Uuid, cx: &mut Context<Self>) {
        let card = &self.settings.provider_cards[Agent::AntigravityChat as usize];
        if card.checking || card.action.is_some() || self.settings.antigravity_accounts.is_busy() {
            return;
        }
        if self
            .chats
            .provider_busy(&self.view.library, Agent::AntigravityChat)
        {
            let msg = t(
                "An Antigravity session is currently running. Please wait for the current turn to finish before switching accounts.",
                "有 Antigravity 会话正在运行，请等待本轮结束后再切换账号。",
            )
            .to_owned();
            self.settings.antigravity_accounts.feedback = Some(Err(msg.clone()));
            self.push_notice(notices::NoticeLevel::Warning, msg, cx);
            cx.notify();
            return;
        }
        self.chats
            .release_provider(&self.view.library, Agent::AntigravityChat);
        let current_email = card
            .status
            .as_ref()
            .and_then(antigravity_accounts::status_email)
            .map(str::to_owned);
        let dir = self.ui_state_dir.clone();
        self.settings.antigravity_accounts.busy = Some(AntigravityAccountOp::Switching(account_id));
        self.settings.antigravity_accounts.feedback = None;
        cx.notify();

        let task = cx.background_executor().spawn(async move {
            antigravity_accounts::switch_to_account_default(
                &dir,
                account_id,
                current_email.as_deref(),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                s.settings.antigravity_accounts.busy = None;
                match result {
                    Ok(outcome) => {
                        s.settings.antigravity_accounts.pool = outcome.pool;
                        s.settings.antigravity_accounts.loaded = true;
                        let msg = tf!("Switched to account {}", "已切换至账号 {}", outcome.email);
                        s.settings.antigravity_accounts.feedback = Some(Ok(msg.clone()));
                        s.apply_antigravity_account_status(outcome.status, cx);
                        s.push_notice(
                            notices::NoticeLevel::Success,
                            format!("Antigravity · {msg}"),
                            cx,
                        );
                    }
                    Err(error) => {
                        s.reload_antigravity_accounts();
                        let msg = tf!(
                            "Failed to switch account · {error:#}",
                            "切换账号失败 · {error:#}"
                        );
                        s.settings.antigravity_accounts.feedback = Some(Err(msg.clone()));
                        s.push_notice(
                            notices::NoticeLevel::Error,
                            format!("Antigravity · {msg}"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_antigravity_account_status(&mut self, status: Status, cx: &mut Context<Self>) {
        let agent = Agent::AntigravityChat;
        let cache_update = super::providers::apply_probe_status_public(
            &mut self.settings.provider_cards[agent as usize],
            agent,
            status.clone(),
            Some(providers::Action::Login),
            Instant::now(),
            chrono::Utc::now(),
        );
        self.apply_quota_cache_update_public(agent, cache_update, cx);
        if status.signed_in == Some(true) {
            self.chats.clear_auth_errors(&self.view.library, agent);
        }
    }

    fn confirm_remove_antigravity_account(
        &mut self,
        account_id: Uuid,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(email) = self
            .settings
            .antigravity_accounts
            .pool
            .find_by_id(account_id)
            .map(|acc| acc.email.clone())
        else {
            return;
        };
        let is_active = self.settings.antigravity_accounts.pool.active_id == Some(account_id);
        let detail = if is_active {
            tf!(
                "Remove {email} from the account list and delete the saved credential copy in the workbench (will not revoke your active AGY sign-in session).",
                "将从账号列表移除 {email} 并删除工作台保存的凭据副本（不会吊销当前正在使用的 AGY 登录态）。"
            )
        } else {
            tf!(
                "Remove {email} from the account list and delete the saved credential copy in the workbench. You can sign in again anytime.",
                "将从账号列表移除 {email} 并删除工作台保存的凭据副本，之后可随时重新登录添加。"
            )
        };
        let answer = w.prompt(
            PromptLevel::Warning,
            t("Remove Antigravity account?", "移除 Antigravity 账号？"),
            Some(&detail),
            &[t("Cancel", "取消"), t("Remove", "移除")],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update(cx, |s, cx| s.remove_antigravity_account(account_id, cx));
            }
        })
        .detach();
    }

    fn remove_antigravity_account(&mut self, account_id: Uuid, cx: &mut Context<Self>) {
        if self.settings.antigravity_accounts.is_busy() {
            return;
        }
        let dir = self.ui_state_dir.clone();
        let email = self
            .settings
            .antigravity_accounts
            .pool
            .find_by_id(account_id)
            .map(|acc| acc.email.clone())
            .unwrap_or_default();
        let task = cx
            .background_executor()
            .spawn(async move { antigravity_accounts::remove_account_default(&dir, account_id) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                match result {
                    Ok(pool) => {
                        s.settings.antigravity_accounts.pool = pool;
                        let msg = tf!("Removed account {email}", "已移除账号 {email}");
                        s.settings.antigravity_accounts.feedback = Some(Ok(msg.clone()));
                        s.push_notice(
                            notices::NoticeLevel::Success,
                            format!("Antigravity · {msg}"),
                            cx,
                        );
                    }
                    Err(error) => {
                        let msg = tf!(
                            "Failed to remove account · {error:#}",
                            "移除账号失败 · {error:#}"
                        );
                        s.settings.antigravity_accounts.feedback = Some(Err(msg));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn antigravity_accounts_card(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let state = &self.settings.antigravity_accounts;
        let pool = &state.pool;
        let card = &self.settings.provider_cards[Agent::AntigravityChat as usize];
        let busy = state.is_busy() || card.checking || card.action.is_some();
        let now = chrono::Utc::now();

        col()
            .w_full()
            .rounded(px(16.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .p_5()
            .gap_3p5()
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        col()
                            .flex_1()
                            .min_w(px(200.))
                            .gap_0p5()
                            .child(
                                row()
                                    .items_center()
                                    .gap_2()
                                    .child(heading(t("Multi-Account Switching", "多账号切换")).text_base())
                                    .when(!pool.accounts.is_empty(), |r| {
                                        let count_label = if is_zh() {
                                            format!("{} 个账号", pool.accounts.len())
                                        } else if pool.accounts.len() == 1 {
                                            "1 account".to_owned()
                                        } else {
                                            format!("{} accounts", pool.accounts.len())
                                        };
                                        r.child(
                                            div()
                                                .text_xs()
                                                .text_color(surfaces.soft)
                                                .bg(surfaces.over)
                                                .rounded(px(6.))
                                                .px_2()
                                                .py_0p5()
                                                .child(count_label),
                                        )
                                    }),
                            )
                            .child(
                                hint(
                                    t(
                                        "Store multiple isolated sign-in sessions and switch on demand",
                                        "隔离保存多个登录态，按需切换",
                                    ),
                                    cx,
                                )
                                .text_xs(),
                            ),
                    )
                    .child(
                        Button::new("agy-add-account")
                            .small()
                            .primary()
                            .rounded(px(8.))
                            .icon(gpui::assets::IconName::Plus)
                            .label(t("Add Account", "添加账号"))
                            .loading(state.busy == Some(AntigravityAccountOp::Adding))
                            .disabled(busy)
                            .tooltip(t(
                                "Keep the current account and sign in to a new Google account in the browser",
                                "保留当前账号并在浏览器中登录新的 Google 账号",
                            ))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.add_antigravity_account(cx);
                            })),
                    ),
            )
            .when_some(state.busy, |body, op| {
                body.child(
                    row()
                        .items_center()
                        .gap_2()
                        .child(Spinner::new().xsmall().color(cx.theme().ring))
                        .child(div().text_xs().text_color(surfaces.sub).child(op.label())),
                )
            })
            .when_some(state.feedback.as_ref(), |body, result| match result {
                Ok(msg) => body.child(hint(msg.clone(), cx).text_xs()),
                Err(err) => body.child(error_message("agy-accounts-error", err, cx)),
            })
            .child(if pool.accounts.is_empty() {
                col()
                    .w_full()
                    .px_3p5()
                    .py_3()
                    .rounded(px(10.))
                    .bg(surfaces.content)
                    .border_1()
                    .border_color(surfaces.line)
                    .child(
                        hint(
                            t(
                                "No saved accounts yet. Click Add Account in the top right.",
                                "暂无已保存账号，点击右上角添加",
                            ),
                            cx,
                        )
                        .text_xs(),
                    )
            } else {
                col()
                    .w_full()
                    .gap_2()
                    .children(pool.accounts.iter().enumerate().map(|(idx, acc)| {
                        let is_active = pool.active_id == Some(acc.id);
                        let is_switching_this =
                            state.busy == Some(AntigravityAccountOp::Switching(acc.id));
                        let acc_id = acc.id;
                        let quota_parts = format_account_quota_summary(acc, now);
                        let updated_hint = acc.quota_updated_at.map(|time| {
                            tf!(
                                "Last recorded {}",
                                "上次记录 {}",
                                super::providers::format_relative_updated_public(time, now)
                            )
                        });
                        row()
                            .w_full()
                            .justify_between()
                            .items_center()
                            .gap_3()
                            .px_3p5()
                            .py_2p5()
                            .rounded(px(11.))
                            .border_1()
                            .border_color(if is_active {
                                surfaces.accent_edge
                            } else {
                                surfaces.line
                            })
                            .bg(if is_active {
                                surfaces.tint
                            } else {
                                surfaces.content
                            })
                            .child(
                                col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        row()
                                            .items_center()
                                            .gap_2()
                                            .flex_wrap()
                                            .child(
                                                div()
                                                    .size(px(7.))
                                                    .rounded_full()
                                                    .flex_shrink_0()
                                                    .bg(if acc.last_error.is_some() {
                                                        surfaces.negative
                                                    } else if is_active {
                                                        cx.theme().success
                                                    } else {
                                                        surfaces.soft
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(if is_active {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .text_color(cx.theme().foreground)
                                                    .truncate()
                                                    .child(acc.email.clone()),
                                            )
                                            .when(is_active, |r| {
                                                r.child(
                                                    div()
                                                        .text_size(px(10.))
                                                        .font_weight(FontWeight::MEDIUM)
                                                        .text_color(cx.theme().ring)
                                                        .bg(surfaces.card)
                                                        .border_1()
                                                        .border_color(surfaces.accent_edge)
                                                        .rounded(px(5.))
                                                        .px_1p5()
                                                        .py(px(1.))
                                                        .child(t("Active", "当前使用")),
                                                )
                                            }),
                                    )
                                    .when_some(acc.last_error.as_ref(), |c, err| {
                                        c.child(
                                            div()
                                                .text_xs()
                                                .text_color(surfaces.negative)
                                                .child(err.clone()),
                                        )
                                    })
                                    .when(acc.last_error.is_none(), |c| {
                                        if quota_parts.is_empty() {
                                            c.child(
                                                hint(
                                                    t(
                                                        "Switch to this account to show live quota automatically",
                                                        "切换至该账号后将自动显示实时额度",
                                                    ),
                                                    cx,
                                                )
                                                .text_xs(),
                                            )
                                        } else {
                                            c.child(
                                                row()
                                                    .items_center()
                                                    .gap_1p5()
                                                    .flex_wrap()
                                                    .children(quota_parts.into_iter().map(
                                                        |(label, min_val)| {
                                                            let color = if min_val <= 10. {
                                                                surfaces.negative
                                                            } else if min_val <= 20. {
                                                                surfaces.warning
                                                            } else {
                                                                surfaces.sub
                                                            };
                                                            div()
                                                                .text_xs()
                                                                .text_color(color)
                                                                .bg(surfaces.over)
                                                                .rounded(px(5.))
                                                                .px_1p5()
                                                                .py(px(1.))
                                                                .child(label)
                                                        },
                                                    ))
                                                    .when_some(updated_hint, |r, text| {
                                                        r.child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(surfaces.mut_fg)
                                                                .child(text),
                                                        )
                                                    }),
                                            )
                                        }
                                    }),
                            )
                            .child(
                                row()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .when(!is_active, |r| {
                                        r.child(
                                            Button::new(("agy-acc-switch", idx))
                                                .xsmall()
                                                .outline()
                                                .rounded(px(7.))
                                                .label(t("Switch", "切换"))
                                                .loading(is_switching_this)
                                                .disabled(busy)
                                                .on_click(cx.listener(move |s, _, _, cx| {
                                                    s.switch_antigravity_account(acc_id, cx);
                                                })),
                                        )
                                    })
                                    .child(
                                        Button::new(("agy-acc-remove", idx))
                                            .ghost()
                                            .xsmall()
                                            .size(px(26.))
                                            .rounded(px(7.))
                                            .icon(gpui::assets::IconName::Trash)
                                            .disabled(busy)
                                            .tooltip(t("Remove from account list", "从账号列表移除"))
                                            .accessibility_label(tf!(
                                                "Remove {}",
                                                "移除 {}",
                                                acc.email
                                            ))
                                            .on_click(cx.listener(move |s, _, w, cx| {
                                                s.confirm_remove_antigravity_account(acc_id, w, cx);
                                            })),
                                    ),
                            )
                    }))
            })
    }

    pub(super) fn quota_popover_agy_switcher(
        &self,
        weak: gpui::WeakEntity<Workspace>,
        subtitle: Option<&str>,
        surfaces: &Surfaces,
    ) -> Option<Div> {
        let state = &self.settings.antigravity_accounts;
        if state.pool.accounts.len() < 2 {
            return None;
        }
        let card = &self.settings.provider_cards[Agent::AntigravityChat as usize];
        let busy = state.is_busy() || card.checking || card.action.is_some();
        let active_id = state.pool.active_id;
        let active_email = active_id
            .and_then(|id| state.pool.accounts.iter().find(|acc| acc.id == id))
            .map(|acc| acc.email.clone())
            .or_else(|| subtitle.map(str::to_owned))
            .unwrap_or_else(|| t("Switch Account", "切换账号").to_owned());
        let accounts: Vec<(Uuid, String)> = state
            .pool
            .accounts
            .iter()
            .map(|acc| (acc.id, acc.email.clone()))
            .collect();
        let count = accounts.len();
        let display_label = if state.is_busy() {
            t("Switching…", "切换中…").to_owned()
        } else {
            active_email.clone()
        };
        let tip = if state.is_busy() {
            t(
                "Switching Antigravity account…",
                "正在切换 Antigravity 账号…",
            )
            .to_owned()
        } else {
            tf!(
                "{active_email} · {count} saved accounts · Click to switch",
                "{active_email} · 已保存 {count} 个账号 · 点击切换"
            )
        };

        Some(
            div().min_w_0().flex_shrink_1().child(
                Button::new("popover-agy-pick-account")
                    .xsmall()
                    .outline()
                    .h(px(22.))
                    .px_1p5()
                    .max_w(px(184.))
                    .rounded(px(6.))
                    .dropdown_caret(true)
                    .disabled(busy)
                    .tooltip(tip)
                    .accessibility_label(tf!(
                        "Switch Antigravity account ({count} saved)",
                        "切换 Antigravity 账号（已保存 {count} 个）"
                    ))
                    .child(
                        row()
                            .min_w_0()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(surfaces.sub)
                                    .child(display_label),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(surfaces.on)
                                    .text_size(px(10.))
                                    .text_color(surfaces.mut_fg)
                                    .child(count.to_string()),
                            ),
                    )
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                        for (id, email) in &accounts {
                            let id = *id;
                            let weak = weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(email.clone())
                                    .checked(active_id == Some(id))
                                    .on_click(move |_, _, cx| {
                                        if active_id != Some(id) {
                                            let _ = weak.update(cx, |s, cx| {
                                                s.switch_antigravity_account(id, cx);
                                            });
                                        }
                                    }),
                            );
                        }
                        menu
                    }),
            ),
        )
    }
}
