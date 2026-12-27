use super::*;
use crate::pi_models::{
    self, FetchedModel, PiApiKind, PiCustomProvider, PiModelEntry, infer_reasoning_model,
};
use gpui::assets::IconName;
use gpui::component::checkbox::Checkbox;
use serde_json::Value;
use yi_session::{i18n::t, tf};

#[derive(Default)]
pub(super) struct PiRelaysState {
    pub(super) providers: Vec<PiCustomProvider>,
    pub(super) loaded: bool,
    pub(super) load_error: Option<String>,
    pub(super) notice: Option<String>,
    pub(super) editor: Option<PiRelayEditor>,
}

pub(super) struct PiRelayEditor {
    pub(super) original_name: Option<String>,
    pub(super) extra: BTreeMap<String, Value>,
    pub(super) name_input: Entity<InputState>,
    pub(super) base_url_input: Entity<InputState>,
    pub(super) api_key_input: Entity<InputState>,
    pub(super) manual_model_input: Entity<InputState>,
    pub(super) model_filter_input: Entity<InputState>,
    pub(super) api_kind: PiApiKind,
    pub(super) custom_api: Option<String>,
    pub(super) fetching: bool,
    pub(super) fetch_generation: u64,
    pub(super) fetch_error: Option<String>,
    pub(super) fetch_notice: Option<String>,
    pub(super) fetched_models: Vec<FetchedModel>,
    pub(super) selected_models: Vec<PiModelEntry>,
    pub(super) save_error: Option<String>,
}

impl PiRelayEditor {
    fn effective_api(&self) -> &str {
        self.custom_api
            .as_deref()
            .unwrap_or_else(|| self.api_kind.as_str())
    }

    fn is_model_selected(&self, id: &str) -> bool {
        self.selected_models.iter().any(|model| model.id == id)
    }

    fn toggle_fetched_model(&mut self, fetched: &FetchedModel, checked: bool) {
        if checked {
            if !self.is_model_selected(&fetched.id) {
                self.selected_models.push(PiModelEntry {
                    id: fetched.id.clone(),
                    name: fetched.name.clone(),
                    reasoning: fetched.reasoning,
                    extra: BTreeMap::new(),
                });
            }
        } else {
            self.selected_models.retain(|model| model.id != fetched.id);
        }
        self.save_error = None;
    }

    fn add_manual_models(&mut self, raw: &str) -> usize {
        let mut added = 0;
        for token in raw.split(|c: char| c == ',' || c == '\n' || c == ';' || c.is_whitespace()) {
            let id = token.trim();
            if id.is_empty() || self.is_model_selected(id) {
                continue;
            }
            self.selected_models
                .push(PiModelEntry::new(id, infer_reasoning_model(id)));
            added += 1;
        }
        if added > 0 {
            self.save_error = None;
        }
        added
    }

    fn remove_selected_model(&mut self, id: &str) {
        self.selected_models.retain(|model| model.id != id);
    }

    fn toggle_model_reasoning(&mut self, id: &str) {
        if let Some(model) = self.selected_models.iter_mut().find(|m| m.id == id) {
            model.reasoning = !model.reasoning;
        }
    }
}

fn masked_key_badge(provider: &PiCustomProvider) -> (&'static str, bool) {
    let summary = provider.api_key_summary();
    let configured = !provider.api_key.trim().is_empty();
    (summary, configured)
}

impl Workspace {
    pub(super) fn reload_pi_relays(&mut self) {
        match pi_models::load_providers_default() {
            Ok(providers) => {
                self.settings.pi_relays.providers = providers;
                self.settings.pi_relays.load_error = None;
            }
            Err(error) => {
                self.settings.pi_relays.load_error = Some(format!("{error:#}"));
            }
        }
        self.settings.pi_relays.loaded = true;
    }

