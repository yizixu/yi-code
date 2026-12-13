use super::*;
use crate::providers::{self, Action, Installation, Status};

#[derive(Clone, Copy, Deserialize, Serialize)]
pub(super) struct ProviderPreferences {
    codex: bool,
    antigravity: bool,
}

impl Default for ProviderPreferences {
    fn default() -> Self {
        Self {
            codex: true,
            antigravity: true,
        }
    }
}

#[derive(Default)]
pub(super) struct ProviderCard {
    status: Option<Status>,
    checking: bool,
    action: Option<Action>,
    feedback: Option<Result<String, String>>,
}

impl Settings {
    pub(in crate::ui) fn provider_enabled(&self, agent: Agent) -> bool {
        match agent {
            Agent::CodexChat => self.providers.codex,
            Agent::AntigravityChat => self.providers.antigravity,
        }
    }

    pub(in crate::ui) fn can_use_provider(&self, agent: Agent) -> bool {
        self.provider_enabled(agent) && self.provider_cards[agent as usize].action.is_none()
    }

    pub(in crate::ui) fn can_probe_provider(&self, agent: Agent) -> bool {
        self.can_use_provider(agent)
            && self.provider_cards[agent as usize]
                .status
                .is_none_or(|status| status.installation != Installation::Missing)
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
                    "installation": card.status.map(|status| match status.installation { Installation::Missing => "missing", Installation::Managed => "managed", Installation::External => "external" }),
                    "signed_in": card.status.and_then(|status| status.signed_in),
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

    pub(super) fn refresh_providers(&mut self, cx: &mut Context<Self>) {
        for agent in Agent::ALL {
            self.run_provider_action(agent, None, cx);
        }
    }

    fn toggle_provider(&mut self, agent: Agent, enabled: bool, cx: &mut Context<Self>) {
        let old = self.settings.providers;
        match agent {
            Agent::CodexChat => self.settings.providers.codex = enabled,
            Agent::AntigravityChat => self.settings.providers.antigravity = enabled,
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

    fn request_provider_action(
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
                card.status = Some(status);
                card.checking = false;
                card.action = None;
                if let Some((action, result)) = action.zip(result) {
                    card.feedback = Some(
                        result
                            .and_then(|()| {
                                let confirmed = match action {
                                    Action::Install => status.installation != Installation::Missing,
                                    Action::Uninstall => {
                                        status.installation == Installation::Missing
                                    }
                                    Action::Login => status.signed_in == Some(true),
                                    Action::Logout => status.signed_in == Some(false),
                                };
                                anyhow::ensure!(confirmed, "CLI 返回后未能确认状态已更新");
                                Ok(format!("{}完成", action.label()))
                            })
                            .map_err(|error| format!("{}失败 · {error:#}", action.label())),
                    );
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn provider_options(&self, cx: &Context<Self>) -> Div {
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
                        .label("刷新状态")
                        .on_click(cx.listener(|s, _, _, cx| s.refresh_providers(cx))),
                ),
            )
            .children(Agent::ALL.map(|agent| self.provider_card(agent, cx)))
            .when_some(self.settings.error.as_ref(), |d, err| {
                d.child(error_message("settings-error", err, cx))
            })
    }

    fn provider_card(&self, agent: Agent, cx: &Context<Self>) -> Div {
        let card = &self.settings.provider_cards[agent as usize];
        let installation = card.status.map(|status| status.installation);
        let signed_in = card.status.and_then(|status| status.signed_in);
        let status = match installation {
            None => "正在检测 CLI…",
            Some(Installation::Missing) => "未检测到可用 CLI",
            Some(_) => match signed_in {
                Some(true) => "已安装 · 已登录",
                Some(false) => "已安装 · 未登录",
                None => "已安装 · 登录状态未知",
            },
        };
        let disabled = card.checking || card.action.is_some();
        let button = |action: Action| {
            Button::new((agent.name(), action as usize))
                .small()
                .outline()
                .h(px(30.))
                .label(action.label())
                .accessibility_label(format!("{} {}", action.label(), agent.name()))
                .disabled(disabled)
                .on_click(
                    cx.listener(move |s, _, w, cx| s.request_provider_action(agent, action, w, cx)),
                )
        };
        col()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(Surfaces::new(cx).card)
            .p_4()
            .gap_3()
            .child(
                row()
                    .gap_3()
                    .child(agent_icon(agent, cx).with_size(px(20.)))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(heading(agent.name()).text_sm())
                            .child(hint(status, cx).text_sm()),
                    )
                    .child(
                        Switch::new(("enable-provider", agent as usize))
                            .accessibility_label(format!("启用 {}", agent.name()))
                            .checked(self.settings.provider_enabled(agent))
                            .on_click(cx.listener(move |s, on: &bool, _, cx| {
                                s.toggle_provider(agent, *on, cx)
                            })),
                    ),
            )
            .when_some(installation, |d, installation| {
                d.child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .when(installation == Installation::Missing, |r| {
                            r.child(button(Action::Install))
                        })
                        .when(installation == Installation::Managed, |r| {
                            r.child(button(Action::Uninstall))
                        })
                        .when(installation == Installation::External, |r| {
                            r.child(
                                Button::new("manage-external-codex")
                                    .small()
                                    .outline()
                                    .h(px(30.))
                                    .label("系统卸载")
                                    .tooltip("在 Windows 已安装的应用中管理独立安装的 Codex")
                                    .disabled(disabled)
                                    .on_click(|_, _, cx| cx.open_url("ms-settings:appsfeatures")),
                            )
                        })
                        .when(installation != Installation::Missing, |r| {
                            r.when(signed_in != Some(true), |r| r.child(button(Action::Login)))
                                .when(signed_in != Some(false), |r| {
                                    r.child(button(Action::Logout))
                                })
                        }),
                )
            })
            .when_some(card.action, |d, action| {
                d.child(hint(
                    if action == Action::Login {
                        "请在供应商打开的浏览器中完成登录。".into()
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
                    },
                    error,
                    cx,
                )),
            })
    }
}
