use super::*;
use crate::store::{Project, ProjectScript};
use gpui::{
    assets::IconName as Asset,
    component::popover::{Popover, PopoverState},
};
use terminal_pane::ScriptTerminalState;

pub(super) struct ScriptEditorState {
    pub name: Entity<InputState>,
    pub command: Entity<TextareaState>,
    pub description: Entity<InputState>,
}

impl ScriptEditorState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "e.g. Build Release, Run Tests, Start Server",
                "例如：编译 Release、运行测试、启动服务",
            ))
        });
        let command = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder(t(
                    "e.g. cargo build --release --locked",
                    "例如：cargo build --release --locked",
                ))
                .auto_grow(3, 10)
        });
        let description = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Brief description of this script (optional)",
                "简短说明脚本用途（可选）",
            ))
        });
        Self {
            name,
            command,
            description,
        }
    }
}

impl Workspace {
    pub(super) fn begin_script_editor(
        &mut self,
        project: usize,
        script_id: Option<Uuid>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let existing = script_id.and_then(|id| {
            self.view
                .library
                .projects
                .get(project)
                .and_then(|p| p.script(id))
                .cloned()
        });
        let (name, command, description) = match existing {
            Some(script) => (script.name, script.command, script.description),
            None => (String::new(), String::new(), String::new()),
        };
        self.script_editor
            .name
            .update(cx, |input, cx| input.set_value(name, window, cx));
        self.script_editor
            .command
            .update(cx, |input, cx| input.set_value(command, window, cx));
        self.script_editor
            .description
            .update(cx, |input, cx| input.set_value(description, window, cx));
        self.script_editor.name.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub(super) fn save_script_editor(
        &mut self,
        project: usize,
        script_id: Option<Uuid>,
        cx: &mut Context<Self>,
    ) {
        let name = self.script_editor.name.read(cx).value().trim().to_owned();
        let command = self
            .script_editor
            .command
            .read(cx)
            .value()
            .trim()
            .to_owned();
        let description = self
            .script_editor
            .description
            .read(cx)
            .value()
            .trim()
            .to_owned();
        if name.is_empty() {
            self.error = Some(t("Please enter a script name", "请输入脚本名称").into());
            cx.notify();
            return;
        }
        if command.is_empty() {
            self.error = Some(t("Please enter a command to run", "请输入执行命令").into());
            cx.notify();
            return;
        }
        let script = ProjectScript {
            id: script_id.unwrap_or_else(Uuid::new_v4),
            name,
            command,
            description,
        };
        self.run(Command::SaveProjectScript(project, script), cx);
    }

    pub(super) fn script_editor_form(
        &self,
        project: usize,
        script_id: Option<Uuid>,
        cx: &Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let project_name = self
            .view
            .library
            .projects
            .get(project)
            .map(Project::name)
            .unwrap_or_else(|| t("Project", "项目").into());
        let editing = script_id.is_some();
        let busy = self.is_processing();

        let field_label = |text: &'static str| {
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(surfaces.soft)
                .child(text)
        };

        col()
            .w_full()
            .p_5()
            .gap_4()
            .child(
                col()
                    .gap_1()
                    .pr_8()
                    .child(heading(if editing {
                        t("Edit Script", "编辑脚本")
                    } else {
                        t("New Script", "新建脚本")
                    }))
                    .child(hint(
                        tf!(
                            "Belongs to project \"{project_name}\". Shared across all workspaces and executed in the active workspace directory.",
                            "归属项目「{project_name}」，所有工作区共享，运行时在当前工作区目录执行。"
                        ),
                        cx,
                    )),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(field_label(t("Script Name", "脚本名称")))
                    .child(
                        Input::new(&self.script_editor.name)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Script Name", "脚本名称")),
                    ),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(field_label(t("Command", "执行命令")))
                    .child(
                        div()
                            .w_full()
                            .rounded(px(10.))
                            .bg(surfaces.inset)
                            .border_1()
                            .border_color(surfaces.line)
                            .p_2()
                            .font_family(mono_font(cx))
                            .child(
                                Textarea::new(&self.script_editor.command)
                                    .appearance(false)
                                    .aria_label(t("Command", "执行命令")),
                            ),
                    ),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(field_label(t("Description (optional)", "说明（可选）")))
                    .child(
                        Input::new(&self.script_editor.description)
                            .h(px(ACTION_HEIGHT))
                            .aria_label(t("Script description", "脚本说明")),
                    ),
            )
            .child(
                row()
                    .pt_2()
                    .border_t_1()
                    .border_color(surfaces.line)
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("script-editor-cancel")
                            .h(px(34.))
                            .px_3()
                            .rounded(px(9.))
                            .disabled(busy)
                            .label(t("Cancel", "取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.click(Click::Cancel, w, cx))),
                    )
                    .child(
                        Button::new("script-editor-submit")
                            .primary()
                            .h(px(34.))
                            .px_4()
                            .rounded(px(9.))
                            .disabled(busy)
                            .label(if editing {
                                t("Save Changes", "保存修改")
                            } else {
                                t("Create Script", "创建脚本")
                            })
                            .on_click(cx.listener(|s, _, w, cx| s.click(Click::Save, w, cx))),
                    ),
            )
    }

    pub(super) fn workspace_scripts_button(
        &self,
        project: usize,
        workspace_id: &str,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let project_ref = self.view.library.projects.get(project);
        let count = project_ref.map_or(0, |p| p.scripts.len());
        let dir = project_ref
            .and_then(|p| {
                p.workspaces
                    .iter()
                    .find(|w| w.id == workspace_id)
                    .map(|w| w.directory(p).to_path_buf())
            })
            .or_else(|| self.view.work_dir.clone());
        let (running_count, open_count) = self.script_terminal_counts(dir.as_deref());
        let pending = self.is_processing();
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak_content = cx.weak_entity();
        let ws_id = workspace_id.to_owned();
        let label = if running_count > 0 && open_count > running_count {
            tf!(
                "Project Scripts ({count} · {running_count} running, {open_count} terminals open)",
                "项目脚本（{count} · {running_count} 个运行中，{open_count} 个终端已打开）"
            )
        } else if running_count > 0 {
            tf!(
                "Project Scripts ({count} · {running_count} running)",
                "项目脚本（{count} · {running_count} 个运行中）"
            )
        } else if open_count > 0 {
            if is_zh() {
                format!("项目脚本（{count} · {open_count} 个终端已打开）")
            } else if open_count == 1 {
                format!("Project Scripts ({count} · 1 terminal open)")
            } else {
                format!("Project Scripts ({count} · {open_count} terminals open)")
            }
        } else if count > 0 {
            tf!("Project Scripts ({count})", "项目脚本（{count}）")
        } else {
            t("Project Scripts", "项目脚本").into()
        };

        let trigger = Button::new("workspace-scripts")
            .ghost()
            .small()
            .size(px(30.))
            .flex_shrink_0()
            .rounded(px(8.))
            .icon(Asset::ScrollText)
            .accessibility_label(label.clone())
            .tooltip(label)
            .disabled(pending);

        let weak_open = cx.weak_entity();
        let popover = Popover::new("workspace-scripts-popover")
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_0()
            .w(px(412.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .on_open_change(move |open, window, cx| {
                let open = *open;
                let _ = weak_open.update(cx, |s, cx| {
                    s.set_browser_overlay_open("workspace-scripts", open, window, cx);
                });
            })
            .trigger(trigger)
            .content(move |_, window, cx| {
                let popover = cx.weak_entity();
                if let Some(workspace) = weak_content.upgrade() {
                    let max_body_h =
                        (f32::from(window.viewport_size().height) - 180.).clamp(160., 380.);
                    workspace.read(cx).scripts_popover_panel(
                        project,
                        &ws_id,
                        weak_content.clone(),
                        popover,
                        max_body_h,
                        cx,
                    )
                } else {
                    div()
                }
            });

        let badge_color = if running_count > 0 {
            Some(surfaces.positive)
        } else if open_count > 0 {
            Some(surfaces.info)
        } else {
            None
        };

        div()
            .relative()
            .flex_shrink_0()
            .child(popover)
            .when_some(badge_color, |d, color| {
                d.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(color),
                )
            })
    }

    fn scripts_popover_panel(
        &self,
        project: usize,
        workspace_id: &str,
        weak: WeakEntity<Self>,
        popover: WeakEntity<PopoverState>,
        max_body_h: f32,
        cx: &App,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let project_ref = self.view.library.projects.get(project);
        let scripts: Vec<ProjectScript> =
            project_ref.map(|p| p.scripts.clone()).unwrap_or_default();
        let dir = project_ref
            .and_then(|p| {
                p.workspaces
                    .iter()
                    .find(|w| w.id == workspace_id)
                    .map(|w| w.directory(p).to_path_buf())
            })
            .or_else(|| self.view.work_dir.clone());
        let busy = self.is_processing();

        let header = row()
            .w_full()
            .px_3p5()
            .py_2p5()
            .justify_between()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .gap_2()
                    .child(
                        Icon::new(Asset::ScrollText)
                            .with_size(px(15.))
                            .text_color(cx.theme().ring),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(t("Project Scripts", "项目脚本")),
                    )
                    .when(!scripts.is_empty(), |r| {
                        r.child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(surfaces.tint)
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .font_family(mono_font(cx))
                                .text_color(cx.theme().ring)
                                .child(scripts.len().to_string()),
                        )
                    }),
            )
            .child(
                Button::new("scripts-popover-add")
                    .ghost()
                    .xsmall()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(7.))
                    .bg(surfaces.over)
                    .border_1()
                    .border_color(surfaces.line)
                    .disabled(busy)
                    .when(!busy, |b| b.cursor_pointer())
                    .child(
                        row()
                            .gap_1()
                            .text_xs()
                            .text_color(cx.theme().foreground)
                            .child(Icon::new(Asset::Plus).with_size(px(12.)))
                            .child(t("New", "新建")),
                    )
                    .on_click({
                        let weak = weak.clone();
                        let popover = popover.clone();
                        move |_, window, cx| {
                            let _ = popover.update(cx, |state, cx| state.dismiss(window, cx));
                            let _ = weak.update(cx, |s, cx| {
                                s.click(Click::Form(Form::ScriptEditor(project, None)), window, cx);
                            });
                        }
                    }),
            );