    pub(super) fn open_pi_relay_editor(
        &mut self,
        existing: Option<&PiCustomProvider>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial_name = existing.map(|p| p.name.clone()).unwrap_or_default();
        let initial_url = existing.map(|p| p.base_url.clone()).unwrap_or_default();
        let initial_key = existing.map(|p| p.api_key.clone()).unwrap_or_default();
        let (api_kind, custom_api) = match existing.map(|p| p.api.as_str()) {
            Some(api) if !api.trim().is_empty() => match PiApiKind::from_str(api) {
                Some(kind) => (kind, None),
                None => (PiApiKind::OpenAiCompletions, Some(api.trim().to_owned())),
            },
            _ => (PiApiKind::OpenAiCompletions, None),
        };
        let selected_models = existing.map(|p| p.models.clone()).unwrap_or_default();
        let extra = existing.map(|p| p.extra.clone()).unwrap_or_default();
        let original_name = existing.map(|p| p.name.clone());

        let name_input = cx.new(|cx| {
            let mut input = InputState::new(w, cx)
                .placeholder(t("e.g. cpa, new-api, deepseek", "例如：cpa、new-api、deepseek"));
            if !initial_name.is_empty() {
                input.set_value(initial_name, w, cx);
            }
            input
        });
        let base_url_input = cx.new(|cx| {
            let mut input = InputState::new(w, cx).placeholder(t(
                "e.g. https://api.example.com/v1",
                "例如：https://api.example.com/v1",
            ));
            if !initial_url.is_empty() {
                input.set_value(initial_url, w, cx);
            }
            input
        });
        let api_key_input = cx.new(|cx| {
            let mut input = InputState::new(w, cx)
                .placeholder(t(
                    "sk-... or env var (e.g. $CPA_API_KEY)",
                    "sk-... 或环境变量名（如 $CPA_API_KEY）",
                ))
                .masked(true);
            if !initial_key.is_empty() {
                input.set_value(initial_key, w, cx);
            }
            input
        });
        let manual_model_input = cx.new(|cx| {
            InputState::new(w, cx).placeholder(t(
                "Enter model IDs (comma-separated, Enter to add)",
                "手动输入模型 ID（多个可用逗号分隔，回车添加）",
            ))
        });
        let model_filter_input = cx.new(|cx| {
            InputState::new(w, cx).placeholder(t(
                "Filter fetched models by keyword…",
                "按关键词筛选拉取到的模型…",
            ))
        });

        cx.subscribe_in(&model_filter_input, w, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();

        cx.subscribe_in(
            &manual_model_input,
            w,
            |workspace, input, event: &InputEvent, w, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let raw = input.read(cx).value().to_string();
                    if let Some(editor) = workspace.settings.pi_relays.editor.as_mut()
                        && editor.add_manual_models(&raw) > 0
                    {
                        input.update(cx, |state, cx| state.set_value("", w, cx));
                        cx.notify();
                    }
                }
            },
        )
        .detach();

        let focus_target = if original_name.is_none() {
            name_input.clone()
        } else {
            base_url_input.clone()
        };

