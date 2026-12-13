use super::*;
use crate::git::Change;
use gpui::{
    ClipboardItem,
    assets::IconName as Asset,
    component::{
        diff::{Diff, DiffFile, DiffParseOptions, DiffState},
        popover::Popover,
        spinner::Spinner,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckState {
    Unchecked,
    Checked,
}

fn check_box(state: CheckState, surfaces: &Surfaces, cx: &App) -> Div {
    let filled = state == CheckState::Checked;
    div()
        .size(px(14.))
        .flex_shrink_0()
        .rounded(px(4.))
        .border_1()
        .flex()
        .items_center()
        .justify_center()
        .when(filled, |d| {
            d.bg(cx.theme().ring).border_color(cx.theme().ring).child(
                Icon::new(Asset::Check)
                    .with_size(px(9.))
                    .text_color(cx.theme().button_primary_foreground),
            )
        })
        .when(!filled, |d| {
            d.bg(transparent_black()).border_color(surfaces.line)
        })
}

fn area_accent(area: Area, surfaces: &Surfaces) -> Hsla {
    match area {
        Area::Staged => surfaces.positive,
        Area::Working => surfaces.warning,
        Area::Untracked => surfaces.info,
    }
}

impl Workspace {
    fn toggle_review_check(&mut self, file: Change, shift: bool, cx: &mut Context<Self>) {
        if shift
            && let Some(anchor) = self.review_last_checked.clone()
            && anchor.area == file.area
        {
            let area_files: Vec<Change> = self
                .view
                .files
                .iter()
                .filter(|f| f.area == file.area)
                .cloned()
                .collect();
            if let (Some(a), Some(b)) = (
                area_files.iter().position(|f| *f == anchor),
                area_files.iter().position(|f| *f == file),
            ) {
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                for item in &area_files[lo..=hi] {
                    self.review_selected.insert(item.clone());
                }
                self.review_last_checked = Some(file);
                cx.notify();
                return;
            }
        }
        if !self.review_selected.remove(&file) {
            self.review_selected.insert(file.clone());
        }
        self.review_last_checked = Some(file);
        cx.notify();
    }

    fn toggle_review_group(&mut self, area: Area, cx: &mut Context<Self>) {
        let group: Vec<Change> = self
            .view
            .files
            .iter()
            .filter(|f| f.area == area)
            .cloned()
            .collect();
        let all_checked =
            !group.is_empty() && group.iter().all(|file| self.review_selected.contains(file));
        if all_checked {
            for file in &group {
                self.review_selected.remove(file);
            }
        } else {
            for file in group {
                self.review_selected.insert(file);
            }
        }
        cx.notify();
    }

    fn clear_review_selection(&mut self, cx: &mut Context<Self>) {
        self.review_selected.clear();
        self.review_last_checked = None;
        cx.notify();
    }

    fn toggle_review_collapse(&mut self, area: Area, cx: &mut Context<Self>) {
        if !self.review_collapsed.remove(&area) {
            self.review_collapsed.insert(area);
        }
        cx.notify();
    }

    fn commit_message_agents(&self) -> Vec<Agent> {
        let preferred = self
            .view
            .library
            .session()
            .map(|session| session.agent)
            .unwrap_or(self.agent);
        let mut ordered = Vec::new();
        for agent in std::iter::once(preferred).chain(Agent::ALL) {
            if self.settings.can_use_provider(agent) && !ordered.contains(&agent) {
                ordered.push(agent);
            }
        }
        ordered
    }

    pub(super) fn generate_commit_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.review_ai_generating {
            return;
        }
        let Some(dir) = self.view.work_dir.clone().filter(|_| self.view.is_git) else {
            return;
        };
        if self.view.files.is_empty() {
            window.push_notification(
                notification::Notification::info("当前工作区没有可生成提交说明的变更"),
                cx,
            );
            return;
        }
        let agents = self.commit_message_agents();
        if agents.is_empty() {
            window.push_notification(
                notification::Notification::warning("请先在设置中启用至少一个可用的 AI 供应商"),
                cx,
            );
            return;
        }
        self.review_ai_generating = true;
        cx.notify();
        let expected_dir = dir.clone();
        let bg = cx
            .background_executor()
            .spawn(async move { crate::commit_message::generate(&dir, &agents) });
        self.review_ai_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = bg.await;
            let _ = this.update_in(cx, |s, w, cx| {
                if s.view.work_dir.as_deref() != Some(expected_dir.as_path()) {
                    return;
                }
                s.review_ai_generating = false;
                s.review_ai_task = None;
                match result {
                    Ok(generated) => {
                        let text = generated.message;
                        s.review_message
                            .update(cx, |input, cx| input.set_value(text.clone(), w, cx));
                        if s.form == Some(Form::Commit) {
                            s.message
                                .update(cx, |input, cx| input.set_value(text, w, cx));
                        }
                        w.push_notification(
                            notification::Notification::success(format!(
                                "已由 {} 基于{}生成提交说明",
                                generated.agent.name(),
                                generated.scope_label
                            ))
                            .title("AI 提交说明"),
                            cx,
                        );
                    }
                    Err(err) => {
                        w.push_notification(
                            notification::Notification::error(format!(
                                "生成提交说明失败（{err:#}）"
                            ))
                            .title("AI 提交说明"),
                            cx,
                        );
                    }
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn ai_commit_button(&self, id: &'static str, cx: &Context<Self>) -> Button {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let agents = self.commit_message_agents();
        let generating = self.review_ai_generating;
        let disabled =
            self.is_processing() || generating || self.view.files.is_empty() || agents.is_empty();
        let provider_hint = agents
            .first()
            .map(|agent| agent.name())
            .unwrap_or("未启用供应商");
        let tip = if generating {
            "正在使用 AI 分析变更并生成提交说明…".to_owned()
        } else if self.view.files.is_empty() {
            "当前工作区没有可分析的变更".to_owned()
        } else if agents.is_empty() {
            "请先在设置中启用可用的 AI 供应商".to_owned()
        } else {
            format!("使用 {provider_hint} 根据当前变更自动生成提交说明")
        };
        Button::new(id)
            .ghost()
            .xsmall()
            .h(px(24.))
            .px_2()
            .rounded(px(7.))
            .bg(surfaces.over)
            .border_1()
            .border_color(surfaces.line)
            .disabled(disabled)
            .tooltip(tip)
            .accessibility_label(if generating {
                "正在生成提交说明"
            } else {
                "AI 生成提交说明"
            })
            .child(
                row()
                    .gap_1()
                    .text_xs()
                    .text_color(if generating {
                        cx.theme().ring
                    } else {
                        surfaces.soft
                    })
                    .child(if generating {
                        Spinner::new()
                            .xsmall()
                            .color(cx.theme().ring)
                            .into_any_element()
                    } else {
                        Icon::new(Asset::Sparkles)
                            .with_size(px(12.))
                            .text_color(cx.theme().ring)
                            .into_any_element()
                    })
                    .child(if generating {
                        "生成中…"
                    } else {
                        "AI 生成"
                    }),
            )
            .on_click(cx.listener(|s, _, w, cx| s.generate_commit_message(w, cx)))
    }

    pub(super) fn set_diff_modal_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.diff_modal_open != open {
            self.diff_modal_open = open;
            self.rebuild_diff_preview(cx);
            cx.notify();
        }
    }

    fn rebuild_diff_preview(&mut self, cx: &mut Context<Self>) {
        let (content, truncated) = patch_content(&self.view.patch);
        self.diff_preview =
            DiffFile::parse_with(content, DiffParseOptions::new().truncated_hunks(truncated))
                .ok()
                .filter(|files| files.iter().any(|f| f.additions() + f.deletions() > 0))
                .map(|files| {
                    let entity = cx.new(|cx| DiffState::new(files, cx));
                    cx.observe(&entity, |_, _, cx| cx.notify()).detach();
                    entity
                });
    }

    pub(super) fn set_patch(
        &mut self,
        file: Option<Change>,
        patch: Arc<str>,
        cx: &mut Context<Self>,
    ) {
        let changed = self.view.file != file || self.view.patch != patch;
        self.view.file = file;
        self.view.patch = patch;
        if changed {
            self.rebuild_diff_preview(cx);
        }
    }

    pub(super) fn diff(&self, cx: &Context<Self>) -> Div {
        let v = &self.view;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let unique_changes = v.files.chunk_by(|a, b| a.path == b.path).count();
        let has_staged = v.files.iter().any(|f| f.area == Area::Staged);
        let has_unstaged = v.files.iter().any(|f| f.area != Area::Staged);
        let workspace_id = v.library.workspace().map(|w| w.id.clone());
        let selected_file = v.file.clone();
        let weak = cx.weak_entity();
        let branches = v.branches.clone();
        let current_branch = v.branch.clone();
        let branch_button = workspace_id.as_ref().map(|wid| {
            let wid = wid.clone();
            let weak = weak.clone();
            let current = current_branch.clone();
            let branch_label = if current.is_empty() {
                "分支".to_owned()
            } else {
                current.clone()
            };
            Button::new("review-branch-switch")
                .ghost()
                .small()
                .h(px(26.))
                .px_2()
                .rounded(px(7.))
                .bg(surfaces.over)
                .border_1()
                .border_color(surfaces.line)
                .disabled(self.is_processing() || self.tx.is_none())
                .tooltip(format!("切换分支 · 当前 {branch_label}"))
                .accessibility_label(format!("切换分支 · {branch_label}"))
                .child(
                    row()
                        .gap_1()
                        .text_xs()
                        .font_family(MONO)
                        .text_color(surfaces.soft)
                        .child(Icon::new(Asset::GitBranch).with_size(px(12.)))
                        .child(div().max_w(px(96.)).truncate().child(branch_label))
                        .child(Icon::new(Asset::ChevronDown).with_size(px(11.))),
                )
                .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                    for branch in &branches {
                        let is_current = branch == &current;
                        let target = branch.clone();
                        let wid = wid.clone();
                        let weak = weak.clone();
                        let mut item = PopupMenuItem::new(branch.clone()).checked(is_current);
                        if !is_current {
                            item = item.on_click(move |_, w, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.click(
                                        Click::Run(Command::CheckoutBranch(
                                            wid.clone(),
                                            target.clone(),
                                            false,
                                        )),
                                        w,
                                        cx,
                                    )
                                });
                            });
                        }
                        menu = menu.item(item);
                    }
                    if !branches.is_empty() {
                        menu = menu.separator();
                    }
                    let wid_new = wid.clone();
                    let weak_new = weak.clone();
                    menu.item(PopupMenuItem::new("新建分支…").icon(Asset::Plus).on_click(
                        move |_, w, cx| {
                            let _ = weak_new.update(cx, |s, cx| {
                                s.click(Click::Form(Form::NewBranch(wid_new.clone())), w, cx)
                            });
                        },
                    ))
                })
        });
        let header = row()
            .flex_shrink_0()
            .px_3p5()
            .pt_3()
            .pb_2()
            .gap_1p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("变更"),
            )
            .when(unique_changes > 0, |d| {
                d.child(
                    div()
                        .px_1p5()
                        .py(px(1.))
                        .rounded(px(7.))
                        .bg(surfaces.on)
                        .text_xs()
                        .text_color(surfaces.soft)
                        .child(unique_changes.to_string()),
                )
            })
            .children(branch_button)
            .child(div().flex_1())
            .when_some(workspace_id.as_ref(), |d, wid| {
                d.child(
                    self.toolbar_button(
                        "review-pull",
                        "拉取远端（git pull --ff-only）",
                        Asset::ArrowDown,
                        Click::Run(Command::GitPull(wid.clone())),
                        cx,
                    )
                    .small()
                    .size(px(26.))
                    .rounded(px(7.)),
                )
                .child(
                    self.toolbar_button(
                        "review-push",
                        "推送到远端（git push）",
                        Asset::ArrowUp,
                        Click::Run(Command::GitPush(wid.clone())),
                        cx,
                    )
                    .small()
                    .size(px(26.))
                    .rounded(px(7.)),
                )
            })
            .child(
                self.toolbar_button(
                    "review-refresh",
                    "刷新变更",
                    Asset::RefreshCw,
                    Click::Run(Command::RefreshGit),
                    cx,
                )
                .small()
                .size(px(26.))
                .rounded(px(7.)),
            )
            .child(
                Button::new("review-actions")
                    .ghost()
                    .small()
                    .size(px(26.))
                    .rounded(px(7.))
                    .icon(Asset::Ellipsis)
                    .tooltip("变更操作")
                    .accessibility_label("变更操作")
                    .disabled(self.is_processing() || self.tx.is_none())
                    .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                        if let Some(wid) = &workspace_id {
                            if has_unstaged {
                                let wid = wid.clone();
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("暂存全部变更")
                                        .icon(Asset::Plus)
                                        .on_click(move |_, w, cx| {
                                            let _ = weak.update(cx, |s, cx| {
                                                s.click(
                                                    Click::Run(Command::StageAll(wid.clone())),
                                                    w,
                                                    cx,
                                                )
                                            });
                                        }),
                                );
                            }
                            if has_staged {
                                let wid = wid.clone();
                                let weak = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("取消全部暂存")
                                        .icon(Asset::Minus)
                                        .on_click(move |_, w, cx| {
                                            let _ = weak.update(cx, |s, cx| {
                                                s.click(
                                                    Click::Run(Command::UnstageAll(wid.clone())),
                                                    w,
                                                    cx,
                                                )
                                            });
                                        }),
                                );
                            }
                        }
                        if let (Some(wid), Some(file)) = (&workspace_id, &selected_file) {
                            let label = if file.area == Area::Staged {
                                "取消暂存当前文件"
                            } else {
                                "暂存当前文件"
                            };
                            let wid_stage = wid.clone();
                            let file_stage = file.clone();
                            let weak_stage = weak.clone();
                            menu =
                                menu.item(PopupMenuItem::new(label).on_click(move |_, w, cx| {
                                    let _ = weak_stage.update(cx, |s, cx| {
                                        s.click(
                                            Click::Run(Command::Stage(
                                                wid_stage.clone(),
                                                file_stage.clone(),
                                            )),
                                            w,
                                            cx,
                                        )
                                    });
                                }));
                            if file.area != Area::Staged {
                                let wid_discard = wid.clone();
                                let file_discard = file.clone();
                                let weak_discard = weak.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("丢弃当前文件改动")
                                        .icon(Asset::Undo2)
                                        .on_click(move |_, w, cx| {
                                            let _ = weak_discard.update(cx, |s, cx| {
                                                s.click(
                                                    Click::Form(Form::DiscardFiles(
                                                        wid_discard.clone(),
                                                        vec![file_discard.clone()],
                                                    )),
                                                    w,
                                                    cx,
                                                )
                                            });
                                        }),
                                );
                            }
                        }
                        if let Some(wid) = &workspace_id {
                            let wid = wid.clone();
                            let weak = weak.clone();
                            menu = menu.separator().item(
                                PopupMenuItem::new("核对并提交")
                                    .icon(Asset::GitCommitHorizontal)
                                    .on_click(move |_, w, cx| {
                                        let _ = weak.update(cx, |s, cx| {
                                            s.click(Click::Run(Command::Review(wid.clone())), w, cx)
                                        });
                                    }),
                            );
                        }
                        let weak_refresh = weak.clone();
                        menu.item(
                            PopupMenuItem::new("刷新变更")
                                .icon(Asset::RefreshCw)
                                .on_click(move |_, w, cx| {
                                    let _ = weak_refresh.update(cx, |s, cx| {
                                        s.click(Click::Run(Command::RefreshGit), w, cx)
                                    });
                                }),
                        )
                    }),
            );

        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(header)
            .map(|panel| {
                if v.files.is_empty() {
                    return panel.child(
                        col().flex_1().justify_center().items_center().gap_2().when(
                            v.git_error.is_empty(),
                            |d| {
                                d.child(
                                    Icon::new(Asset::CircleCheck)
                                        .with_size(px(26.))
                                        .text_color(surfaces.positive),
                                )
                                .child(hint("工作树干净", cx))
                            },
                        ),
                    );
                }
                let workspace_id_for_groups = v.library.workspace().map(|w| w.id.clone());
                let checked_items: Vec<Change> = v
                    .files
                    .iter()
                    .filter(|f| self.review_selected.contains(*f))
                    .cloned()
                    .collect();
                let batch_bar = (!checked_items.is_empty()).then(|| {
                    let wid = workspace_id_for_groups.clone();
                    let unstaged_files: Vec<Change> = checked_items
                        .iter()
                        .filter(|f| f.area != Area::Staged)
                        .cloned()
                        .collect();
                    let unstaged_paths: Vec<String> =
                        unstaged_files.iter().map(|f| f.path.clone()).collect();
                    let staged_paths: Vec<String> = checked_items
                        .iter()
                        .filter(|f| f.area == Area::Staged)
                        .map(|f| f.path.clone())
                        .collect();
                    let total_checked = checked_items.len();
                    let busy = self.is_processing() || self.tx.is_none();
                    row()
                        .flex_shrink_0()
                        .mx_3()
                        .mb_1p5()
                        .px_2p5()
                        .py_1p5()
                        .gap_1p5()
                        .flex_wrap()
                        .rounded(px(10.))
                        .bg(surfaces.tint)
                        .border_1()
                        .border_color(surfaces.accent_edge)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(format!("已选 {total_checked} 项")),
                        )
                        .child(div().flex_1())
                        .when_some(
                            wid.as_ref().filter(|_| !unstaged_paths.is_empty()),
                            |r, wid| {
                                let wid_stage = wid.clone();
                                let paths_stage = unstaged_paths.clone();
                                let count = paths_stage.len();
                                let wid_discard = wid.clone();
                                let files_discard = unstaged_files.clone();
                                r.child(
                                    Button::new("batch-stage-checked")
                                        .primary()
                                        .xsmall()
                                        .h(px(24.))
                                        .px_2()
                                        .rounded(px(6.))
                                        .disabled(busy)
                                        .label(format!("暂存 ({count})"))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(
                                                Click::Run(Command::StageBatch(
                                                    wid_stage.clone(),
                                                    paths_stage.clone(),
                                                )),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("batch-discard-checked")
                                        .ghost()
                                        .xsmall()
                                        .h(px(24.))
                                        .px_2()
                                        .rounded(px(6.))
                                        .disabled(busy)
                                        .tooltip("批量丢弃选中的未暂存改动")
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(surfaces.negative)
                                                .child(format!("丢弃 ({count})")),
                                        )
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(
                                                Click::Form(Form::DiscardFiles(
                                                    wid_discard.clone(),
                                                    files_discard.clone(),
                                                )),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                            },
                        )
                        .when_some(
                            wid.as_ref().filter(|_| !staged_paths.is_empty()),
                            |r, wid| {
                                let wid_unstage = wid.clone();
                                let paths_unstage = staged_paths.clone();
                                let count = paths_unstage.len();
                                r.child(
                                    Button::new("batch-unstage-checked")
                                        .ghost()
                                        .xsmall()
                                        .h(px(24.))
                                        .px_2()
                                        .rounded(px(6.))
                                        .bg(surfaces.over)
                                        .border_1()
                                        .border_color(surfaces.line)
                                        .disabled(busy)
                                        .label(format!("取消暂存 ({count})"))
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(
                                                Click::Run(Command::UnstageBatch(
                                                    wid_unstage.clone(),
                                                    paths_unstage.clone(),
                                                )),
                                                w,
                                                cx,
                                            );
                                        })),
                                )
                            },
                        )
                        .child(
                            Button::new("batch-clear-checked")
                                .ghost()
                                .xsmall()
                                .size(px(22.))
                                .rounded(px(6.))
                                .icon(IconName::Close)
                                .tooltip("取消选择")
                                .accessibility_label("取消选择")
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.clear_review_selection(cx);
                                })),
                        )
                });
                let mut files = col().id("git-files").relative().px_3().pb_2().gap_2();
                for area in [Area::Staged, Area::Working, Area::Untracked] {
                    let group: Vec<(usize, &Change)> = v
                        .files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.area == area)
                        .collect();
                    let count = group.len();
                    if count > 0 {
                        let collapsed = self.review_collapsed.contains(&area);
                        let checked_in_group = group
                            .iter()
                            .filter(|(_, f)| self.review_selected.contains(*f))
                            .count();
                        let all_checked = checked_in_group == count;
                        let accent = area_accent(area, &surfaces);
                        let card_border = if area == Area::Staged {
                            surfaces.positive.opacity(0.32)
                        } else {
                            surfaces.line
                        };
                        let header_bg = if area == Area::Staged {
                            surfaces.positive.opacity(0.08)
                        } else {
                            surfaces.inset
                        };
                        let group_paths: Vec<String> =
                            group.iter().map(|(_, f)| f.path.clone()).collect();
                        let bulk_action = workspace_id_for_groups.as_ref().map(|wid| {
                            if area == Area::Staged {
                                (
                                    Asset::Minus,
                                    "全部取消",
                                    "取消暂存本组全部文件",
                                    Command::UnstageBatch(wid.clone(), group_paths),
                                )
                            } else {
                                (
                                    Asset::Plus,
                                    "全部暂存",
                                    "暂存本组全部文件",
                                    Command::StageBatch(wid.clone(), group_paths),
                                )
                            }
                        });
                        let header = row()
                            .h(px(32.))
                            .flex_shrink_0()
                            .px_2()
                            .gap_1p5()
                            .bg(header_bg)
                            .when(collapsed, |r| r.rounded(px(10.)))
                            .when(!collapsed, |r| {
                                r.rounded_t(px(10.))
                                    .border_b_1()
                                    .border_color(surfaces.line)
                            })
                            .child(
                                row()
                                    .id(SharedString::from(format!("group-toggle-{area:?}")))
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .gap_1p5()
                                    .cursor_pointer()
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(if collapsed {
                                            "点击展开本组"
                                        } else {
                                            "点击折叠本组"
                                        })
                                        .build(w, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.toggle_review_collapse(area, cx);
                                    }))
                                    .child(
                                        Icon::new(if collapsed {
                                            IconName::ChevronRight
                                        } else {
                                            IconName::ChevronDown
                                        })
                                        .with_size(px(13.))
                                        .text_color(surfaces.sub),
                                    )
                                    .child(
                                        div()
                                            .size(px(7.))
                                            .rounded_full()
                                            .flex_shrink_0()
                                            .bg(accent),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(area.title()),
                                    )
                                    .child(
                                        div()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded_full()
                                            .bg(accent.opacity(0.14))
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .font_family(MONO)
                                            .text_color(accent)
                                            .child(count.to_string()),
                                    )
                                    .when(checked_in_group > 0, |r| {
                                        r.child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(surfaces.tint)
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(cx.theme().ring)
                                                .child(format!("已选 {checked_in_group}")),
                                        )
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("group-check-{area:?}")))
                                    .ghost()
                                    .xsmall()
                                    .h(px(22.))
                                    .px_1p5()
                                    .rounded(px(6.))
                                    .when(all_checked, |b| b.bg(surfaces.tint))
                                    .tooltip(if all_checked {
                                        "取消全选本组"
                                    } else {
                                        "全选本组（支持 Shift 连选）"
                                    })
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .font_weight(if all_checked {
                                                FontWeight::MEDIUM
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if all_checked {
                                                cx.theme().ring
                                            } else {
                                                surfaces.sub
                                            })
                                            .child(if all_checked {
                                                "取消全选"
                                            } else {
                                                "全选"
                                            }),
                                    )
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.toggle_review_group(area, cx);
                                    })),
                            )
                            .when_some(bulk_action, |r, (icon, label, tip, cmd)| {
                                let is_staged = area == Area::Staged;
                                let pill_bg = if is_staged {
                                    surfaces.over
                                } else {
                                    surfaces.positive.opacity(0.12)
                                };
                                let pill_border = if is_staged {
                                    surfaces.line
                                } else {
                                    surfaces.positive.opacity(0.28)
                                };
                                let pill_fg = if is_staged {
                                    surfaces.soft
                                } else {
                                    surfaces.positive_badge_fg
                                };
                                r.child(
                                    Button::new(SharedString::from(format!("bulk-stage-{area:?}")))
                                        .ghost()
                                        .xsmall()
                                        .h(px(22.))
                                        .px_2()
                                        .rounded(px(6.))
                                        .bg(pill_bg)
                                        .border_1()
                                        .border_color(pill_border)
                                        .disabled(self.is_processing() || self.tx.is_none())
                                        .tooltip(tip)
                                        .child(
                                            row()
                                                .gap_1()
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(pill_fg)
                                                .child(Icon::new(icon).with_size(px(11.)))
                                                .child(label),
                                        )
                                        .on_click(cx.listener(move |s, _, w, cx| {
                                            s.click(Click::Run(cmd.clone()), w, cx);
                                        })),
                                )
                            });

                        let card = col()
                            .id(SharedString::from(format!("review-group-{area:?}")))
                            .w_full()
                            .flex_shrink_0()
                            .rounded(px(11.))
                            .border_1()
                            .border_color(card_border)
                            .bg(surfaces.preview)
                            .overflow_hidden()
                            .child(header)
                            .when(!collapsed, |card| {
                                card.child(col().flex_shrink_0().p_1().gap(px(2.)).children(
                                    group.into_iter().map(|(i, f)| {
                                        self.review_file(
                                            i,
                                            f,
                                            workspace_id_for_groups.as_deref(),
                                            &surfaces,
                                            cx,
                                        )
                                    }),
                                ))
                            });
                        files = files.child(card);
                    }
                }
                panel
                    .children(batch_bar)
                    .child(
                        scroll_edges::VerticalScroll::new(files)
                            .track_scroll(&self.panels.file_scroll)
                            .max_h(relative(0.36))
                            .scrollbar(),
                    )
                    .when_some(v.file.as_ref(), |d, f| {
                        d.child(self.review_preview(f, &surfaces, cx))
                    })
            })
            .when_some(v.library.workspace(), |panel, workspace| {
                let wid = workspace.id.clone();
                panel.child(
                    col()
                        .flex_shrink_0()
                        .px_3p5()
                        .pt_2p5()
                        .pb_3p5()
                        .gap_2()
                        .when(!v.head.is_empty(), |d| {
                            let commits = v.commits.clone();
                            let popover_bg = cx.theme().popover;
                            let line = surfaces.line;
                            let shadow = Surfaces::pane_shadow(cx);
                            d.child(
                                Popover::new("review-commit-history")
                                    .anchor(Anchor::BottomLeft)
                                    .offset(px(6.))
                                    .p_0()
                                    .w(px(340.))
                                    .bg(popover_bg)
                                    .rounded(px(12.))
                                    .border_1()
                                    .border_color(line)
                                    .shadow(shadow)
                                    .trigger(
                                        Button::new("review-head")
                                            .ghost()
                                            .xsmall()
                                            .w_full()
                                            .h(px(24.))
                                            .px_1()
                                            .rounded(px(6.))
                                            .tooltip(format!("{}\n点击查看最近提交记录", v.head))
                                            .child(
                                                row()
                                                    .w_full()
                                                    .min_w_0()
                                                    .gap_1p5()
                                                    .child(
                                                        Icon::new(Asset::GitCommitHorizontal)
                                                            .with_size(px(13.))
                                                            .text_color(surfaces.sub),
                                                    )
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .min_w_0()
                                                            .truncate()
                                                            .text_xs()
                                                            .text_color(surfaces.sub)
                                                            .child(v.head.clone()),
                                                    ),
                                            ),
                                    )
                                    .content(move |_, _, cx| {
                                        let surfaces = Surfaces::new(cx);
                                        let mut list = col().p_3().gap_1p5().child(
                                            row()
                                                .justify_between()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(surfaces.sub)
                                                        .child("最近提交记录"),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.))
                                                        .text_color(surfaces.mut_fg)
                                                        .child("点击复制哈希"),
                                                ),
                                        );
                                        if commits.is_empty() {
                                            list = list.child(hint("暂无提交记录", cx));
                                        } else {
                                            for (idx, commit) in commits.iter().enumerate() {
                                                let hash = commit.hash.clone();
                                                let hover_bg = surfaces.over;
                                                list = list.child(
                                                    col()
                                                        .id(("commit-history-item", idx))
                                                        .px_2()
                                                        .py_1p5()
                                                        .gap_0p5()
                                                        .rounded(px(7.))
                                                        .cursor_pointer()
                                                        .hover(move |s| s.bg(hover_bg))
                                                        .on_click(move |_, window, cx| {
                                                            cx.write_to_clipboard(
                                                                ClipboardItem::new_string(
                                                                    hash.clone(),
                                                                ),
                                                            );
                                                            window.push_notification(
                                                                notification::Notification::info(
                                                                    format!(
                                                                        "已复制提交哈希 {hash}"
                                                                    ),
                                                                ),
                                                                cx,
                                                            );
                                                        })
                                                        .child(
                                                            row()
                                                                .justify_between()
                                                                .gap_2()
                                                                .child(
                                                                    div()
                                                                        .text_xs()
                                                                        .font_family(MONO)
                                                                        .font_weight(
                                                                            FontWeight::SEMIBOLD,
                                                                        )
                                                                        .text_color(cx.theme().ring)
                                                                        .child(commit.hash.clone()),
                                                                )
                                                                .child(
                                                                    div()
                                                                        .text_size(px(11.))
                                                                        .text_color(surfaces.mut_fg)
                                                                        .child(commit.time.clone()),
                                                                ),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(surfaces.soft)
                                                                .truncate()
                                                                .child(commit.subject.clone()),
                                                        ),
                                                );
                                            }
                                        }
                                        scroll_edges::VerticalScroll::new(
                                            list.id("commit-history-scroll"),
                                        )
                                        .scrollbar()
                                        .max_h(px(320.))
                                    }),
                            )
                        })
                        .child(
                            col()
                                .rounded(px(12.))
                                .bg(surfaces.inset)
                                .border_1()
                                .border_color(surfaces.line)
                                .px_2p5()
                                .pt_1p5()
                                .pb_1p5()
                                .gap_1()
                                .child(
                                    row()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(surfaces.mut_fg)
                                                .child(if has_staged {
                                                    "提交说明 · 将基于已暂存变更生成"
                                                } else if !v.files.is_empty() {
                                                    "提交说明 · 将基于工作区变更生成"
                                                } else {
                                                    "提交说明"
                                                }),
                                        )
                                        .child(self.ai_commit_button("review-ai-generate", cx)),
                                )
                                .child(
                                    Textarea::new(&self.review_message)
                                        .appearance(false)
                                        .aria_label("审查提交说明")
                                        .disabled(
                                            self.is_processing() || self.review_ai_generating,
                                        ),
                                ),
                        )
                        .child(
                            Button::new("review")
                                .ghost()
                                .w_full()
                                .h(px(36.))
                                .rounded(px(11.))
                                .bg(surfaces.tint)
                                .border_1()
                                .border_color(surfaces.accent_edge)
                                .disabled(self.is_processing() || self.tx.is_none())
                                .accessibility_label("核对并提交")
                                .tooltip("核对已暂存内容并提交更改")
                                .child(
                                    row()
                                        .gap_2()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .child(
                                            Icon::new(Asset::GitCommitHorizontal)
                                                .with_size(px(16.))
                                                .text_color(cx.theme().ring),
                                        )
                                        .child("核对并提交"),
                                )
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(Click::Run(Command::Review(wid.clone())), w, cx)
                                })),
                        ),
                )
            })
    }

    fn review_file(
        &self,
        index: usize,
        file: &Change,
        workspace_id: Option<&str>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (directory, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
        let is_doc = matches!(
            name.rsplit_once('.').map(|(_, ext)| ext),
            Some("md" | "txt" | "rst" | "adoc")
        );
        let file_icon = if is_doc {
            Icon::new(Asset::FileText).text_color(surfaces.info)
        } else {
            Icon::new(Asset::FileCode).text_color(surfaces.warning)
        };
        let status_color = match file.status {
            'A' | '?' => surfaces.positive,
            'D' | 'U' => surfaces.negative,
            _ => cx.theme().ring,
        };
        let stats = self.view.file_stats.get(file).copied();
        let selected = self.view.file.as_ref() == Some(file);
        let checked = self.review_selected.contains(file);
        let action = Click::SelectFile(file.clone());
        let file_for_check = file.clone();
        let hover_bg = surfaces.over;
        let busy = self.is_processing() || self.tx.is_none();
        let row_group = SharedString::from(format!("review-file-row-{index}"));
        let file_label = format!("{} · {}", file.area.title(), file.path);
        let file_tooltip = file_label.clone();
        row()
            .id(("file-row", index))
            .group(row_group.clone())
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .h(px(32.))
            .px_1p5()
            .gap_1()
            .rounded(px(7.))
            .border_1()
            .border_color(transparent_black())
            .cursor_pointer()
            .when(selected && checked, |d| {
                d.bg(surfaces.tint)
                    .border_color(cx.theme().ring.opacity(0.55))
            })
            .when(selected && !checked, |d| {
                d.bg(surfaces.tint).border_color(surfaces.accent_edge)
            })
            .when(!selected && checked, |d| d.bg(surfaces.tint.opacity(0.55)))
            .when(!selected && !checked, |d| d.hover(move |s| s.bg(hover_bg)))
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
            .child(
                div()
                    .id(("file-check", index))
                    .size(px(20.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.))
                    .cursor_pointer()
                    .tooltip(|w, cx| {
                        Tooltip::new("勾选以批量操作（按住 Shift 可连选）").build(w, cx)
                    })
                    .on_click(cx.listener(move |s, event: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        s.toggle_review_check(file_for_check.clone(), event.modifiers().shift, cx);
                    }))
                    .child(check_box(
                        if checked {
                            CheckState::Checked
                        } else {
                            CheckState::Unchecked
                        },
                        surfaces,
                        cx,
                    )),
            )
            .child(
                row()
                    .id(("file", index))
                    .role(Role::Button)
                    .aria_label(file_label)
                    .tooltip(move |w, cx| Tooltip::new(file_tooltip.clone()).build(w, cx))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px_1()
                    .gap_1p5()
                    .child(file_icon.with_size(px(14.)))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .overflow_hidden()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .text_color(if selected {
                                        cx.theme().foreground
                                    } else {
                                        surfaces.soft
                                    })
                                    .when(selected, |d| d.font_weight(FontWeight::MEDIUM))
                                    .child(name.to_owned()),
                            )
                            .when(!directory.is_empty(), |d| {
                                d.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(surfaces.sub)
                                        .child(directory.to_owned()),
                                )
                            }),
                    )
                    .map(|r| {
                        if let Some((add, del)) = stats {
                            r.child(
                                row()
                                    .flex_shrink_0()
                                    .gap_1()
                                    .text_xs()
                                    .font_family(MONO)
                                    .when(add > 0, |d| {
                                        d.child(
                                            div()
                                                .text_color(surfaces.positive)
                                                .child(format!("+{add}")),
                                        )
                                    })
                                    .when(del > 0, |d| {
                                        d.child(
                                            div()
                                                .text_color(surfaces.negative)
                                                .child(format!("−{del}")),
                                        )
                                    })
                                    .when(add == 0 && del == 0, |d| {
                                        d.child(
                                            div()
                                                .text_color(status_color)
                                                .child(file.status.to_string()),
                                        )
                                    }),
                            )
                        } else {
                            r.child(
                                div()
                                    .w(px(16.))
                                    .flex_shrink_0()
                                    .text_center()
                                    .font_family(MONO)
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_xs()
                                    .text_color(status_color)
                                    .child(file.status.to_string()),
                            )
                        }
                    }),
            )
            .when_some(workspace_id, |r, wid| {
                let wid = wid.to_owned();
                let target = file.clone();
                let is_staged = file.area == Area::Staged;
                let wid_discard = wid.clone();
                let target_discard = target.clone();
                r.child(
                    row()
                        .flex_shrink_0()
                        .gap_0p5()
                        .when(!is_staged, |actions| {
                            actions.child(
                                Button::new(("row-discard", index))
                                    .ghost()
                                    .xsmall()
                                    .size(px(22.))
                                    .rounded(px(6.))
                                    .opacity(0.65)
                                    .group_hover(row_group.clone(), |s| s.opacity(1.))
                                    .icon(
                                        Icon::new(Asset::Undo2)
                                            .with_size(px(12.))
                                            .text_color(surfaces.negative),
                                    )
                                    .tooltip("丢弃改动")
                                    .accessibility_label(format!("丢弃 · {}", file.path))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        cx.stop_propagation();
                                        s.click(
                                            Click::Form(Form::DiscardFiles(
                                                wid_discard.clone(),
                                                vec![target_discard.clone()],
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            Button::new(("row-stage", index))
                                .ghost()
                                .xsmall()
                                .size(px(22.))
                                .rounded(px(6.))
                                .opacity(0.75)
                                .group_hover(row_group, |s| s.opacity(1.))
                                .icon(
                                    Icon::new(if is_staged { Asset::Minus } else { Asset::Plus })
                                        .with_size(px(12.))
                                        .text_color(if is_staged {
                                            surfaces.sub
                                        } else {
                                            surfaces.positive
                                        }),
                                )
                                .tooltip(if is_staged {
                                    "取消暂存"
                                } else {
                                    "暂存此文件"
                                })
                                .accessibility_label(format!(
                                    "{} · {}",
                                    if is_staged { "取消暂存" } else { "暂存" },
                                    file.path
                                ))
                                .disabled(busy)
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    cx.stop_propagation();
                                    s.click(
                                        Click::Run(Command::Stage(wid.clone(), target.clone())),
                                        w,
                                        cx,
                                    );
                                })),
                        ),
                )
            })
    }

    fn review_preview(&self, file: &Change, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let v = &self.view;
        let (content, truncated) = patch_content(&v.patch);
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .mx_3p5()
            .mt_1()
            .rounded(px(11.))
            .overflow_hidden()
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.inset)
            .child(
                row()
                    .flex_shrink_0()
                    .h(px(38.))
                    .gap_2()
                    .px_3()
                    .border_b_1()
                    .border_color(surfaces.line)
                    .child(
                        Icon::new(Asset::FileDiff)
                            .with_size(px(14.))
                            .text_color(surfaces.sub),
                    )
                    .child(
                        div()
                            .id("review-path")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(surfaces.soft)
                            .tooltip({
                                let path = file.path.clone();
                                move |w, cx| Tooltip::new(path.clone()).build(w, cx)
                            })
                            .child(file.path.clone()),
                    )
                    .when_some(v.library.workspace(), |d, workspace| {
                        d.when(file.area != Area::Staged, |d| {
                            let wid = workspace.id.clone();
                            let target = file.clone();
                            d.child(
                                Button::new("discard-file")
                                    .ghost()
                                    .small()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .icon(
                                        Icon::new(Asset::Undo2)
                                            .with_size(px(13.))
                                            .text_color(surfaces.negative),
                                    )
                                    .tooltip("丢弃此文件的未暂存改动")
                                    .accessibility_label("丢弃文件改动")
                                    .disabled(self.is_processing())
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Form(Form::DiscardFiles(
                                                wid.clone(),
                                                vec![target.clone()],
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            self.button(
                                "stage-file",
                                if file.area == Area::Staged {
                                    "取消暂存"
                                } else {
                                    "暂存文件"
                                },
                                Click::Run(Command::Stage(workspace.id.clone(), file.clone())),
                                self.is_processing(),
                                cx,
                            )
                            .h(px(26.))
                            .px_2()
                            .rounded(px(7.))
                            .text_xs(),
                        )
                    })
                    .child(
                        Button::new("toggle-diff-wide")
                            .ghost()
                            .small()
                            .size(px(26.))
                            .rounded(px(7.))
                            .icon(Asset::Maximize2)
                            .tooltip("放大预览 Diff")
                            .accessibility_label("放大预览")
                            .on_click(
                                cx.listener(|s, _, w, cx| s.click(Click::ToggleDiffModal, w, cx)),
                            ),
                    ),
            )
            .child(
                col()
                    .id("patch")
                    .role(Role::Document)
                    .aria_label(format!("{} 的变更内容", file.path))
                    .aria_value(v.patch.clone())
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .when(!truncated, |d| d.mb(px(10.)))
                    .overflow_hidden()
                    .map(|body| {
                        if self.diff_modal_open && self.form.is_none() {
                            body.child(
                                col()
                                    .size_full()
                                    .items_center()
                                    .justify_center()
                                    .p_4()
                                    .child(hint("正在大视图中预览 · 按 Esc 返回", cx)),
                            )
                        } else if self.diff_loading {
                            body.child(hint("正在读取差异…", cx).p_3())
                        } else if let Some(preview) = &self.diff_preview {
                            body.child(
                                Diff::new(preview)
                                    .header_visible(false)
                                    .soft_wrap(true)
                                    .border_0()
                                    .size_full(),
                            )
                        } else {
                            // Mode changes, binary files and combined conflict diffs carry Git details outside unified hunks.
                            body.child(
                                scroll_edges::VerticalScroll::new(
                                    col()
                                        .id("patch-details")
                                        .p_3()
                                        .font_family(MONO)
                                        .text_size(rems(0.75))
                                        .child(content.to_owned()),
                                )
                                .flex_1(),
                            )
                        }
                    }),
            )
            .when(truncated, |d| {
                d.child(hint(crate::git::DIFF_LIMIT_NOTICE, cx).px_3().py_1())
            })
    }

    pub(super) fn review_diff_modal(
        &self,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let v = &self.view;
        let file = v.file.as_ref()?;
        let ordered: Vec<&Change> = [Area::Staged, Area::Working, Area::Untracked]
            .into_iter()
            .flat_map(|area| v.files.iter().filter(move |f| f.area == area))
            .collect();
        let total = ordered.len();
        let position = ordered.iter().position(|f| *f == file);
        let prev_file = position
            .filter(|_| total > 1)
            .map(|i| ordered[(i + total - 1) % total].clone());
        let next_file = position
            .filter(|_| total > 1)
            .map(|i| ordered[(i + 1) % total].clone());
        let stats = v.file_stats.get(file).copied();
        let (content, truncated) = patch_content(&v.patch);
        let accent = area_accent(file.area, surfaces);
        let dark = cx.theme().is_dark();
        let backdrop = Hsla::from(rgba(if dark { 0x050712a8 } else { 0x10182b52 }));
        let busy = self.is_processing() || self.tx.is_none();

        Some(
            div()
                .id("diff-modal-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_5()
                .bg(backdrop)
                .occlude()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|s, _, _, cx| {
                        s.set_diff_modal_open(false, cx);
                    }),
                )
                .child(
                    col()
                        .id("diff-modal-card")
                        .role(Role::Dialog)
                        .aria_label(format!("差异预览 · {}", file.path))
                        .w(relative(0.92))
                        .h(relative(0.90))
                        .max_w(px(1280.))
                        .min_w(px(520.))
                        .min_h(px(340.))
                        .rounded(px(14.))
                        .border_1()
                        .border_color(surfaces.line)
                        .bg(surfaces.floating)
                        .shadow(Surfaces::pane_shadow(cx))
                        .occlude()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            row()
                                .flex_shrink_0()
                                .h(px(46.))
                                .px_3p5()
                                .gap_2()
                                .rounded_t(px(13.))
                                .bg(surfaces.preview)
                                .border_b_1()
                                .border_color(surfaces.line)
                                .child(
                                    row()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py(px(2.))
                                        .gap_1()
                                        .rounded_full()
                                        .bg(accent.opacity(0.14))
                                        .child(div().size(px(6.)).rounded_full().bg(accent))
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(accent)
                                                .child(file.area.title()),
                                        ),
                                )
                                .child(
                                    Icon::new(Asset::FileDiff)
                                        .with_size(px(15.))
                                        .text_color(surfaces.sub),
                                )
                                .child(
                                    div()
                                        .id("diff-modal-path")
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_family(MONO)
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(cx.theme().foreground)
                                        .tooltip({
                                            let path = file.path.clone();
                                            move |w, cx| Tooltip::new(path.clone()).build(w, cx)
                                        })
                                        .child(file.path.clone()),
                                )
                                .when_some(stats, |r, (add, del)| {
                                    r.child(
                                        row()
                                            .flex_shrink_0()
                                            .gap_1()
                                            .text_xs()
                                            .font_family(MONO)
                                            .when(add > 0, |d| {
                                                d.child(
                                                    div()
                                                        .text_color(surfaces.positive)
                                                        .child(format!("+{add}")),
                                                )
                                            })
                                            .when(del > 0, |d| {
                                                d.child(
                                                    div()
                                                        .text_color(surfaces.negative)
                                                        .child(format!("−{del}")),
                                                )
                                            }),
                                    )
                                })
                                .when_some(position.filter(|_| total > 0), |r, idx| {
                                    r.child(
                                        row()
                                            .flex_shrink_0()
                                            .gap_0p5()
                                            .px_1()
                                            .rounded(px(8.))
                                            .bg(surfaces.inset)
                                            .border_1()
                                            .border_color(surfaces.line)
                                            .child(
                                                Button::new("diff-modal-prev")
                                                    .ghost()
                                                    .xsmall()
                                                    .size(px(24.))
                                                    .rounded(px(6.))
                                                    .icon(IconName::ChevronLeft)
                                                    .tooltip("上一个文件")
                                                    .accessibility_label("上一个文件")
                                                    .disabled(prev_file.is_none() || busy)
                                                    .when_some(prev_file, |b, prev| {
                                                        b.on_click(cx.listener(
                                                            move |s, _, w, cx| {
                                                                s.click(
                                                                    Click::SelectFile(prev.clone()),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    }),
                                            )
                                            .child(
                                                div()
                                                    .px_1()
                                                    .text_xs()
                                                    .font_family(MONO)
                                                    .text_color(surfaces.sub)
                                                    .child(format!("{} / {total}", idx + 1)),
                                            )
                                            .child(
                                                Button::new("diff-modal-next")
                                                    .ghost()
                                                    .xsmall()
                                                    .size(px(24.))
                                                    .rounded(px(6.))
                                                    .icon(IconName::ChevronRight)
                                                    .tooltip("下一个文件")
                                                    .accessibility_label("下一个文件")
                                                    .disabled(next_file.is_none() || busy)
                                                    .when_some(next_file, |b, next| {
                                                        b.on_click(cx.listener(
                                                            move |s, _, w, cx| {
                                                                s.click(
                                                                    Click::SelectFile(next.clone()),
                                                                    w,
                                                                    cx,
                                                                );
                                                            },
                                                        ))
                                                    }),
                                            ),
                                    )
                                })
                                .when_some(v.library.workspace(), |r, workspace| {
                                    let wid = workspace.id.clone();
                                    let target = file.clone();
                                    let is_staged = file.area == Area::Staged;
                                    r.child(div().w(px(1.)).h(px(18.)).bg(surfaces.line))
                                        .when(!is_staged, |d| {
                                            let wid_discard = wid.clone();
                                            let target_discard = target.clone();
                                            d.child(
                                                Button::new("diff-modal-discard")
                                                    .ghost()
                                                    .small()
                                                    .h(px(28.))
                                                    .px_2()
                                                    .rounded(px(7.))
                                                    .tooltip("丢弃此文件的未暂存改动")
                                                    .accessibility_label("丢弃文件改动")
                                                    .disabled(busy)
                                                    .child(
                                                        row()
                                                            .gap_1()
                                                            .text_xs()
                                                            .text_color(surfaces.negative)
                                                            .child(
                                                                Icon::new(Asset::Undo2)
                                                                    .with_size(px(13.)),
                                                            )
                                                            .child("丢弃"),
                                                    )
                                                    .on_click(cx.listener(move |s, _, w, cx| {
                                                        s.click(
                                                            Click::Form(Form::DiscardFiles(
                                                                wid_discard.clone(),
                                                                vec![target_discard.clone()],
                                                            )),
                                                            w,
                                                            cx,
                                                        );
                                                    })),
                                            )
                                        })
                                        .child(
                                            self.button(
                                                "diff-modal-stage",
                                                if is_staged {
                                                    "取消暂存"
                                                } else {
                                                    "暂存文件"
                                                },
                                                Click::Run(Command::Stage(wid, target)),
                                                busy,
                                                cx,
                                            )
                                            .h(px(28.))
                                            .px_2p5()
                                            .rounded(px(7.))
                                            .text_xs()
                                            .when(!is_staged, |b| b.primary()),
                                        )
                                })
                                .child(
                                    Button::new("diff-modal-close")
                                        .ghost()
                                        .small()
                                        .size(px(28.))
                                        .rounded(px(7.))
                                        .icon(Asset::X)
                                        .tooltip("关闭预览（Esc）")
                                        .accessibility_label("关闭放大预览")
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.set_diff_modal_open(false, cx);
                                        })),
                                ),
                        )
                        .child(
                            col()
                                .id("diff-modal-patch")
                                .role(Role::Document)
                                .aria_label(format!("{} 的变更内容", file.path))
                                .aria_value(v.patch.clone())
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .when(!truncated, |d| d.mb(px(13.)))
                                .overflow_hidden()
                                .map(|body| {
                                    if self.diff_loading {
                                        body.child(hint("正在读取差异…", cx).p_4())
                                    } else if let Some(preview) = &self.diff_preview {
                                        body.child(
                                            Diff::new(preview)
                                                .header_visible(false)
                                                .soft_wrap(true)
                                                .size_full(),
                                        )
                                    } else {
                                        body.child(
                                            scroll_edges::VerticalScroll::new(
                                                col()
                                                    .id("diff-modal-patch-details")
                                                    .p_4()
                                                    .font_family(MONO)
                                                    .text_size(rems(0.8125))
                                                    .child(content.to_owned()),
                                            )
                                            .flex_1(),
                                        )
                                    }
                                }),
                        )
                        .when(truncated, |d| {
                            d.child(
                                hint(crate::git::DIFF_LIMIT_NOTICE, cx)
                                    .px_4()
                                    .py_1p5()
                                    .border_t_1()
                                    .border_color(surfaces.line),
                            )
                        }),
                ),
        )
    }
}

fn patch_content(patch: &str) -> (&str, bool) {
    match patch.rsplit_once('\n') {
        Some((content, crate::git::DIFF_LIMIT_NOTICE)) => (content, true),
        _ => (patch, false),
    }
}
