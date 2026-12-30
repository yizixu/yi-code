use super::*;
use gpui::{assets::IconName, component::text::TextView};
use yi_engine::{
    extensions::Extensions,
    skills::{self, Skill},
};

mod server;
use server::ServerEditor;

const MCP_EXAMPLE: &str = r#"{
  "mcpServers": {
    "playwright": {
      "command": "npx",
      "args": [
        "-y",
        "@playwright/mcp@latest"
      ]
    }
  }
}"#;

#[derive(Default)]
pub(super) struct ExtensionSettings {
    config: Extensions,
    skills: Vec<Skill>,
    list_scroll: ScrollHandle,
    editor: Option<Editor>,
    error: Option<String>,
}

enum Editor {
    Skill {
        name: Option<String>,
        original: String,
        files: Vec<String>,
        text: Entity<TextareaState>,
        preview: bool,
    },
    Server(ServerEditor),
    Import(Entity<TextareaState>),
}

fn textarea(
    value: String,
    placeholder: &'static str,
    w: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<TextareaState> {
    cx.new(|cx| {
        let mut input = TextareaState::new(w, cx).placeholder(placeholder);
        input.set_value(value, w, cx);
        input
    })
}

impl Workspace {
    fn back_to_extension_list(&mut self, cx: &mut Context<Self>) {
        self.settings.extensions.editor = None;
        self.settings.extensions.error = None;
        cx.notify();
    }

    pub(super) fn reload_extensions(&mut self) {
        let state = &mut self.settings.extensions;
        *state = ExtensionSettings::default();
        match Extensions::load(&self.ui_state_dir) {
            Ok(config) => state.config = config,
            Err(error) => state.error = Some(format!("{error:#}")),
        }
        if self.settings.page == Page::Skills {
            match skills::list(&self.ui_state_dir) {
                Ok(skills) => state.skills = skills,
                Err(error) => state.error = Some(format!("{error:#}")),
            }
        }
    }

    fn extension_result(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        match result {
            Ok(()) => self.reload_extensions(),
            Err(error) => self.settings.extensions.error = Some(format!("{error:#}")),
        }
        cx.notify();
    }

    fn open_skill(
        &mut self,
        name: Option<&str>,
        preview: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut files = Vec::new();
        let original = match name {
            Some(name) => match skills::document(&self.ui_state_dir, name) {
                Ok(doc) => {
                    files = doc.files;
                    doc.content
                }
                Err(error) => return self.extension_result(Err(error), cx),
            },
            None => t(
                "---\nname: my-skill\ndescription: Describe when to use this skill\n---\n\n",
                "---\nname: my-skill\ndescription: 描述何时使用此技能\n---\n\n",
            )
            .to_owned(),
        };
        let text = textarea(original.clone(), "SKILL.md", w, cx);
        self.settings.extensions.editor = Some(Editor::Skill {
            name: name.map(str::to_owned),
            original,
            files,
            text,
            preview,
        });
        self.settings.extensions.error = None;
        cx.notify();
    }

    fn save_extension(&self, cx: &App) -> Result<()> {
        let dir = &self.ui_state_dir;
        match &self.settings.extensions.editor {
            Some(Editor::Skill {
                name,
                original,
                text,
                ..
            }) => {
                let value = text.read(cx).value();
                match name {
                    Some(name) => skills::update(dir, name, original, &value),
                    None => skills::create(dir, &value).map(|_| ()),
                }
            }
            Some(Editor::Server(editor)) => {
                Extensions::update(dir, |config| editor.save(config, cx))
            }
            Some(Editor::Import(text)) => {
                Extensions::update(dir, |config| config.import_servers(&text.read(cx).value()))
            }
            None => Ok(()),
        }
    }

    fn import_skill(&self, folder: bool, w: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(
                if folder {
                    t("Import skill folder", "导入技能目录")
                } else {
                    t("Import Markdown skill", "导入 Markdown 技能")
                }
                .into(),
            ),
        });
        let dir = self.ui_state_dir.clone();
        cx.spawn_in(w, async move |this, cx| {
            let result = match paths.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    cx.background_executor()
                        .spawn(async move { skills::install(&dir, &paths[0]).map(|_| ()) })
                        .await
                }
                Ok(Err(error)) => Err(error),
                _ => return,
            };
            let _ = this.update(cx, |s, cx| s.extension_result(result, cx));
        })
        .detach();
    }

    fn export_skill(&self, name: String, w: &mut Window, cx: &mut Context<Self>) {
        let dir = self.ui_state_dir.clone();
        let save = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tf!("Export as folder {name}", "导出为 {name} 目录").into()),
        });
        cx.spawn_in(w, async move |this, cx| {
            let result = match save.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => {
                    let path = paths[0].join(&name);
                    cx.background_executor()
                        .spawn(async move { skills::export(&dir, &name, &path) })
                        .await
                }
                Ok(Err(error)) => Err(error),
                _ => return,
            };
            let _ = this.update(cx, |s, cx| match result {
                Ok(()) => s.push_notice(
                    notices::NoticeLevel::Success,
                    t("Skill exported", "技能已导出").to_owned(),
                    cx,
                ),
                Err(error) => s.extension_result(Err(error), cx),
            });
        })
        .detach();
    }

    fn remove_extension(&self, name: String, skill: bool, w: &mut Window, cx: &mut Context<Self>) {
        let title = if skill {
            tf!(
                "Remove skill “{name}” and all its files?",
                "卸载技能「{name}」并删除目录中的全部文件？"
            )
        } else {
            tf!("Delete MCP server “{name}”?", "删除 MCP 服务「{name}」？")
        };
        let answer = w.prompt(
            PromptLevel::Warning,
            &title,
            None,
            &[t("Delete", "删除"), t("Cancel", "取消")],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let _ = this.update(cx, |s, cx| {
                let dir = &s.ui_state_dir;
                let result = Extensions::update(dir, |config| {
                    if skill {
                        skills::remove(dir, &name)?;
                        config.disabled_skills.remove(&name);
                    } else {
                        config.mcp_servers.remove(&name);
                    }
                    Ok(())
                });
                s.extension_result(result, cx);
            });
        })
        .detach();
    }

    fn set_extension_enabled(
        &mut self,
        name: &str,
        skill: bool,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let dir = &self.ui_state_dir;
        let result = Extensions::update(dir, |config| {
            if skill {
                if enabled {
                    config.disabled_skills.remove(name);
                } else {
                    config.disabled_skills.insert(name.to_owned());
                }
            } else {
                config
                    .mcp_servers
                    .get_mut(name)
                    .context(t("Server missing", "服务已移除"))?
                    .enabled = enabled;
            }
            Ok(())
        });
        self.extension_result(result, cx);
    }

    pub(super) fn extension_options(&self, cx: &Context<Self>) -> Div {
        let state = &self.settings.extensions;
        let skill = self.settings.page == Page::Skills;
        let title = if skill {
            t("Skills", "技能")
        } else {
            t("MCP Servers", "MCP 服务")
        };
        let mut header = row()
            .flex_shrink_0()
            .justify_between()
            .gap_2()
            .flex_wrap()
            .child(heading(title));
        if state.editor.is_some() {
            header = header.child(
                Button::new("extension-back")
                    .small()
                    .icon(IconName::ArrowLeft)
                    .label(if skill {
                        t("Back to skills", "返回技能列表")
                    } else {
                        t("Back to MCP servers", "返回 MCP 服务列表")
                    })
                    .on_click(cx.listener(|s, _, _, cx| s.back_to_extension_list(cx))),
            );
        } else {
            let import = Button::new("extension-import")
                .small()
                .label(if skill {
                    t("Import Markdown", "导入 Markdown")
                } else {
                    t("Import JSON", "导入 JSON")
                })
                .on_click(cx.listener(move |s, _, w, cx| {
                    if skill {
                        s.import_skill(false, w, cx);
                        return;
                    }
                    let text = textarea(String::new(), MCP_EXAMPLE, w, cx);
                    s.settings.extensions.editor = Some(Editor::Import(text));
                    s.settings.extensions.error = None;
                    cx.notify();
                }));
            let add = Button::new("extension-add")
                .primary()
                .small()
                .icon(IconName::Plus)
                .label(if skill {
                    t("New Skill", "新建技能")
                } else {
                    t("Add Server", "添加服务")
                })
                .on_click(cx.listener(move |s, _, w, cx| {
                    if skill {
                        s.open_skill(None, false, w, cx);
                    } else {
                        s.open_server(None, w, cx);
                    }
                }));
            header = header.child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .when(skill, |bar| {
                        bar.child(
                            Button::new("skill-import-folder")
                                .small()
                                .label(t("Import folder", "导入目录"))
                                .on_click(cx.listener(|s, _, w, cx| s.import_skill(true, w, cx))),
                        )
                    })
                    .child(import)
                    .child(add),
            );
        }
        let mut page = col()
            .flex_1()
            .min_h_0()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .gap_4()
            .child(header)
            .when_some(state.error.as_ref(), |page, error| {
                page.child(error_message("extension-error", error, cx))
            });
        if let Some(editor) = &state.editor {
            return page.child(self.extension_editor(editor, cx));
        }
        let description = if skill {
            t(
                "Choose enabled skills in the chat or Bot extension picker. Use / in chat for a single turn.",
                "启用后可在会话或 Bot 的扩展中选择。在聊天框输入 / 可仅本轮使用。",
            )
        } else {
            t(
                "Choose enabled servers in the chat or Bot extension picker. HTTP requires Codex or an ACP agent with HTTP support.",
                "启用后可在会话或 Bot 的扩展中选择。HTTP 服务适用于 Codex 和声明支持 HTTP 的 ACP 智能体。",
            )
        };
        page = page.child(hint(description, cx));
        let mut items = col().gap_4().flex_shrink_0();
        let card = || {
            col()
                .px_4()
                .border_1()
                .rounded_lg()
                .border_color(cx.theme().border)
                .bg(Surfaces::new(cx).card)
        };
        if skill {
            let search = &self.settings.skill_search;
            let query = search.read(cx).value().trim().to_lowercase();
            page = page.child(
                Input::new(search)
                    .cleanable(true)
                    .aria_label(t("Search skills", "搜索技能")),
            );
            let mut found = false;
            for builtin in [false, true] {
                let mut list = card();
                let mut has_items = false;
                for item in state
                    .skills
                    .iter()
                    .filter(|s| skills::built_in(&s.name).is_some() == builtin)
                    .filter(|s| {
                        s.name.contains(&query) || s.description.to_lowercase().contains(&query)
                    })
                {
                    let enabled = !state.config.disabled_skills.contains(&item.name);
                    list = list.child(self.extension_row(
                        &item.name,
                        &item.description,
                        enabled,
                        builtin,
                        cx,
                    ));
                    has_items = true;
                }
                if has_items {
                    found = true;
                    items = items
                        .child(
                            heading(if builtin {
                                t("Built-in Skills", "内置技能")
                            } else {
                                t("My Skills", "我的技能")
                            })
                            .text_sm(),
                        )
                        .child(list);
                }
            }
            if !found && !query.is_empty() {
                items = items.child(hint(t("No matching skills", "没有匹配的技能"), cx));
            }
        } else {
            let mut list = card();
            for (name, server) in &state.config.mcp_servers {
                list = list.child(self.extension_row(
                    name,
                    server.transport.endpoint(),
                    server.enabled,
                    false,
                    cx,
                ));
            }
            if !state.config.mcp_servers.is_empty() {
                items = items.child(list);
            }
            items = items.child(card().child(option_row_with_hint(
                "yi-code",
                t(
                    "Workbench tools and skill discovery",
                    "工作台工具与技能发现",
                ),
                hint(t("Built-in", "内置"), cx),
                cx,
            )));
        }
        page.child(extension_scroll("extension-list", items).track_scroll(&state.list_scroll))
    }

    fn extension_row(
        &self,
        name: &str,
        description: &str,
        enabled: bool,
        builtin: bool,
        cx: &Context<Self>,
    ) -> Div {
        let skill = self.settings.page == Page::Skills;
        let edit = name.to_owned();
        let export = name.to_owned();
        let remove = name.to_owned();
        let toggle = name.to_owned();
        let (icon, action) = if builtin {
            (IconName::Eye, t("View", "查看"))
        } else {
            (IconName::Pencil, t("Edit", "编辑"))
        };
        settings_row(
            col()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(name.to_owned()),
                )
                .child(hint(description.to_owned(), cx)),
            row()
                .gap_2()
                .child(
                    Button::new(SharedString::from(format!("edit-{name}")))
                        .ghost()
                        .small()
                        .icon(icon)
                        .tooltip(action)
                        .accessibility_label(format!("{action} {name}"))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if skill {
                                s.open_skill(Some(&edit), builtin, w, cx);
                            } else {
                                s.open_server(Some(&edit), w, cx);
                            }
                        })),
                )
                .when(skill, |r| {
                    r.child(
                        Button::new(SharedString::from(format!("export-{name}")))
                            .small()
                            .ghost()
                            .icon(IconName::Download)
                            .tooltip(t("Export", "导出"))
                            .accessibility_label(tf!("Export {name}", "导出 {name}"))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.export_skill(export.clone(), w, cx)
                            })),
                    )
                })
                .when(!builtin, |r| {
                    r.child(
                        Button::new(SharedString::from(format!("delete-{name}")))
                            .small()
                            .ghost()
                            .icon(IconName::Trash)
                            .tooltip(t("Delete", "删除"))
                            .accessibility_label(tf!("Delete {name}", "删除 {name}"))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.remove_extension(remove.clone(), skill, w, cx)
                            })),
                    )
                })
                .child(
                    Switch::new(SharedString::from(format!("enable-{name}")))
                        .checked(enabled)
                        .color(cx.theme().ring)
                        .accessibility_label(tf!("Enable {name}", "启用 {name}"))
                        .on_change(cx.listener(move |s, enabled: &bool, _, cx| {
                            s.set_extension_enabled(&toggle, skill, *enabled, cx)
                        })),
                ),
        )
        .py_3()
    }

    fn extension_editor(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let mut card = col()
            .flex_1()
            .min_h_0()
            .gap_3()
            .p_4()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(Surfaces::new(cx).card);
        let mut form = col().gap_3().flex_grow_1().flex_shrink_0();
        let mut readonly = false;
        let mut status = None;
        match editor {
            Editor::Skill {
                name,
                text,
                preview,
                files,
                ..
            } => {
                readonly = name.as_deref().and_then(skills::built_in).is_some();
                card = card.child(
                    row()
                        .flex_shrink_0()
                        .justify_between()
                        .child(heading(name.clone().unwrap_or_else(|| "SKILL.md".into())).text_sm())
                        .when(!readonly, |bar| {
                            bar.child(
                                Button::new("skill-preview")
                                    .small()
                                    .label(if *preview {
                                        t("Edit", "编辑")
                                    } else {
                                        t("Preview", "预览")
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        if let Some(Editor::Skill { preview, .. }) =
                                            &mut s.settings.extensions.editor
                                        {
                                            *preview = !*preview;
                                            cx.notify();
                                        }
                                    })),
                            )
                        }),
                );
                if *preview {
                    form = form.child(
                        TextView::markdown("skill-content", text.read(cx).value().to_string())
                            .scrollable(false)
                            .selectable(true),
                    );
                } else {
                    let help = t(
                        "Use lowercase letters, digits and hyphens in the name. Saved names are fixed.",
                        "名称可用小写英文字母、数字和短横线，保存后名称固定。",
                    );
                    form = form.child(hint(help, cx)).child(
                        Textarea::new(text)
                            .aria_label("SKILL.md")
                            .flex_1()
                            .min_h(rems(12.)),
                    );
                }
                if !files.is_empty() {
                    form = form
                        .child(heading(t("Resources", "技能资源")).text_sm())
                        .child(hint(files.join("\n"), cx));
                }
            }
            Editor::Server(editor) => (form, status) = editor.form(form, cx),
            Editor::Import(text) => {
                let help = t(
                    "Paste JSON containing mcpServers. Use command for stdio or url and optional headers for HTTP.",
                    "粘贴包含 mcpServers 的 JSON。stdio 使用 command，HTTP 使用 url 和可选的 headers。",
                );
                form = form.child(hint(help, cx)).child(
                    Textarea::new(text)
                        .aria_label("mcpServers JSON")
                        .flex_1()
                        .min_h(rems(18.)),
                );
            }
        }
        let mut body = extension_scroll("extension-body", form);
        if let Editor::Server(editor) = editor {
            body = body.track_scroll(&editor.scroll);
        }
        card = card.child(body).children(status);
        if readonly {
            return card;
        }
        let mut actions = row().flex_shrink_0().gap_2().justify_end();
        if let Editor::Server(editor) = editor {
            actions = actions.child(editor.test_button(cx));
        }
        card.child(
            actions
                .child(
                    Button::new("extension-cancel")
                        .label(t("Cancel", "取消"))
                        .on_click(cx.listener(|s, _, _, cx| s.back_to_extension_list(cx))),
                )
                .child(
                    Button::new("extension-save")
                        .primary()
                        .label(if matches!(editor, Editor::Import(_)) {
                            t("Import", "导入")
                        } else {
                            t("Save", "保存")
                        })
                        .on_click(cx.listener(|s, _, _, cx| {
                            let result = s.save_extension(cx);
                            s.extension_result(result, cx);
                        })),
                ),
        )
    }
}

fn extension_scroll(id: &'static str, content: Div) -> scroll_edges::VerticalScroll {
    let gutter = px(14.);
    scroll_edges::VerticalScroll::new(col().id(id).pr(gutter).child(content))
        .mr(-gutter)
        .flex_1()
        .scrollbar()
}