        self.settings.pi_relays.notice = None;
        self.settings.pi_relays.editor = Some(PiRelayEditor {
            original_name,
            extra,
            name_input,
            base_url_input,
            api_key_input,
            manual_model_input,
            model_filter_input,
            api_kind,
            custom_api,
            fetching: false,
            fetch_generation: 0,
            fetch_error: None,
            fetch_notice: None,
            fetched_models: Vec::new(),
            selected_models,
            save_error: None,
        });
        focus_target.update(cx, |input, cx| input.focus(w, cx));
        cx.notify();
    }

    pub(super) fn close_pi_relay_editor(&mut self, cx: &mut Context<Self>) {
        self.settings.pi_relays.editor = None;
        cx.notify();
    }

    pub(super) fn add_manual_pi_relay_models(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self
            .settings
            .pi_relays
            .editor
            .as_ref()
            .map(|editor| editor.manual_model_input.clone())
        else {
            return;
        };
        let raw = input.read(cx).value().to_string();
        if let Some(editor) = self.settings.pi_relays.editor.as_mut()
            && editor.add_manual_models(&raw) > 0
        {
            input.update(cx, |state, cx| state.set_value("", w, cx));
            cx.notify();
        }
    }

    pub(super) fn fetch_pi_relay_models(&mut self, cx: &mut Context<Self>) {
        let (base_url, api, api_key, generation) = {
            let Some(editor) = self.settings.pi_relays.editor.as_mut() else {
                return;
            };
            let base_url = editor.base_url_input.read(cx).value().trim().to_owned();
            if base_url.is_empty() {
                editor.fetch_error = Some(
                    t(
                        "Enter a Base URL before fetching models",
                        "请先填写 Base URL 再拉取模型列表",
                    )
                    .to_owned(),
                );
                editor.fetch_notice = None;
                cx.notify();
                return;
            }
            let api = editor.effective_api().to_owned();
            let api_key = editor.api_key_input.read(cx).value().trim().to_owned();
            editor.fetching = true;
            editor.fetch_generation = editor.fetch_generation.wrapping_add(1);
            editor.fetch_error = None;
            editor.fetch_notice = None;
            (base_url, api, api_key, editor.fetch_generation)
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { pi_models::fetch_remote_models(&base_url, &api, &api_key) })
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(editor) = s.settings.pi_relays.editor.as_mut() else {
                    return;
                };
                if editor.fetch_generation != generation {
                    return;
                }
                editor.fetching = false;
                match result {
                    Ok(models) => {
                        let count = models.len();
                        editor.fetched_models = models;
                        editor.fetch_error = None;
                        editor.fetch_notice = Some(if count == 0 {
                            t(
                                "Server returned an empty list. You can add model IDs manually above.",
                                "服务端返回空列表，可直接在上方手动添加模型 ID。",
                            )
                            .to_owned()
                        } else {
                            tf!(
                                "Fetched {count} available models. Select the ones to enable below.",
                                "已拉取 {count} 个可用模型，请在下方勾选要启用的模型。"
                            )
                        });
                    }
                    Err(error) => {
                        editor.fetch_error = Some(format!("{error:#}"));
                        editor.fetch_notice = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn save_pi_relay(&mut self, cx: &mut Context<Self>) {
        let (original_name, provider) = {
            let Some(editor) = self.settings.pi_relays.editor.as_ref() else {
                return;
            };
            let name = editor.name_input.read(cx).value().trim().to_owned();
            let base_url = editor.base_url_input.read(cx).value().trim().to_owned();
            let api_key = editor.api_key_input.read(cx).value().trim().to_owned();
            let api = editor.effective_api().to_owned();
            let models = editor.selected_models.clone();
            let extra = editor.extra.clone();
            let original_name = editor.original_name.clone();

            if name.is_empty() {
                if let Some(ed) = self.settings.pi_relays.editor.as_mut() {
                    ed.save_error = Some(
                        t(
                            "Enter a relay name (e.g. cpa, new-api)",
                            "请填写中转站名称（例如：cpa、new-api）",
                        )
                        .to_owned(),
                    );
                }
                cx.notify();
                return;
            }
            if base_url.is_empty() {
                if let Some(ed) = self.settings.pi_relays.editor.as_mut() {
                    ed.save_error =
                        Some(t("Enter the relay Base URL", "请填写中转站 Base URL").to_owned());
                }
                cx.notify();
                return;
            }
            if models.is_empty() {
                if let Some(ed) = self.settings.pi_relays.editor.as_mut() {
                    ed.save_error = Some(
                        t(
                            "Select or add at least 1 model, otherwise Pi won't load this relay.",
                            "请至少勾选或手动添加 1 个模型，否则 Pi 不会加载此中转站。",
                        )
                        .to_owned(),
                    );
                }
                cx.notify();
                return;
            }
            let duplicate = self.settings.pi_relays.providers.iter().any(|existing| {
                existing.name == name && original_name.as_deref() != Some(existing.name.as_str())
            });
            if duplicate {
                if let Some(ed) = self.settings.pi_relays.editor.as_mut() {
                    ed.save_error = Some(tf!(
                        "A relay named \"{name}\" already exists. Choose a different name or edit the existing one.",
                        "已存在名为「{name}」的中转站，请更换名称或直接编辑原配置。"
                    ));
                }
                cx.notify();
                return;
            }

            (
                original_name,
                PiCustomProvider {
                    name,
                    base_url,
                    api_key,
                    api,
                    models,
                    extra,
                },
            )
        };

        let saved_name = provider.name.clone();
        let saved_count = provider.models.len();
        match pi_models::save_provider_default(original_name.as_deref(), provider) {
            Ok(providers) => {
                self.settings.pi_relays.providers = providers;
                self.settings.pi_relays.load_error = None;
                self.settings.pi_relays.editor = None;
                self.settings.pi_relays.notice = Some(tf!(
                    "Saved relay \"{saved_name}\" ({saved_count} models) to ~/.pi/agent/models.json.",
                    "已保存中转站「{saved_name}」（{saved_count} 个模型）并写入 ~/.pi/agent/models.json。"
                ));
                self.chats
                    .release_provider(&self.view.library, Agent::PiChat);
                self.run_provider_action(Agent::PiChat, None, cx);
            }
            Err(error) => {
                if let Some(editor) = self.settings.pi_relays.editor.as_mut() {
                    editor.save_error = Some(format!("{error:#}"));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn confirm_delete_pi_relay(
        &mut self,
        name: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answer = w.prompt(
            PromptLevel::Warning,
            &tf!("Delete relay \"{name}\"?", "删除中转站「{name}」？"),
            Some(t(
                "This removes the relay and its custom model configuration from ~/.pi/agent/models.json.",
                "这将从 ~/.pi/agent/models.json 中移除该中转站及其自定义模型配置。",
            )),
            &[t("Delete", "删除"), t("Cancel", "取消")],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |s, cx| {
                match pi_models::delete_provider_default(&name) {
                    Ok(providers) => {
                        s.settings.pi_relays.providers = providers;
                        s.settings.pi_relays.load_error = None;
                        if s.settings
                            .pi_relays
                            .editor
                            .as_ref()
                            .and_then(|ed| ed.original_name.as_deref())
                            == Some(name.as_str())
                        {
                            s.settings.pi_relays.editor = None;
                        }
                        s.settings.pi_relays.notice = Some(tf!(
                            "Deleted relay \"{name}\".",
                            "已删除中转站「{name}」。"
                        ));
                        s.chats.release_provider(&s.view.library, Agent::PiChat);
                        s.run_provider_action(Agent::PiChat, None, cx);
                    }
                    Err(error) => {
                        s.settings.pi_relays.load_error = Some(format!("{error:#}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn pi_relays_section(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::new(cx);
        let state = &self.settings.pi_relays;
        let path_display = pi_models::models_json_path()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| "~/.pi/agent/models.json".to_owned());
        let editing_new = state
            .editor
            .as_ref()
            .is_some_and(|ed| ed.original_name.is_none());

        col()
            .w_full()
            .rounded(px(16.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .p_5()
            .gap_4()
            .child(
                row()
                    .justify_between()
                    .items_start()
                    .gap_3()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                row()
                                    .gap_2()
                                    .items_center()
                                    .child(heading(t("Relays & Custom Models", "中转站与自定义模型")).text_base())
                                    .when(!state.providers.is_empty(), |r| {
                                        r.child(
                                            div()
                                                .text_xs()
                                                .text_color(surfaces.soft)
                                                .bg(surfaces.over)
                                                .rounded(px(6.))
                                                .px_2()
                                                .py_0p5()
                                                .child(tf!("{}", "{} 个", state.providers.len())),
                                        )
                                    }),
                            )
                            .child(
                                hint(
                                    t(
                                        "Compatible with OpenAI / Anthropic / Gemini, saved to ~/.pi/agent/models.json",
                                        "兼容 OpenAI / Anthropic / Gemini，写入 ~/.pi/agent/models.json",
                                    ),
                                    cx,
                                )
                                .text_xs(),
                            ),
                    )
                    .child(
                        row()
                            .gap_1p5()
                            .flex_shrink_0()
                            .child(
                                Button::new("pi-relays-reload")
                                    .ghost()
                                    .small()
                                    .rounded(px(8.))
                                    .icon(IconName::RefreshCw)
                                    .accessibility_label(t(
                                        "Reload models.json",
                                        "重新读取 models.json",
                                    ))
                                    .tooltip(tf!("Reload {path_display}", "重新读取 {path_display}"))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.reload_pi_relays();
                                        s.settings.pi_relays.notice = Some(
                                            t(
                                                "Reloaded ~/.pi/agent/models.json.",
                                                "已重新读取 ~/.pi/agent/models.json。",
                                            )
                                            .to_owned(),
                                        );
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Button::new("pi-relays-add")
                                    .primary()
                                    .small()
                                    .rounded(px(8.))
                                    .icon(IconName::Plus)
                                    .label(t("Add Relay", "添加中转站"))
                                    .disabled(editing_new)
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.open_pi_relay_editor(None, w, cx);
                                    })),
                            ),
                    ),
            )
            .when_some(state.load_error.as_ref(), |d, err| {
                d.child(error_message("pi-relays-load-error", err, cx))
            })
            .when_some(state.notice.as_ref(), |d, note| {
                d.child(
                    row()
                        .gap_2()
                        .items_center()
                        .rounded(px(10.))
                        .bg(surfaces.tint)
                        .border_1()
                        .border_color(surfaces.accent_edge)
                        .px_3()
                        .py_2()
                        .child(
                            Icon::new(IconName::CircleCheck)
                                .small()
                                .text_color(cx.theme().ring),
                        )
                        .child(div().flex_1().text_xs().child(note.clone())),
                )
            })
            .when_some(state.editor.as_ref(), |d, editor| {
                d.child(self.pi_relay_editor_panel(editor, &surfaces, cx))
            })
            .child(self.pi_relays_list(&surfaces, cx))
    }

    fn pi_relays_list(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let state = &self.settings.pi_relays;
        if state.providers.is_empty() {
            if state.editor.is_some() {
                return col();
            }
            return col()
                .w_full()
                .items_center()
                .justify_center()
                .rounded(px(12.))
                .border_1()
                .border_color(surfaces.line)
                .bg(surfaces.content)
                .px_5()
                .py_6()
                .gap_2()
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(t("No custom relays configured yet", "尚未配置任何自定义中转站")),
                )
                .child(
                    hint(
                        t(
                            "Add one to switch models directly in Pi sessions",
                            "添加后即可在 Pi 会话中直接切换模型",
                        ),
                        cx,
                    )
                    .text_xs(),
                )
                .child(
                    div().pt_1().child(
                        Button::new("pi-relays-add-empty")
                            .primary()
                            .small()
                            .rounded(px(8.))
                            .icon(IconName::Plus)
                            .label(t("Add First Relay", "添加第一个中转站"))
                            .on_click(cx.listener(|s, _, w, cx| {
                                s.open_pi_relay_editor(None, w, cx);
                            })),
                    ),
                );
        }

        let mono = self.settings.appearance.resolved_mono_font().to_owned();
        let editing_name = state
            .editor
            .as_ref()
            .and_then(|ed| ed.original_name.as_deref());

        col().gap_2p5().children(state.providers.iter().enumerate().map(|(index, provider)| {
            let is_editing = editing_name == Some(provider.name.as_str());
            let (key_label, key_ok) = masked_key_badge(provider);
            let protocol_label = PiApiKind::badge(&provider.api);
            let provider_for_edit = provider.clone();
            let name_for_delete = provider.name.clone();
            let base_url_tip = provider.base_url.clone();
            let model_count = provider.models.len();
            let visible_models = provider.models.iter().take(12);
            let hidden_count = model_count.saturating_sub(12);

            col()
                .w_full()
                .rounded(px(12.))
                .border_1()
                .border_color(if is_editing {
                    surfaces.accent_edge
                } else {
                    surfaces.line
                })
                .bg(if is_editing {
                    surfaces.tint
                } else {
                    surfaces.content
                })
                .px_4()
                .py_3()
                .gap_2()
                .child(
                    row()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            row()
                                .flex_1()
                                .min_w_0()
                                .gap_2()
                                .flex_wrap()
                                .items_center()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(provider.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(surfaces.soft)
                                        .bg(surfaces.over)
                                        .rounded(px(6.))
                                        .px_2()
                                        .py_0p5()
                                        .child(protocol_label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(if key_ok {
                                            surfaces.soft
                                        } else {
                                            cx.theme().warning
                                        })
                                        .bg(surfaces.over)
                                        .rounded(px(6.))
                                        .px_2()
                                        .py_0p5()
                                        .child(key_label),
                                ),
                        )
                        .child(
                            row()
                                .gap_1()
                                .flex_shrink_0()
                                .child(
                                    Button::new(("pi-relay-edit", index))
                                        .ghost()
                                        .small()
                                        .rounded(px(8.))
                                        .icon(IconName::Pencil)
                                        .label(if is_editing {
                                            t("Editing", "编辑中")
                                        } else {
                                            t("Edit", "编辑")
                                        })
                                        .disabled(is_editing)
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.open_pi_relay_editor(Some(&provider_for_edit), w, cx);
                                        })),
                                )
                                .child(
                                    Button::new(("pi-relay-delete", index))
                                        .ghost()
                                        .small()
                                        .rounded(px(8.))
                                        .icon(IconName::Trash)
                                        .accessibility_label(tf!(
                                            "Delete {}",
                                            "删除 {}",
                                            provider.name
                                        ))
                                        .tooltip(t("Delete this relay", "删除此中转站"))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.confirm_delete_pi_relay(
                                                name_for_delete.clone(),
                                                w,
                                                cx,
                                            );
                                        })),
                                ),
                        ),
                )
                .child(
                    row()
                        .gap_1p5()
                        .items_center()
                        .child(
                            Icon::new(IconName::Globe)
                                .xsmall()
                                .text_color(surfaces.soft)
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .id(("pi-relay-url", index))
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_family(mono.clone())
                                .text_xs()
                                .text_color(surfaces.soft)
                                .child(provider.base_url.clone())
                                .tooltip(move |window, cx| {
                                    Tooltip::new(base_url_tip.clone()).build(window, cx)
                                }),
                        ),
                )
                .child(if provider.models.is_empty() {
                    row()
                        .gap_2()
                        .items_center()
                        .rounded(px(8.))
                        .bg(cx.theme().warning.opacity(0.10))
                        .border_1()
                        .border_color(cx.theme().warning.opacity(0.32))
                        .px_2p5()
                        .py_1p5()
                        .child(
                            Icon::new(IconName::CircleAlert)
                                .xsmall()
                                .text_color(cx.theme().warning)
                                .flex_shrink_0(),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_xs()
                                .text_color(cx.theme().warning)
                                .child(t(
                                    "No models added yet (models is empty), so Pi won't load this relay. Click \"Edit\" to fetch or add models.",
                                    "尚未添加模型（models 为空），Pi 暂不会加载此中转站。请点击「编辑」拉取或添加模型。",
                                )),
                        )
                } else {
                    row()
                        .flex_wrap()
                        .gap_1p5()
                        .pt_0p5()
                        .children(visible_models.map(|model| {
                            row()
                                .gap_1()
                                .items_center()
                                .rounded(px(6.))
                                .bg(surfaces.over)
                                .px_2()
                                .py_0p5()
                                .child(
                                    div()
                                        .font_family(mono.clone())
                                        .text_xs()
                                        .child(model.id.clone()),
                                )
                                .when(model.reasoning, |chip| {
                                    chip.child(
                                        Icon::new(IconName::Brain)
                                            .xsmall()
                                            .text_color(cx.theme().ring),
                                    )
                                })
                        }))
                        .when(hidden_count > 0, |chips| {
                            chips.child(
                                div()
                                    .text_xs()
                                    .text_color(surfaces.soft)
                                    .bg(surfaces.over)
                                    .rounded(px(6.))
                                    .px_2()
                                    .py_0p5()
                                    .child(tf!("+{hidden_count} more", "+{hidden_count} 个模型")),
                            )
                        })
                })
        }))
    }

    fn pi_relay_editor_panel(
        &self,
        editor: &PiRelayEditor,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let mono = self.settings.appearance.resolved_mono_font().to_owned();
        let title = match editor.original_name.as_deref() {
            Some(name) => tf!("Edit Relay · {name}", "编辑中转站 · {name}"),
            None => t("Add Relay", "添加中转站").to_owned(),
        };
        let filter_query = editor
            .model_filter_input
            .read(cx)
            .value()
            .trim()
            .to_lowercase();
        let filtered_models: Vec<FetchedModel> = editor
            .fetched_models
            .iter()
            .filter(|model| {
                filter_query.is_empty()
                    || model.id.to_lowercase().contains(&filter_query)
                    || model
                        .name
                        .as_deref()
                        .is_some_and(|n| n.to_lowercase().contains(&filter_query))
            })
            .cloned()
            .collect();
        let filtered_for_select_all = filtered_models.clone();
        let filtered_for_clear = filtered_models.clone();

        col()
            .w_full()
            .rounded(px(14.))
            .border_1()
            .border_color(surfaces.accent_edge)
            .bg(surfaces.content)
            .p_4()
            .gap_3p5()
            .child(
                row()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        Button::new("pi-relay-editor-close")
                            .ghost()
                            .xsmall()
                            .rounded(px(6.))
                            .icon(IconName::X)
                            .accessibility_label(t("Close editor", "关闭编辑器"))
                            .on_click(cx.listener(|s, _, _, cx| s.close_pi_relay_editor(cx))),
                    ),
            )
            // Row 1: Name + Base URL
            .child(
                row()
                    .gap_3()
                    .items_start()
                    .child(
                        col()
                            .w(px(196.))
                            .flex_shrink_0()
                            .gap_1()
                            .child(field_label(t("Relay Name", "中转站名称")))
                            .child(
                                Input::new(&editor.name_input)
                                    .h(px(ACTION_HEIGHT))
                                    .aria_label(t("Relay Name", "中转站名称")),
                            ),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(field_label("Base URL"))
                            .child(
                                Input::new(&editor.base_url_input)
                                    .h(px(ACTION_HEIGHT))
                                    .aria_label("Base URL"),
                            ),
                    ),
            )
            // Row 2: Protocol selector
            .child(
                col()
                    .gap_1p5()
                    .child(
                        row()
                            .justify_between()
                            .items_center()
                            .child(field_label(t("API Protocol", "接口协议")))
                            .when_some(editor.custom_api.as_ref(), |r, custom| {
                                r.child(
                                    hint(
                                        tf!(
                                            "Keeping custom protocol: {custom}",
                                            "当前保留自定义协议：{custom}"
                                        ),
                                        cx,
                                    )
                                    .text_xs(),
                                )
                            }),
                    )
                    .child(
                        row()
                            .flex_wrap()
                            .gap_1p5()
                            .children(PiApiKind::ALL.into_iter().enumerate().map(|(i, kind)| {
                                let active =
                                    editor.custom_api.is_none() && editor.api_kind == kind;
                                Button::new(("pi-relay-api-kind", i))
                                    .small()
                                    .ghost()
                                    .rounded(px(8.))
                                    .border_1()
                                    .border_color(if active {
                                        surfaces.accent_edge
                                    } else {
                                        surfaces.line
                                    })
                                    .when(active, |b| {
                                        b.bg(surfaces.tint).font_weight(FontWeight::MEDIUM)
                                    })
                                    .label(kind.label())
                                    .tooltip(format!("api: {}", kind.as_str()))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if let Some(ed) = s.settings.pi_relays.editor.as_mut() {
                                            ed.api_kind = kind;
                                            ed.custom_api = None;
                                            cx.notify();
                                        }
                                    }))
                            })),
                    ),
            )
            // Row 3: API Key
            .child(
                col()
                    .gap_1()
                    .child(field_label("API Key"))
                    .child(
                        Input::new(&editor.api_key_input)
                            .h(px(ACTION_HEIGHT))
                            .mask_toggle()
                            .aria_label("API Key"),
                    )
                    .child(
                        hint(
                            t(
                                "Enter an API key directly or an env var name (e.g. $CPA_API_KEY / DEEPSEEK_API_KEY); written as-is to models.json.",
                                "支持直接填写 Key，或填写环境变量名（如 $CPA_API_KEY / DEEPSEEK_API_KEY），将原样写入 models.json。",
                            ),
                            cx,
                        )
                        .text_xs(),
                    ),
            )
            // Row 4: Model selection
            .child(
                col()
                    .gap_2p5()
                    .pt_1()
                    .border_t_1()
                    .border_color(surfaces.line)
                    .child(
                        row()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                row()
                                    .gap_2()
                                    .items_center()
                                    .child(field_label(t("Models", "模型配置")))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(surfaces.soft)
                                            .child(tf!(
                                                "{} selected",
                                                "已选 {} 个",
                                                editor.selected_models.len()
                                            )),
                                    ),
                            )
                            .child(
                                Button::new("pi-relay-fetch-models")
                                    .small()
                                    .outline()
                                    .rounded(px(8.))
                                    .icon(IconName::RefreshCw)
                                    .loading(editor.fetching)
                                    .disabled(editor.fetching)
                                    .label(if editor.fetching {
                                        t("Fetching…", "正在拉取…")
                                    } else {
                                        t("Fetch Models", "从接口拉取模型")
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.fetch_pi_relay_models(cx);
                                    })),
                            ),
                    )
                    .child(
                        row()
                            .gap_2()
                            .items_center()
                            .child(
                                div().flex_1().min_w_0().child(
                                    Input::new(&editor.manual_model_input)
                                        .h(px(32.))
                                        .aria_label(t("Add model IDs manually", "手动添加模型 ID")),
                                ),
                            )
                            .child(
                                Button::new("pi-relay-add-manual")
                                    .small()
                                    .h(px(32.))
                                    .outline()
                                    .rounded(px(8.))
                                    .icon(IconName::Plus)
                                    .label(t("Add", "添加"))
                                    .on_click(cx.listener(|s, _, w, cx| {
                                        s.add_manual_pi_relay_models(w, cx);
                                    })),
                            ),
                    )
                    .when_some(editor.fetch_error.as_ref(), |d, err| {
                        d.child(error_message("pi-relay-fetch-error", err, cx))
                    })
                    .when_some(editor.fetch_notice.as_ref(), |d, note| {
                        d.child(hint(note.clone(), cx).text_xs())
                    })
                    // Selected models list
                    .when(!editor.selected_models.is_empty(), |d| {
                        d.child(
                            col()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(surfaces.line)
                                .bg(surfaces.card)
                                .p_2p5()
                                .gap_1p5()
                                .child(
                                    row()
                                        .justify_between()
                                        .items_center()
                                        .px_1()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(surfaces.soft)
                                                .child(tf!(
                                                    "Enabled Models ({})",
                                                    "已启用模型（{}）",
                                                    editor.selected_models.len()
                                                )),
                                        )
                                        .child(
                                            Button::new("pi-relay-clear-selected")
                                                .ghost()
                                                .xsmall()
                                                .label(t("Clear", "清空"))
                                                .on_click(cx.listener(|s, _, _, cx| {
                                                    if let Some(ed) =
                                                        s.settings.pi_relays.editor.as_mut()
                                                    {
                                                        ed.selected_models.clear();
                                                        cx.notify();
                                                    }
                                                })),
                                        ),
                                )
                                .child(
                                    scroll_edges::VerticalScroll::new(
                                        col().id("pi-relay-selected-list").gap_1().pr_1().children(
                                            editor.selected_models.iter().enumerate().map(
                                                |(idx, model)| {
                                                    let id_for_reasoning = model.id.clone();
                                                    let id_for_remove = model.id.clone();
                                                    let reasoning = model.reasoning;
                                                    row()
                                                        .justify_between()
                                                        .items_center()
                                                        .gap_2()
                                                        .rounded(px(8.))
                                                        .bg(surfaces.content)
                                                        .px_2p5()
                                                        .py_1()
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .truncate()
                                                                .font_family(mono.clone())
                                                                .text_xs()
                                                                .child(model.id.clone()),
                                                        )
                                                        .child(
                                                            row()
                                                                .gap_1()
                                                                .flex_shrink_0()
                                                                .child(
                                                                    Button::new((
                                                                        "pi-relay-reasoning",
                                                                        idx,
                                                                    ))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .rounded(px(6.))
                                                                    .border_1()
                                                                    .border_color(if reasoning {
                                                                        surfaces.accent_edge
                                                                    } else {
                                                                        surfaces.line
                                                                    })
                                                                    .when(reasoning, |b| {
                                                                        b.bg(surfaces.tint)
                                                                    })
                                                                    .icon(
                                                                        Icon::new(IconName::Brain)
                                                                            .xsmall()
                                                                            .text_color(
                                                                                if reasoning {
                                                                                    cx.theme().ring
                                                                                } else {
                                                                                    surfaces.soft
                                                                                },
                                                                            ),
                                                                    )
                                                                    .label(t("Reasoning", "思考"))
                                                                    .tooltip(t(
                                                                        "Mark this model as supporting reasoning/thinking levels",
                                                                        "标记该模型支持思考/推理等级",
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |s, _, _, cx| {
                                                                            if let Some(ed) = s
                                                                                .settings
                                                                                .pi_relays
                                                                                .editor
                                                                                .as_mut()
                                                                            {
                                                                                ed.toggle_model_reasoning(
                                                                                    &id_for_reasoning,
                                                                                );
                                                                                cx.notify();
                                                                            }
                                                                        },
                                                                    )),
                                                                )
                                                                .child(
                                                                    Button::new((
                                                                        "pi-relay-remove-model",
                                                                        idx,
                                                                    ))
                                                                    .ghost()
                                                                    .xsmall()
                                                                    .rounded(px(6.))
                                                                    .icon(IconName::X)
                                                                    .accessibility_label(tf!(
                                                                        "Remove model {}",
                                                                        "移除模型 {}",
                                                                        model.id
                                                                    ))
                                                                    .on_click(cx.listener(
                                                                        move |s, _, _, cx| {
                                                                            if let Some(ed) = s
                                                                                .settings
                                                                                .pi_relays
                                                                                .editor
                                                                                .as_mut()
                                                                            {
                                                                                ed.remove_selected_model(
                                                                                    &id_for_remove,
                                                                                );
                                                                                cx.notify();
                                                                            }
                                                                        },
                                                                    )),
                                                                ),
                                                        )
                                                },
                                            ),
                                        ),
                                    )
                                    .max_h(px(164.))
                                    .scrollbar(),
                                ),
                        )
                    })
                    // Fetched remote models picker
                    .when(!editor.fetched_models.is_empty(), |d| {
                        let total = editor.fetched_models.len();
                        let shown = filtered_models.len();
                        let weak = cx.weak_entity();
                        d.child(
                            col()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(surfaces.line)
                                .bg(surfaces.card)
                                .p_2p5()
                                .gap_2()
                                .child(
                                    row()
                                        .justify_between()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .child(
                                                    Input::new(&editor.model_filter_input)
                                                        .small()
                                                        .aria_label(t(
                                                            "Filter fetched models",
                                                            "筛选拉取到的模型",
                                                        )),
                                                ),
                                        )
                                        .child(
                                            row()
                                                .gap_1()
                                                .flex_shrink_0()
                                                .child(
                                                    Button::new("pi-relay-select-all")
                                                        .ghost()
                                                        .xsmall()
                                                        .label(if filter_query.is_empty() {
                                                            tf!(
                                                                "Select All ({total})",
                                                                "全选 ({total})"
                                                            )
                                                        } else {
                                                            tf!(
                                                                "Select Shown ({shown})",
                                                                "全选当前 ({shown})"
                                                            )
                                                        })
                                                        .on_click(cx.listener(move |s, _, _, cx| {
                                                            if let Some(ed) = s
                                                                .settings
                                                                .pi_relays
                                                                .editor
                                                                .as_mut()
                                                            {
                                                                for model in
                                                                    &filtered_for_select_all
                                                                {
                                                                    ed.toggle_fetched_model(
                                                                        model, true,
                                                                    );
                                                                }
                                                                cx.notify();
                                                            }
                                                        })),
                                                )
                                                .child(
                                                    Button::new("pi-relay-deselect-all")
                                                        .ghost()
                                                        .xsmall()
                                                        .label(t("Deselect All", "取消勾选"))
                                                        .on_click(cx.listener(move |s, _, _, cx| {
                                                            if let Some(ed) = s
                                                                .settings
                                                                .pi_relays
                                                                .editor
                                                                .as_mut()
                                                            {
                                                                for model in &filtered_for_clear {
                                                                    ed.toggle_fetched_model(
                                                                        model, false,
                                                                    );
                                                                }
                                                                cx.notify();
                                                            }
                                                        })),
                                                ),
                                        ),
                                )
                                .child(if filtered_models.is_empty() {
                                    div().px_2().py_3().child(
                                        hint(
                                            t(
                                                "No models match the current keyword.",
                                                "没有匹配当前关键词的模型。",
                                            ),
                                            cx,
                                        )
                                        .text_xs(),
                                    )
                                } else {
                                    scroll_edges::VerticalScroll::new(
                                        col().id("pi-relay-fetched-list").gap_0p5().pr_2().children(
                                            filtered_models.into_iter().map(|model| {
                                                let checked = editor.is_model_selected(&model.id);
                                                let weak = weak.clone();
                                                let label = SharedString::from(model.id.clone());
                                                let model_for_toggle = model.clone();
                                                Checkbox::new((
                                                    ElementId::from("pi-fetched-model"),
                                                    label.clone(),
                                                ))
                                                .w_full()
                                                .flex_shrink_0()
                                                .py_1()
                                                .label(label)
                                                .checked(checked)
                                                .on_change(move |checked, _, cx| {
                                                    let _ = weak.update(cx, |s, cx| {
                                                        if let Some(ed) =
                                                            s.settings.pi_relays.editor.as_mut()
                                                        {
                                                            ed.toggle_fetched_model(
                                                                &model_for_toggle,
                                                                *checked,
                                                            );
                                                            cx.notify();
                                                        }
                                                    });
                                                })
                                            }),
                                        ),
                                    )
                                    .max_h(px(200.))
                                    .scrollbar()
                                    .into_any_element()
                                    .into_div()
                                }),
                        )
                    }),
            )
            .when_some(editor.save_error.as_ref(), |d, err| {
                d.child(error_message("pi-relay-save-error", err, cx))
            })
            // Footer
            .child(
                row()
                    .justify_end()
                    .gap_2()
                    .pt_1()
                    .child(
                        Button::new("pi-relay-cancel")
                            .small()
                            .rounded(px(8.))
                            .label(t("Cancel", "取消"))
                            .on_click(cx.listener(|s, _, _, cx| s.close_pi_relay_editor(cx))),
                    )
                    .child(
                        Button::new("pi-relay-save")
                            .primary()
                            .small()
                            .rounded(px(8.))
                            .icon(IconName::Check)
                            .label(t("Save & Apply", "保存并生效"))
                            .on_click(cx.listener(|s, _, _, cx| s.save_pi_relay(cx))),
                    ),
            )
    }
}

fn field_label(text: &str) -> Div {
    div()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .child(text.to_owned())
}

trait IntoDivExt: Sized {
    fn into_div(self) -> Div;
}

impl IntoDivExt for AnyElement {
    fn into_div(self) -> Div {
        div().child(self)
    }
}