        let body = if scripts.is_empty() {
            col()
                .w_full()
                .items_center()
                .justify_center()
                .px_5()
                .py_7()
                .gap_2()
                .child(
                    Icon::new(Asset::ScrollText)
                        .with_size(px(24.))
                        .text_color(surfaces.sub),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(t("No project scripts yet", "暂无项目脚本")),
                )
                .child(
                    hint(
                        t(
                            "Save frequent build, test, or start commands to run in the workspace terminal with one click",
                            "保存常用构建、测试或启动命令，一键在工作区终端运行",
                        ),
                        cx,
                    )
                    .text_center(),
                )
                .child(
                    div().pt_1().child(
                        Button::new("scripts-empty-add")
                            .primary()
                            .small()
                            .rounded(px(8.))
                            .disabled(busy)
                            .label(t("New Script", "新建脚本"))
                            .on_click({
                                let weak = weak.clone();
                                let popover = popover.clone();
                                move |_, window, cx| {
                                    let _ =
                                        popover.update(cx, |state, cx| state.dismiss(window, cx));
                                    let _ = weak.update(cx, |s, cx| {
                                        s.click(
                                            Click::Form(Form::ScriptEditor(project, None)),
                                            window,
                                            cx,
                                        );
                                    });
                                }
                            }),
                    ),
                )
        } else {
            let mut list = col().id("scripts-popover-list").p_2().gap_1p5();
            for script in scripts {
                let script_id = script.id;
                let script_name = script.name.clone();
                let script_cmd = script.command.clone();
                let cmd_preview: String = script
                    .command
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty())
                    .collect::<Vec<_>>()
                    .join(" && ");
                let cmd_tip = script.command.clone();
                let desc = script.description.clone();
                let run_dir = dir.clone();
                let term_state = self.script_terminal_state(dir.as_deref(), script_id);
                let is_running = matches!(term_state, Some(ScriptTerminalState::Busy(_)));
                let has_terminal = term_state.is_some();
                let card_border = match term_state {
                    Some(ScriptTerminalState::Busy(_)) => surfaces.positive.opacity(0.32),
                    Some(ScriptTerminalState::Idle(_)) => surfaces.info.opacity(0.28),
                    Some(ScriptTerminalState::Exited(_)) => surfaces.warning.opacity(0.28),
                    None => surfaces.line,
                };
                let status_dot_color = match term_state {
                    Some(ScriptTerminalState::Busy(_)) => Some(surfaces.positive),
                    Some(ScriptTerminalState::Idle(_)) => Some(surfaces.info),
                    Some(ScriptTerminalState::Exited(_)) => Some(surfaces.warning),
                    None => None,
                };
                let status_badge = match term_state {
                    Some(ScriptTerminalState::Busy(_)) => Some((
                        t("Running", "运行中"),
                        surfaces.positive,
                        surfaces.positive_badge_fg,
                    )),
                    Some(ScriptTerminalState::Idle(_)) => {
                        Some((t("Open", "已打开"), surfaces.info, surfaces.info))
                    }
                    Some(ScriptTerminalState::Exited(_)) => {
                        Some((t("Exited", "已退出"), surfaces.warning, surfaces.warning))
                    }
                    None => None,
                };
                let focus_tooltip = match term_state {
                    Some(ScriptTerminalState::Busy(_)) => {
                        t("Switch to running terminal", "切到运行中的终端")
                    }
                    Some(ScriptTerminalState::Idle(_)) => {
                        t("Switch to existing terminal", "切到已有终端")
                    }
                    Some(ScriptTerminalState::Exited(_)) => {
                        t("Switch to exited terminal", "切到已退出的终端")
                    }
                    None => "",
                };
                let focus_icon_color = match term_state {
                    Some(ScriptTerminalState::Busy(_)) => surfaces.positive,
                    Some(ScriptTerminalState::Idle(_)) => surfaces.info,
                    Some(ScriptTerminalState::Exited(_)) => surfaces.warning,
                    None => surfaces.soft,
                };
                let run_tooltip = match term_state {
                    Some(ScriptTerminalState::Busy(_)) => t("Run in new terminal", "新开终端运行"),
                    Some(ScriptTerminalState::Idle(_)) => {
                        t("Run in existing terminal", "复用已有终端运行")
                    }
                    Some(ScriptTerminalState::Exited(_)) => {
                        t("Re-run in original terminal", "在原终端重新运行")
                    }
                    None => t("Run in terminal", "在终端中运行"),
                };
                let run_icon_color = if is_running {
                    surfaces.soft
                } else {
                    cx.theme().ring
                };

                let row_card = row()
                    .w_full()
                    .px_2p5()
                    .py_2()
                    .gap_2()
                    .rounded(px(10.))
                    .bg(surfaces.card.opacity(0.65))
                    .border_1()
                    .border_color(card_border)
                    .hover(|s| s.bg(surfaces.over.opacity(0.85)))
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                row()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .when_some(status_dot_color, |r, color| {
                                        r.child(
                                            div()
                                                .size(px(7.))
                                                .rounded_full()
                                                .flex_shrink_0()
                                                .bg(color),
                                        )
                                    })
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(script.name.clone()),
                                    )
                                    .when_some(status_badge, |r, (text, bg_base, fg)| {
                                        r.child(
                                            div()
                                                .flex_shrink_0()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(bg_base.opacity(0.14))
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(fg)
                                                .child(text),
                                        )
                                    }),
                            )
                            .when(!desc.is_empty(), |c| {
                                c.child(
                                    div()
                                        .text_xs()
                                        .text_color(surfaces.soft)
                                        .truncate()
                                        .child(desc),
                                )
                            })
                            .child(
                                div()
                                    .id(SharedString::from(format!("script-cmd-{script_id}")))
                                    .text_xs()
                                    .font_family(mono_font(cx))
                                    .text_color(surfaces.sub)
                                    .truncate()
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(cmd_tip.clone()).build(w, cx)
                                    })
                                    .child(cmd_preview),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .gap_0p5()
                            .when(has_terminal, |r| {
                                let focus_dir = run_dir.clone();
                                let weak_focus = weak.clone();
                                let popover_focus = popover.clone();
                                r.child(
                                    Button::new(SharedString::from(format!(
                                        "script-focus-{script_id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .disabled(busy || focus_dir.is_none())
                                    .when(!busy && focus_dir.is_some(), |b| b.cursor_pointer())
                                    .tooltip(focus_tooltip)
                                    .accessibility_label(tf!(
                                        "Focus script terminal {}",
                                        "定位脚本终端 {}",
                                        script_name
                                    ))
                                    .child(
                                        Icon::new(Asset::Terminal)
                                            .with_size(px(13.))
                                            .text_color(focus_icon_color),
                                    )
                                    .on_click(
                                        move |_, window, cx| {
                                            let _ = popover_focus
                                                .update(cx, |state, cx| state.dismiss(window, cx));
                                            if let Some(dir) = focus_dir.clone() {
                                                let _ = weak_focus.update(cx, |s, cx| {
                                                    s.focus_script_terminal(
                                                        dir, script_id, window, cx,
                                                    );
                                                });
                                            }
                                        },
                                    ),
                                )
                            })
                            .when(is_running, |r| {
                                let restart_dir = run_dir.clone();
                                let restart_name = script_name.clone();
                                let restart_cmd = script_cmd.clone();
                                let weak_restart = weak.clone();
                                let popover_restart = popover.clone();
                                r.child(
                                    Button::new(SharedString::from(format!(
                                        "script-restart-{script_id}"
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .disabled(busy || restart_dir.is_none())
                                    .when(!busy && restart_dir.is_some(), |b| b.cursor_pointer())
                                    .tooltip(t(
                                        "Stop current process and re-run in original terminal",
                                        "停止当前进程并在原终端重新运行",
                                    ))
                                    .accessibility_label(tf!(
                                        "Restart script {}",
                                        "重启脚本 {}",
                                        script_name
                                    ))
                                    .child(
                                        Icon::new(Asset::RefreshCw)
                                            .with_size(px(13.))
                                            .text_color(cx.theme().ring),
                                    )
                                    .on_click(
                                        move |_, window, cx| {
                                            let _ = popover_restart
                                                .update(cx, |state, cx| state.dismiss(window, cx));
                                            if let Some(dir) = restart_dir.clone() {
                                                let _ = weak_restart.update(cx, |s, cx| {
                                                    s.restart_script_terminal(
                                                        dir,
                                                        script_id,
                                                        restart_name.clone(),
                                                        restart_cmd.clone(),
                                                        true,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        },
                                    ),
                                )
                            })
                            .child(
                                Button::new(SharedString::from(format!("script-run-{script_id}")))
                                    .ghost()
                                    .xsmall()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .disabled(busy || run_dir.is_none())
                                    .when(!busy && run_dir.is_some(), |b| b.cursor_pointer())
                                    .tooltip(run_tooltip)
                                    .accessibility_label(tf!(
                                        "Run script {}",
                                        "运行脚本 {}",
                                        script_name
                                    ))
                                    .child(
                                        Icon::new(Asset::Play)
                                            .with_size(px(13.))
                                            .text_color(run_icon_color),
                                    )
                                    .on_click({
                                        let weak = weak.clone();
                                        let popover = popover.clone();
                                        let run_name = script_name.clone();
                                        let run_cmd = script_cmd.clone();
                                        move |_, window, cx| {
                                            let _ = popover
                                                .update(cx, |state, cx| state.dismiss(window, cx));
                                            if let Some(dir) = run_dir.clone() {
                                                let _ = weak.update(cx, |s, cx| {
                                                    s.run_script_in_terminal(
                                                        dir,
                                                        Some(script_id),
                                                        run_name.clone(),
                                                        run_cmd.clone(),
                                                        true,
                                                        window,
                                                        cx,
                                                    );
                                                });
                                            }
                                        }
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("script-edit-{script_id}")))
                                    .ghost()
                                    .xsmall()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .disabled(busy)
                                    .when(!busy, |b| b.cursor_pointer())
                                    .tooltip(t("Edit Script", "编辑脚本"))
                                    .accessibility_label(tf!(
                                        "Edit script {}",
                                        "编辑脚本 {}",
                                        script_name
                                    ))
                                    .child(
                                        Icon::new(Asset::Pencil)
                                            .with_size(px(13.))
                                            .text_color(surfaces.soft),
                                    )
                                    .on_click({
                                        let weak = weak.clone();
                                        let popover = popover.clone();
                                        move |_, window, cx| {
                                            let _ = popover
                                                .update(cx, |state, cx| state.dismiss(window, cx));
                                            let _ = weak.update(cx, |s, cx| {
                                                s.click(
                                                    Click::Form(Form::ScriptEditor(
                                                        project,
                                                        Some(script_id),
                                                    )),
                                                    window,
                                                    cx,
                                                );
                                            });
                                        }
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!(
                                    "script-delete-{script_id}"
                                )))
                                .ghost()
                                .xsmall()
                                .size(px(26.))
                                .rounded(px(7.))
                                .disabled(busy)
                                .when(!busy, |b| b.cursor_pointer())
                                .tooltip(t("Delete Script", "删除脚本"))
                                .accessibility_label(tf!(
                                    "Delete script {}",
                                    "删除脚本 {}",
                                    script_name
                                ))
                                .child(
                                    Icon::new(Asset::Trash)
                                        .with_size(px(13.))
                                        .text_color(surfaces.soft),
                                )
                                .on_click({
                                    let weak = weak.clone();
                                    let popover = popover.clone();
                                    move |_, window, cx| {
                                        let _ = popover
                                            .update(cx, |state, cx| state.dismiss(window, cx));
                                        let _ = weak.update(cx, |s, cx| {
                                            s.click(
                                                Click::Form(Form::DeleteScript(project, script_id)),
                                                window,
                                                cx,
                                            );
                                        });
                                    }
                                }),
                            ),
                    );
                list = list.child(row_card);
            }
            col().child(
                scroll_edges::VerticalScroll::new(list)
                    .max_h(px(max_body_h))
                    .scrollbar(),
            )
        };

        col().w_full().child(header).child(body)
    }
}
