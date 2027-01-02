use super::*;
use crate::git::Change;
use gpui::{
    ClipboardItem,
    assets::IconName as Asset,
    component::{
        diff::{Diff, DiffFile, DiffParseOptions, DiffState},
        popover::Popover,
        scroll::ScrollableElement,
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

const BRANCH_MENU_MAX_HEIGHT: f32 = 320.;
const BRANCH_MENU_MIN_WIDTH: f32 = 220.;
const BRANCH_MENU_MAX_WIDTH: f32 = 360.;

#[derive(Clone, Debug, PartialEq, Eq)]
struct BranchMenuSections {
    local: Vec<String>,
    remote: Vec<crate::git::RemoteBranch>,
}

fn branch_menu_sections(
    local_branches: &[String],
    remote_branches: &[crate::git::RemoteBranch],
) -> BranchMenuSections {
    let local_set: HashSet<&str> = local_branches.iter().map(String::as_str).collect();
    let mut seen_remote: HashSet<&str> = HashSet::new();
    let remote = remote_branches
        .iter()
        .filter(|rb| {
            !local_set.contains(rb.name.as_str()) && seen_remote.insert(rb.full_name.as_str())
        })
        .cloned()
        .collect();
    BranchMenuSections {
        local: local_branches.to_vec(),
        remote,
    }
}

fn populate_review_branch_menu(
    mut menu: PopupMenu,
    current: &str,
    sections: &BranchMenuSections,
    on_local: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    on_remote: impl Fn(String, &mut Window, &mut App) + Clone + 'static,
    on_new: impl Fn(&mut Window, &mut App) + 'static,
) -> PopupMenu {
    menu = menu
        .check_side(Side::Right)
        .scrollable(true)
        .min_w(px(BRANCH_MENU_MIN_WIDTH))
        .max_w(px(BRANCH_MENU_MAX_WIDTH))
        .max_h(px(BRANCH_MENU_MAX_HEIGHT));
    if !sections.local.is_empty() {
        for branch in &sections.local {
            let is_current = branch == current;
            let mut item = PopupMenuItem::new(branch.clone())
                .icon(Asset::GitBranch)
                .checked(is_current);
            if !is_current {
                let target = branch.clone();
                let on_local = on_local.clone();
                item = item.on_click(move |_, w, cx| on_local(target.clone(), w, cx));
            }
            menu = menu.item(item);
        }
    }
    if !sections.remote.is_empty() {
        if !sections.local.is_empty() {
            menu = menu.separator();
        }
        for remote in &sections.remote {
            let target = remote.full_name.clone();
            let on_remote = on_remote.clone();
            menu = menu.item(
                PopupMenuItem::new(remote.full_name.clone())
                    .icon(Asset::Globe)
                    .on_click(move |_, w, cx| on_remote(target.clone(), w, cx)),
            );
        }
    }
    if !sections.local.is_empty() || !sections.remote.is_empty() {
        menu = menu.separator();
    }
    menu.item(
        PopupMenuItem::new(t("New Branch…", "新建分支…"))
            .icon(Asset::Plus)
            .on_click(move |_, w, cx| on_new(w, cx)),
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewMenuAction {
    Fetch,
    StageAll,
    UnstageAll,
    StageCurrentFile,
    UnstageCurrentFile,
    DiscardCurrentFile,
    Commit,
    UndoLastCommit,
    Refresh,
}

fn review_action_icon(action: ReviewMenuAction) -> Asset {
    match action {
        ReviewMenuAction::Fetch => Asset::CloudDownload,
        ReviewMenuAction::StageAll => Asset::ListPlus,
        ReviewMenuAction::UnstageAll => Asset::ListMinus,
        ReviewMenuAction::StageCurrentFile => Asset::FilePlus,
        ReviewMenuAction::UnstageCurrentFile => Asset::FileMinus,
        ReviewMenuAction::DiscardCurrentFile => Asset::FileX,
        ReviewMenuAction::Commit => Asset::CircleCheck,
        ReviewMenuAction::UndoLastCommit => Asset::Undo2,
        ReviewMenuAction::Refresh => Asset::RotateCw,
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

    fn select_review_area(&mut self, area: Area, cx: &mut Context<Self>) {
        if self.review_area != area {
            self.review_area = area;
            self.panels
                .file_scroll
                .scroll_to_item(0, ScrollStrategy::Top);
            cx.notify();
        }
    }

    fn active_review_area(&self) -> Area {
        if self.view.files.iter().any(|f| f.area == self.review_area) {
            return self.review_area;
        }
        for area in [Area::Working, Area::Staged, Area::Untracked] {
            if self.view.files.iter().any(|f| f.area == area) {
                return area;
            }
        }
        self.review_area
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
            self.push_notice(
                notices::NoticeLevel::Info,
                t(
                    "No changes in the current workspace to generate a commit message",
                    "当前工作区没有可生成提交说明的变更",
                ),
                cx,
            );
            return;
        }
        let agents = self.commit_message_agents();
        if agents.is_empty() {
            self.push_notice(
                notices::NoticeLevel::Warning,
                t(
                    "Enable at least one available AI provider in Settings first",
                    "请先在设置中启用至少一个可用的 AI 供应商",
                ),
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
                            .update(cx, |input, cx| input.set_value(text, w, cx));
                        let scope_label = match generated.scope_label {
                            "已暂存变更" => t("staged changes", "已暂存变更"),
                            "工作区变更" => t("working tree changes", "工作区变更"),
                            other => other,
                        };
                        s.push_notice_titled(
                            notices::NoticeLevel::Success,
                            t("AI Commit Message", "AI 提交说明"),
                            tf!(
                                "Generated commit message with {} from {}",
                                "已由 {} 基于{}生成提交说明",
                                generated.agent.name(),
                                scope_label
                            ),
                            cx,
                        );
                    }
                    Err(err) => {
                        s.push_notice_titled(
                            notices::NoticeLevel::Error,
                            t("AI Commit Message", "AI 提交说明"),
                            tf!(
                                "Failed to generate commit message ({err:#})",
                                "生成提交说明失败（{err:#}）"
                            ),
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
            .unwrap_or_else(|| t("No provider enabled", "未启用供应商"));
        let tip = if generating {
            t(
                "Analyzing changes and generating commit message with AI…",
                "正在使用 AI 分析变更并生成提交说明…",
            )
            .to_owned()
        } else if self.view.files.is_empty() {
            t(
                "No changes in the current workspace to analyze",
                "当前工作区没有可分析的变更",
            )
            .to_owned()
        } else if agents.is_empty() {
            t(
                "Enable an available AI provider in Settings first",
                "请先在设置中启用可用的 AI 供应商",
            )
            .to_owned()
        } else {
            tf!(
                "Generate commit message from current changes using {provider_hint}",
                "使用 {provider_hint} 根据当前变更自动生成提交说明"
            )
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
                t("Generating commit message", "正在生成提交说明")
            } else {
                t("Generate commit message with AI", "AI 生成提交说明")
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
                        t("Generating…", "生成中…")
                    } else {
                        t("AI Generate", "AI 生成")
                    }),
            )
            .on_click(cx.listener(|s, _, w, cx| s.generate_commit_message(w, cx)))
    }

    pub(super) fn submit_review_commit(
        &mut self,
        wid: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_processing() || self.tx.is_none() {
            return;
        }
        let has_staged = self.view.files.iter().any(|f| f.area == Area::Staged);
        if !has_staged {
            self.push_notice(
                notices::NoticeLevel::Error,
                t(
                    "No staged changes. Stage files first.",
                    "没有已暂存的改动，请先暂存文件",
                ),
                cx,
            );
            return;
        }
        let message = self.review_message.read(cx).value().to_string();
        if message.trim().is_empty() {
            self.push_notice(
                notices::NoticeLevel::Error,
                t("Please enter a commit message", "请输入提交说明"),
                cx,
            );
            self.review_message.focus_handle(cx).focus(w, cx);
            return;
        }
        self.run(Command::QuickCommit(wid, message), cx);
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

    pub(super) fn diff(&self, viewport_h: f32, cx: &Context<Self>) -> Div {
        let compact = viewport_h < 680.;
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let workspace_id = self.view.library.workspace().map(|w| w.id.as_str());
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .child(self.review_header(workspace_id, &surfaces, cx))
            .map(|panel| self.review_changes(panel, viewport_h, workspace_id, &surfaces, cx))
            .when_some(workspace_id, |panel, wid| {
                panel.child(self.review_commit_controls(wid, compact, &surfaces, cx))
            })
    }

    fn review_header(
        &self,
        workspace_id: Option<&str>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let unique_changes = self.view.files.chunk_by(|a, b| a.path == b.path).count();
        row()
            .flex_shrink_0()
            .px_3p5()
            .pt_3()
            .pb_2()
            .gap_1p5()
            .child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t("Changes", "变更")),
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
            .children(workspace_id.map(|wid| self.review_branch_button(wid, surfaces, cx)))
            .child(div().flex_1())
            .when_some(workspace_id, |d, wid| {
                d.children(self.review_sync_buttons(wid, surfaces, cx))
            })
            .child(
                Button::new("review-refresh")
                    .ghost()
                    .small()
                    .size(px(26.))
                    .rounded(px(7.))
                    .icon(Asset::RefreshCw)
                    .tooltip(t(
                        "Refresh changes and fetch remote updates",
                        "刷新变更并获取远端更新",
                    ))
                    .accessibility_label(t(
                        "Refresh changes and fetch remote updates",
                        "刷新变更并获取远端更新",
                    ))
                    .disabled(self.is_processing() || self.tx.is_none())
                    .on_click(cx.listener(|s, _, w, cx| {
                        s.click(Click::Run(Command::RefreshGit), w, cx);
                        s.maybe_auto_fetch_git(true, cx);
                    })),
            )
            .child(self.review_actions(workspace_id, cx))
            .child(self.panel_expand_button("review-panel-expand", 26., 7., surfaces, cx))
    }

    fn review_branch_button(
        &self,
        wid: &str,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let wid = wid.to_owned();
        let weak = cx.weak_entity();
        let sections = branch_menu_sections(&self.view.branches, &self.view.remote_branches);
        let current = self.view.branch.clone();
        let branch_label = if current.is_empty() {
            t("Branch", "分支").to_owned()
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
            .tooltip(tf!(
                "Switch branch · Current {branch_label}",
                "切换分支 · 当前 {branch_label}"
            ))
            .accessibility_label(tf!(
                "Switch branch · {branch_label}",
                "切换分支 · {branch_label}"
            ))
            .child(
                row()
                    .gap_1()
                    .text_xs()
                    .font_family(mono_font(cx))
                    .text_color(surfaces.soft)
                    .child(Icon::new(Asset::GitBranch).with_size(px(12.)))
                    .child(div().max_w(px(96.)).truncate().child(branch_label))
                    .child(Icon::new(Asset::ChevronDown).with_size(px(11.))),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |menu, _, _| {
                let wid_local = wid.clone();
                let weak_local = weak.clone();
                let wid_remote = wid.clone();
                let weak_remote = weak.clone();
                let wid_new = wid.clone();
                let weak_new = weak.clone();
                populate_review_branch_menu(
                    menu,
                    &current,
                    &sections,
                    move |target, w, cx| {
                        let _ = weak_local.update(cx, |s, cx| {
                            s.click(
                                Click::Run(Command::CheckoutBranch(
                                    wid_local.clone(),
                                    target,
                                    false,
                                )),
                                w,
                                cx,
                            )
                        });
                    },
                    move |target, w, cx| {
                        let _ = weak_remote.update(cx, |s, cx| {
                            s.click(
                                Click::Run(Command::CheckoutRemoteBranch(
                                    wid_remote.clone(),
                                    target,
                                )),
                                w,
                                cx,
                            )
                        });
                    },
                    move |w, cx| {
                        let _ = weak_new.update(cx, |s, cx| {
                            s.click(Click::Form(Form::NewBranch(wid_new.clone())), w, cx)
                        });
                    },
                )
            })
    }

    fn review_sync_buttons(
        &self,
        wid: &str,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> [Button; 2] {
        let v = &self.view;
        let upstream = v.sync.upstream.as_deref();
        let behind = v.sync.behind;
        let ahead = v.sync.ahead;
        let fetching = self.review_fetching.as_ref() == v.work_dir.as_ref() && v.work_dir.is_some();
        let pulling = matches!(self.pending_command, Some(PendingCommand::GitPull));
        let pushing = matches!(self.pending_command, Some(PendingCommand::GitPush));
        let pull_tooltip = if pulling {
            t("Pulling from remote…", "正在拉取远端…").into()
        } else {
            match (upstream, behind, fetching) {
                (Some(u), n, _) if n > 0 => {
                    if is_zh() {
                        format!("有 {n} 个远端提交待拉取（{u} · git pull --ff-only）")
                    } else if n == 1 {
                        format!("1 remote commit to pull ({u} · git pull --ff-only)")
                    } else {
                        format!("{n} remote commits to pull ({u} · git pull --ff-only)")
                    }
                }
                (Some(u), _, true) => {
                    tf!("Fetching remote updates ({u})…", "正在获取远端更新（{u}）…")
                }
                (Some(u), _, false) => tf!(
                    "Pull from remote (up to date with {u} · git pull --ff-only)",
                    "拉取远端（已与 {u} 同步 · git pull --ff-only）"
                ),
                (None, _, true) => t("Checking for remote updates…", "正在检查远端更新…").into(),
                (None, _, false) => t(
                    "Pull from remote (no upstream configured · git pull --ff-only)",
                    "拉取远端（当前分支未关联上游 · git pull --ff-only）",
                )
                .into(),
            }
        };
        let push_tooltip = if pushing {
            t("Pushing to remote…", "正在推送到远端…").into()
        } else {
            match (upstream, ahead) {
                (Some(u), n) if n > 0 => {
                    if is_zh() {
                        format!("有 {n} 个本地提交待推送（{u} · git push）")
                    } else if n == 1 {
                        format!("1 local commit to push ({u} · git push)")
                    } else {
                        format!("{n} local commits to push ({u} · git push)")
                    }
                }
                (None, n) if n > 0 => {
                    if is_zh() {
                        format!("有 {n} 个本地提交尚未推送到远端（当前分支未关联上游 · git push）")
                    } else if n == 1 {
                        "1 local commit not pushed (no upstream configured · git push)".to_owned()
                    } else {
                        format!("{n} local commits not pushed (no upstream configured · git push)")
                    }
                }
                (Some(u), _) => tf!(
                    "Push to remote (up to date with {u} · git push)",
                    "推送到远端（已与 {u} 同步 · git push）"
                ),
                (None, _) => t(
                    "Push to remote (no upstream configured · git push)",
                    "推送到远端（当前分支未关联上游 · git push）",
                )
                .into(),
            }
        };
        let busy = self.is_processing() || self.tx.is_none();
        let sync_btn = |id: &'static str,
                        tooltip: String,
                        icon: Asset,
                        count: usize,
                        loading: bool,
                        action: Click| {
            let has_pending = count > 0;
            let highlight = has_pending || loading;
            Button::new(id)
                .ghost()
                .small()
                .h(px(26.))
                .when(has_pending, |b| b.px_1p5())
                .when(!has_pending, |b| b.w(px(26.)))
                .when(highlight, |b| {
                    b.bg(surfaces.tint)
                        .border_1()
                        .border_color(surfaces.accent_edge)
                })
                .rounded(px(7.))
                .disabled(busy)
                .accessibility_label(tooltip.clone())
                .tooltip(tooltip)
                .child(
                    row()
                        .justify_center()
                        .gap(px(2.))
                        .text_color(if highlight {
                            cx.theme().ring
                        } else {
                            surfaces.soft
                        })
                        .child(if loading {
                            Spinner::new()
                                .xsmall()
                                .color(cx.theme().ring)
                                .into_any_element()
                        } else {
                            Icon::new(icon)
                                .with_size(px(if has_pending { 13. } else { 14. }))
                                .into_any_element()
                        })
                        .when(has_pending, |r| {
                            r.child(
                                div()
                                    .font_family(mono_font(cx))
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(count.to_string()),
                            )
                        }),
                )
                .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
        };
        [
            sync_btn(
                "review-pull",
                pull_tooltip,
                Asset::ArrowDown,
                behind,
                pulling,
                Click::Run(Command::GitPull(wid.to_owned())),
            ),
            sync_btn(
                "review-push",
                push_tooltip,
                Asset::ArrowUp,
                ahead,
                pushing,
                Click::Run(Command::GitPush(wid.to_owned())),
            ),
        ]
    }

    fn review_actions(&self, workspace_id: Option<&str>, cx: &Context<Self>) -> impl IntoElement {
        let v = &self.view;
        let has_staged = v.files.iter().any(|f| f.area == Area::Staged);
        let has_unstaged = v.files.iter().any(|f| f.area != Area::Staged);
        let can_undo_commit = v.can_undo_commit;
        let workspace_id = workspace_id.map(str::to_owned);
        let selected_file = v.file.clone();
        let weak = cx.weak_entity();
        Button::new("review-actions")
            .ghost()
            .small()
            .size(px(26.))
            .rounded(px(7.))
            .icon(Asset::Ellipsis)
            .tooltip(t("Change actions", "变更操作"))
            .accessibility_label(t("Change actions", "变更操作"))
            .disabled(self.is_processing() || self.tx.is_none())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                if let Some(wid) = &workspace_id {
                    let wid_fetch = wid.clone();
                    let weak_fetch = weak.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t(
                            "Fetch Remote Updates (git fetch)",
                            "获取远端更新（git fetch）",
                        ))
                        .icon(review_action_icon(ReviewMenuAction::Fetch))
                        .on_click(move |_, w, cx| {
                            let _ = weak_fetch.update(cx, |s, cx| {
                                s.click(Click::Run(Command::GitFetch(wid_fetch.clone())), w, cx)
                            });
                        }),
                    );
                    if has_unstaged {
                        let wid = wid.clone();
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t("Stage All Changes", "暂存全部变更"))
                                .icon(review_action_icon(ReviewMenuAction::StageAll))
                                .on_click(move |_, w, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.click(Click::Run(Command::StageAll(wid.clone())), w, cx)
                                    });
                                }),
                        );
                    }
                    if has_staged {
                        let wid = wid.clone();
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t("Unstage All Changes", "取消全部暂存"))
                                .icon(review_action_icon(ReviewMenuAction::UnstageAll))
                                .on_click(move |_, w, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.click(Click::Run(Command::UnstageAll(wid.clone())), w, cx)
                                    });
                                }),
                        );
                    }
                }
                if let (Some(wid), Some(file)) = (&workspace_id, &selected_file) {
                    let (label, icon) = if file.area == Area::Staged {
                        (
                            t("Unstage Current File", "取消暂存当前文件"),
                            review_action_icon(ReviewMenuAction::UnstageCurrentFile),
                        )
                    } else {
                        (
                            t("Stage Current File", "暂存当前文件"),
                            review_action_icon(ReviewMenuAction::StageCurrentFile),
                        )
                    };
                    let wid_stage = wid.clone();
                    let file_stage = file.clone();
                    let weak_stage = weak.clone();
                    menu = menu.item(PopupMenuItem::new(label).icon(icon).on_click(
                        move |_, w, cx| {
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
                        },
                    ));
                    if file.area != Area::Staged {
                        let wid_discard = wid.clone();
                        let file_discard = file.clone();
                        let weak_discard = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t(
                                "Discard Current File Changes",
                                "丢弃当前文件改动",
                            ))
                            .icon(review_action_icon(ReviewMenuAction::DiscardCurrentFile))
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
                    let wid_commit = wid.clone();
                    let weak_commit = weak.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(t("Commit", "提交"))
                            .icon(review_action_icon(ReviewMenuAction::Commit))
                            .on_click(move |_, w, cx| {
                                let _ = weak_commit.update(cx, |s, cx| {
                                    s.submit_review_commit(wid_commit.clone(), w, cx);
                                });
                            }),
                    );
                    if can_undo_commit {
                        let wid_undo = wid.clone();
                        let weak_undo = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(t("Undo Last Commit", "撤销最近一次提交"))
                                .icon(review_action_icon(ReviewMenuAction::UndoLastCommit))
                                .on_click(move |_, w, cx| {
                                    let _ = weak_undo.update(cx, |s, cx| {
                                        s.click(
                                            Click::Run(Command::UndoCommit(wid_undo.clone())),
                                            w,
                                            cx,
                                        );
                                    });
                                }),
                        );
                    }
                }
                let weak_refresh = weak.clone();
                menu.item(
                    PopupMenuItem::new(t("Refresh Changes", "刷新变更"))
                        .icon(review_action_icon(ReviewMenuAction::Refresh))
                        .on_click(move |_, w, cx| {
                            let _ = weak_refresh.update(cx, |s, cx| {
                                s.click(Click::Run(Command::RefreshGit), w, cx);
                                s.maybe_auto_fetch_git(true, cx);
                            });
                        }),
                )
            })
    }

    fn review_changes(
        &self,
        panel: Div,
        viewport_h: f32,
        workspace_id: Option<&str>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let v = &self.view;
        if v.files.is_empty() {
            return panel.child(col().flex_1().justify_center().items_center().gap_2().when(
                v.git_error.is_empty(),
                |d| {
                    d.child(
                        Icon::new(Asset::CircleCheck)
                            .with_size(px(26.))
                            .text_color(surfaces.positive),
                    )
                    .child(hint(t("Working tree clean", "工作树干净"), cx))
                },
            ));
        }
        let active_area = self.active_review_area();
        let groups: Vec<(Area, Vec<(usize, &Change)>)> =
            [Area::Staged, Area::Working, Area::Untracked]
                .into_iter()
                .filter_map(|area| {
                    let items: Vec<(usize, &Change)> = v
                        .files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.area == area)
                        .collect();
                    (!items.is_empty()).then_some((area, items))
                })
                .collect();
        let active_group = groups
            .iter()
            .find(|(area, _)| *area == active_area)
            .or_else(|| groups.first());
        let compact = viewport_h < 680.;
        let list_max_h = v.file.is_some().then(|| {
            let chrome_h = if compact { 320. } else { 360. };
            let middle_h = (viewport_h - chrome_h).max(180.);
            (middle_h * 0.38).clamp(112., 256.)
        });
        let card_border = if active_area == Area::Staged {
            surfaces.positive.opacity(0.32)
        } else {
            surfaces.line
        };

        let area_tabs = segmented_tabs("review-area-tabs", surfaces)
            .aria_label(t("Change groups", "变更分区"))
            .w_auto()
            .max_w_full()
            .flex_wrap()
            .children(groups.iter().enumerate().map(|(index, (area, items))| {
                let area = *area;
                let count = items.len();
                let selected = area == active_area;
                let accent = area_accent(area, surfaces);
                tab_item(
                    SharedString::from(format!("review-area-tab-{area:?}")),
                    selected,
                    surfaces,
                    cx,
                )
                .set_position(index + 1, groups.len())
                .accessibility_label(format!("{} ({count})", area.title()))
                .flex_auto()
                .when(selected && area == Area::Staged, |tab| {
                    tab.bg(accent.opacity(0.11))
                        .border_color(accent.opacity(0.32))
                        .text_color(accent)
                })
                .child(div().size(px(6.)).rounded_full().flex_shrink_0().bg(accent))
                .child(div().min_w_0().truncate().child(area.title()))
                .child(
                    div()
                        .flex_shrink_0()
                        .px_1p5()
                        .py(px(0.5))
                        .rounded_full()
                        .bg(accent.opacity(if selected { 0.18 } else { 0.11 }))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_family(mono_font(cx))
                        .text_color(accent)
                        .child(count.to_string()),
                )
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.select_review_area(area, cx);
                }))
            }));
        let tabs_bar = row()
            .flex_shrink_0()
            .flex_wrap()
            .items_center()
            .justify_between()
            .px_1p5()
            .py_1()
            .gap_1()
            .bg(surfaces.inset)
            .border_b_1()
            .border_color(surfaces.line)
            .child(area_tabs)
            .children(self.review_batch_actions(workspace_id, surfaces, cx));

        let files_card = active_group.map(|(area, items)| {
            let area = *area;
            let row_count = items.len();
            let item_indices: Vec<usize> = items.iter().map(|(i, _)| *i).collect();
            let wid = workspace_id.map(str::to_owned);
            let file_list =
                uniform_list(
                    "git-files",
                    row_count,
                    cx.processor(move |s, range: std::ops::Range<usize>, _, cx| {
                        let surfaces = Surfaces::for_mode(s.settings.appearance.frosted_glass, cx);
                        range
                            .filter_map(|slot| {
                                let file_index = *item_indices.get(slot)?;
                                let file = s.view.files.get(file_index)?;
                                Some(div().w_full().h(px(34.)).px_1().py(px(1.)).child(
                                    s.review_file(file_index, file, wid.as_deref(), &surfaces, cx),
                                ))
                            })
                            .collect()
                    }),
                )
                .track_scroll(&self.panels.file_scroll)
                .size_full()
                .min_h_0()
                .min_w_0();
            let list_body = div()
                .relative()
                .w_full()
                .min_w_0()
                .min_h_0()
                .py(px(3.))
                .map(|d| {
                    if let Some(max_h) = list_max_h {
                        let natural_h = row_count as f32 * 34. + 6.;
                        d.h(px(natural_h.min(max_h))).flex_shrink_0()
                    } else {
                        d.flex_1()
                    }
                })
                .child(file_list)
                .vertical_scrollbar(&self.panels.file_scroll);
            col()
                .id(SharedString::from(format!("review-group-{area:?}")))
                .mx_3()
                .mb_2()
                .when(list_max_h.is_some(), |c| c.flex_shrink_0())
                .when(list_max_h.is_none(), |c| c.flex_1().min_h_0())
                .rounded(px(11.))
                .border_1()
                .border_color(card_border)
                .bg(surfaces.preview)
                .overflow_hidden()
                .child(tabs_bar)
                .child(self.review_area_toolbar(area, items, workspace_id, surfaces, cx))
                .child(list_body)
        });

        panel
            .children(files_card)
            .when_some(v.file.as_ref(), |d, f| {
                d.child(self.review_preview(f, compact, surfaces, cx))
            })
    }

    fn review_batch_actions(
        &self,
        workspace_id: Option<&str>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let v = &self.view;
        let checked_items: Vec<Change> = v
            .files
            .iter()
            .filter(|f| self.review_selected.contains(*f))
            .cloned()
            .collect();
        (!checked_items.is_empty()).then(|| {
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
            let busy = self.is_processing() || self.tx.is_none();
            row()
                .flex_wrap()
                .items_center()
                .gap_1()
                .when_some(
                    workspace_id.filter(|_| !unstaged_paths.is_empty()),
                    |r, wid| {
                        let wid_stage = wid.to_owned();
                        let paths_stage = unstaged_paths.clone();
                        let count = paths_stage.len();
                        let wid_discard = wid.to_owned();
                        let files_discard = unstaged_files.clone();
                        r.child(
                            Button::new("batch-stage-checked")
                                .primary()
                                .xsmall()
                                .h(px(24.))
                                .px_2()
                                .rounded(px(6.))
                                .disabled(busy)
                                .label(tf!("Stage ({count})", "暂存 ({count})"))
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
                                .tooltip(t(
                                    "Discard selected unstaged changes",
                                    "批量丢弃选中的未暂存改动",
                                ))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(surfaces.negative)
                                        .child(tf!("Discard ({count})", "丢弃 ({count})")),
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
                    workspace_id.filter(|_| !staged_paths.is_empty()),
                    |r, wid| {
                        let wid_unstage = wid.to_owned();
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
                                .label(tf!("Unstage ({count})", "取消暂存 ({count})"))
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
                        .tooltip(t("Clear selection", "取消选择"))
                        .accessibility_label(t("Clear selection", "取消选择"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.clear_review_selection(cx);
                        })),
                )
        })
    }

    fn review_area_toolbar(
        &self,
        area: Area,
        group: &[(usize, &Change)],
        workspace_id: Option<&str>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let count = group.len();
        let checked_in_group = group
            .iter()
            .filter(|(_, f)| self.review_selected.contains(*f))
            .count();
        let all_checked = checked_in_group == count && count > 0;
        let group_paths: Vec<String> = group.iter().map(|(_, f)| f.path.clone()).collect();
        let bulk_action = workspace_id.map(|wid| {
            if area == Area::Staged {
                (
                    Asset::Minus,
                    t("Unstage All", "全部取消"),
                    t("Unstage all files in this group", "取消暂存本组全部文件"),
                    Command::UnstageBatch(wid.to_owned(), group_paths),
                )
            } else {
                (
                    Asset::Plus,
                    t("Stage All", "全部暂存"),
                    t("Stage all files in this group", "暂存本组全部文件"),
                    Command::StageBatch(wid.to_owned(), group_paths),
                )
            }
        });
        row()
            .h(px(30.))
            .flex_shrink_0()
            .px_2()
            .gap_1p5()
            .justify_between()
            .border_b_1()
            .border_color(surfaces.line.opacity(0.65))
            .child(
                row()
                    .gap_1p5()
                    .child(
                        Button::new(SharedString::from(format!("group-check-{area:?}")))
                            .ghost()
                            .xsmall()
                            .h(px(22.))
                            .px_1p5()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(all_checked, |b| b.bg(surfaces.tint))
                            .tooltip(if all_checked {
                                t("Deselect all in group", "取消全选本组")
                            } else {
                                t(
                                    "Select all in group (Shift+Click for range)",
                                    "全选本组（支持 Shift 连选）",
                                )
                            })
                            .child(
                                row()
                                    .gap_1p5()
                                    .child(check_box(
                                        if all_checked {
                                            CheckState::Checked
                                        } else {
                                            CheckState::Unchecked
                                        },
                                        surfaces,
                                        cx,
                                    ))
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
                                                surfaces.soft
                                            })
                                            .child(if all_checked {
                                                t("Deselect All", "取消全选")
                                            } else {
                                                t("Select All", "全选")
                                            }),
                                    ),
                            )
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.toggle_review_group(area, cx);
                            })),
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
                                .child(tf!(
                                    "{checked_in_group} selected",
                                    "已选 {checked_in_group}"
                                )),
                        )
                    }),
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
            })
    }

    fn review_commit_controls(
        &self,
        wid: &str,
        compact: bool,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let v = &self.view;
        let wid = wid.to_owned();
        let staged_count = v.files.iter().filter(|f| f.area == Area::Staged).count();
        let has_staged = staged_count > 0;
        let committing = matches!(self.pending_command, Some(PendingCommand::GitCommit));
        let commit_label = if committing {
            t("Committing…", "提交中…").to_owned()
        } else if has_staged {
            tf!("Commit ({staged_count})", "提交 ({staged_count})")
        } else {
            t("Commit", "提交").to_owned()
        };
        col()
            .flex_shrink_0()
            .px_3p5()
            .pt(px(if compact { 6. } else { 10. }))
            .pb(px(if compact { 10. } else { 14. }))
            .gap(px(if compact { 6. } else { 8. }))
            .when(!v.head.is_empty(), |d| {
                d.child(
                    row()
                        .w_full()
                        .min_w_0()
                        .items_center()
                        .gap_1p5()
                        .child(self.review_commit_history(surfaces, cx))
                        .when(v.can_undo_commit, |r| {
                            r.child(self.review_undo_commit_button(&wid, surfaces, cx))
                        }),
                )
            })
            .child(
                col()
                    .gap_1p5()
                    .child(
                        row()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                row()
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(surfaces.soft)
                                            .child(t("Commit Message", "提交说明")),
                                    )
                                    .when(has_staged || !v.files.is_empty(), |r| {
                                        r.child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(px(11.))
                                                .text_color(surfaces.mut_fg)
                                                .child(if has_staged {
                                                    t("· From staged changes", "· 基于已暂存变更")
                                                } else {
                                                    t(
                                                        "· From workspace changes",
                                                        "· 基于工作区变更",
                                                    )
                                                }),
                                        )
                                    }),
                            )
                            .child(self.ai_commit_button("review-ai-generate", cx)),
                    )
                    .child(
                        Textarea::new(&self.review_message)
                            .aria_label(t("Commit message", "审查提交说明"))
                            .disabled(self.is_processing() || self.review_ai_generating),
                    ),
            )
            .child(
                Button::new("review")
                    .ghost()
                    .w_full()
                    .h(px(if compact { 32. } else { 36. }))
                    .rounded(px(11.))
                    .bg(surfaces.tint)
                    .border_1()
                    .border_color(surfaces.accent_edge)
                    .disabled(self.is_processing() || self.tx.is_none())
                    .accessibility_label(if committing {
                        t("Committing", "正在提交")
                    } else {
                        t("Commit", "提交")
                    })
                    .tooltip(if committing {
                        t("Committing changes…", "正在提交更改…")
                    } else {
                        t("Commit staged changes", "提交当前已暂存的更改")
                    })
                    .child(
                        row()
                            .gap_2()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(if committing {
                                Spinner::new()
                                    .xsmall()
                                    .color(cx.theme().ring)
                                    .into_any_element()
                            } else {
                                Icon::new(Asset::GitCommitHorizontal)
                                    .with_size(px(16.))
                                    .text_color(cx.theme().ring)
                                    .into_any_element()
                            })
                            .child(commit_label),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.submit_review_commit(wid.clone(), w, cx);
                    })),
            )
    }

    fn review_undo_commit_button(
        &self,
        wid: &str,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Button {
        let wid = wid.to_owned();
        let undoing = matches!(self.pending_command, Some(PendingCommand::GitUndoCommit));
        let disabled = self.is_processing() || self.tx.is_none();
        Button::new("review-undo-commit")
            .ghost()
            .xsmall()
            .flex_shrink_0()
            .h(px(24.))
            .px_2()
            .rounded(px(7.))
            .bg(surfaces.over)
            .border_1()
            .border_color(surfaces.line)
            .disabled(disabled)
            .tooltip(if undoing {
                t("Undoing last commit…", "正在撤销最近一次提交…")
            } else {
                t(
                    "Undo last unpushed commit (keep changes staged and restore commit message)",
                    "撤销最近一次未推送的提交（保留改动到暂存区并回填提交说明）",
                )
            })
            .accessibility_label(if undoing {
                t("Undoing commit", "正在撤销提交")
            } else {
                t("Undo commit", "撤销提交")
            })
            .child(
                row()
                    .gap_1()
                    .text_xs()
                    .text_color(if undoing {
                        cx.theme().ring
                    } else {
                        surfaces.soft
                    })
                    .child(if undoing {
                        Spinner::new()
                            .xsmall()
                            .color(cx.theme().ring)
                            .into_any_element()
                    } else {
                        Icon::new(Asset::Undo2)
                            .with_size(px(12.))
                            .text_color(surfaces.soft)
                            .into_any_element()
                    })
                    .child(if undoing {
                        t("Undoing…", "撤销中…")
                    } else {
                        t("Undo Commit", "撤销提交")
                    }),
            )
            .on_click(cx.listener(move |s, _, w, cx| {
                s.click(Click::Run(Command::UndoCommit(wid.clone())), w, cx);
            }))
    }

    fn review_commit_history(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Popover {
        let v = &self.view;
        let commits = v.commits.clone();
        let popover_bg = cx.theme().popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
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
            .trigger_style(StyleRefinement::default().flex_1().min_w_0())
            .trigger(
                Button::new("review-head")
                    .ghost()
                    .xsmall()
                    .w_full()
                    .min_w_0()
                    .h(px(24.))
                    .px_1()
                    .rounded(px(6.))
                    .tooltip(tf!(
                        "{}\nClick to view recent commits",
                        "{}\n点击查看最近提交记录",
                        v.head
                    ))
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
            .content(move |_, window, cx| {
                let surfaces = Surfaces::new(cx);
                let max_h = (f32::from(window.viewport_size().height) - 220.).clamp(140., 320.);
                let mut list = col().p_3().gap_1p5().child(
                    row()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(surfaces.sub)
                                .child(t("Recent Commits", "最近提交记录")),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(surfaces.mut_fg)
                                .child(t("Click to copy hash", "点击复制哈希")),
                        ),
                );
                if commits.is_empty() {
                    list = list.child(hint(t("No commits yet", "暂无提交记录"), cx));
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
                                .on_click(move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(hash.clone()));
                                    notices::push_global_notice(
                                        notices::NoticeLevel::Success,
                                        tf!("Copied commit hash {hash}", "已复制提交哈希 {hash}"),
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
                                                .font_family(mono_font(cx))
                                                .font_weight(FontWeight::SEMIBOLD)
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
                                .child({
                                    let tip = format!(
                                        "{} · {}\n{}",
                                        commit.hash, commit.time, commit.subject
                                    );
                                    div()
                                        .id(("commit-history-subj", idx))
                                        .text_xs()
                                        .text_color(surfaces.soft)
                                        .truncate()
                                        .tooltip(move |w, cx| {
                                            Tooltip::new(tip.clone()).build(w, cx)
                                        })
                                        .child(commit.subject.clone())
                                }),
                        );
                    }
                }
                scroll_edges::VerticalScroll::new(list.id("commit-history-scroll"))
                    .scrollbar()
                    .max_h(px(max_h))
            })
    }

    fn show_review_file_menu(
        &mut self,
        file: Change,
        workspace_id: Option<String>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(work_dir) = self.view.work_dir.as_ref() else {
            return;
        };
        if file.path.is_empty() {
            return;
        }
        let full_path: Arc<std::path::Path> = work_dir.join(&file.path).into();
        let metadata = std::fs::metadata(&full_path).ok();
        let is_file = metadata.as_ref().is_some_and(|m| m.is_file());
        let is_dir = metadata.as_ref().is_some_and(|m| m.is_dir());
        let is_staged = file.area == Area::Staged;
        let busy = self.is_processing() || self.tx.is_none();
        let workspace = cx.weak_entity();

        self.show_menu_at(position, window, cx, move |mut menu| {
            let mut has_leading = false;
            if is_file {
                let preview_ws = workspace.clone();
                let preview_path = full_path.clone();
                menu = menu.item(
                    PopupMenuItem::new(t("Preview File", "预览文件"))
                        .icon(IconName::FileText)
                        .on_click(move |_, window, cx| {
                            let _ = preview_ws.update(cx, |s, cx| {
                                s.click(Click::SideTab(SideTab::Files), window, cx);
                                if let Some(tree) = &s.panels.files {
                                    tree.update(cx, |tree, cx| {
                                        tree.open_preview(preview_path.clone(), None, cx);
                                    });
                                }
                            });
                        }),
                );
                has_leading = true;
            }
            if let Some(wid) = workspace_id {
                let stage_ws = workspace.clone();
                let stage_wid = wid.clone();
                let stage_file = file.clone();
                menu = menu.item(
                    PopupMenuItem::new(if is_staged {
                        t("Unstage", "取消暂存")
                    } else {
                        t("Stage File", "暂存此文件")
                    })
                    .icon(if is_staged { Asset::Minus } else { Asset::Plus })
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        let _ = stage_ws.update(cx, |s, cx| {
                            s.click(
                                Click::Run(Command::Stage(stage_wid.clone(), stage_file.clone())),
                                window,
                                cx,
                            );
                        });
                    }),
                );
                if !is_staged {
                    let discard_ws = workspace.clone();
                    let discard_file = file.clone();
                    menu = menu.item(
                        PopupMenuItem::new(t("Discard Changes", "丢弃改动"))
                            .icon(Asset::Undo2)
                            .disabled(busy)
                            .on_click(move |_, window, cx| {
                                let _ = discard_ws.update(cx, |s, cx| {
                                    s.click(
                                        Click::Form(Form::DiscardFiles(
                                            wid.clone(),
                                            vec![discard_file.clone()],
                                        )),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                has_leading = true;
            }
            if has_leading {
                menu = menu.separator();
            }

            if is_file {
                file_tree::file_menu(menu, &full_path)
            } else if is_dir {
                file_tree::folder_menu(menu, &full_path, None, None)
            } else {
                let copy_path = dunce::simplified(&full_path).display().to_string();
                let mut menu = menu.item(
                    PopupMenuItem::new(t("Copy Path", "复制路径"))
                        .icon(Asset::Link)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_path.clone()));
                            notices::push_global_notice(
                                notices::NoticeLevel::Success,
                                t("Path copied to clipboard", "已复制路径到剪贴板"),
                                cx,
                            );
                        }),
                );
                if let Some(parent) = full_path
                    .parent()
                    .filter(|parent| parent.exists())
                    .map(std::path::Path::to_path_buf)
                {
                    menu = menu.separator().item(
                        PopupMenuItem::new(t("Open Containing Folder", "打开所在文件夹"))
                            .icon(Asset::FolderOpen)
                            .on_click(move |_, window, cx| {
                                let parent = parent.clone();
                                let task = cx.background_executor().spawn(async move {
                                    crate::file_preview::open_default(&parent)
                                });
                                window
                                    .spawn(cx, async move |cx| {
                                        if let Err(err) = task.await {
                                            let _ = cx.update(|_, cx| {
                                                notices::push_global_notice(
                                                    notices::NoticeLevel::Error,
                                                    tf!(
                                                        "Failed to open containing folder ({err:#})",
                                                        "打开所在文件夹失败（{err:#}）"
                                                    ),
                                                    cx,
                                                );
                                            });
                                        }
                                    })
                                    .detach();
                            }),
                    );
                }
                menu
            }
        });
    }

    fn review_file(
        &self,
        index: usize,
        file: &Change,
        workspace_id: Option<&str>,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let selected = self.view.file.as_ref() == Some(file);
        let checked = self.review_selected.contains(file);
        let file_for_check = file.clone();
        let file_for_menu = file.clone();
        let wid_for_menu = workspace_id.map(str::to_owned);
        let hover_bg = surfaces.over;
        let row_group = SharedString::from(format!("review-file-row-{index}"));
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
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    s.show_review_file_menu(
                        file_for_menu.clone(),
                        wid_for_menu.clone(),
                        event.position,
                        window,
                        cx,
                    );
                }),
            )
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
                        Tooltip::new(t(
                            "Check for batch actions (Shift+Click for range)",
                            "勾选以批量操作（按住 Shift 可连选）",
                        ))
                        .build(w, cx)
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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
            .child(self.review_file_button(index, file, surfaces, cx))
            .when_some(workspace_id, |r, wid| {
                r.child(self.review_file_actions(index, file, wid, row_group, surfaces, cx))
            })
    }

    fn review_file_button(
        &self,
        index: usize,
        file: &Change,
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
        let action = Click::SelectFile(file.clone());
        let file_label = format!("{} · {}", file.area.title(), file.path);
        let file_tooltip = file_label.clone();
        row()
            .id(("file", index))
            .role(Role::Button)
            .aria_label(file_label)
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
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
                            .font_family(mono_font(cx))
                            .when(add > 0, |d| {
                                d.child(
                                    div().text_color(surfaces.positive).child(format!("+{add}")),
                                )
                            })
                            .when(del > 0, |d| {
                                d.child(
                                    div().text_color(surfaces.negative).child(format!("−{del}")),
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
                            .font_family(mono_font(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_xs()
                            .text_color(status_color)
                            .child(file.status.to_string()),
                    )
                }
            })
    }

    fn review_file_actions(
        &self,
        index: usize,
        file: &Change,
        wid: &str,
        row_group: SharedString,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let busy = self.is_processing() || self.tx.is_none();
        let wid = wid.to_owned();
        let target = file.clone();
        let is_staged = file.area == Area::Staged;
        let wid_discard = wid.clone();
        let target_discard = target.clone();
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
                        .tooltip(t("Discard changes", "丢弃改动"))
                        .accessibility_label(tf!("Discard · {}", "丢弃 · {}", file.path))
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
                        t("Unstage", "取消暂存")
                    } else {
                        t("Stage file", "暂存此文件")
                    })
                    .accessibility_label(format!(
                        "{} · {}",
                        if is_staged {
                            t("Unstage", "取消暂存")
                        } else {
                            t("Stage", "暂存")
                        },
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
            )
    }

    fn review_preview(
        &self,
        file: &Change,
        compact: bool,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let v = &self.view;
        let (content, truncated) = patch_content(&v.patch);
        col()
            .flex_1()
            .min_h(px(if compact { 130. } else { 150. }))
            .min_w_0()
            .mx_3p5()
            .mt_1()
            .rounded(px(11.))
            .overflow_hidden()
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.inset)
            .child(self.review_preview_header(file, compact, surfaces, cx))
            .child(
                col()
                    .id("patch")
                    .accessibility_id("patch")
                    .role(Role::Document)
                    .aria_label(tf!("Changes in {}", "{} 的变更内容", file.path))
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
                                    .child(hint(
                                        t(
                                            "Previewing in expanded view · Press Esc to return",
                                            "正在大视图中预览 · 按 Esc 返回",
                                        ),
                                        cx,
                                    )),
                            )
                        } else if self.diff_loading {
                            body.child(hint(t("Loading diff…", "正在读取差异…"), cx).p_3())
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
                                        .font_family(mono_font(cx))
                                        .text_size(rems(0.75))
                                        .child(content.to_owned()),
                                )
                                .flex_1(),
                            )
                        }
                    }),
            )
            .when(truncated, |d| {
                d.child(
                    hint(
                        t("… Showing first 800 lines", crate::git::DIFF_LIMIT_NOTICE),
                        cx,
                    )
                    .px_3()
                    .py_1(),
                )
            })
    }

    fn review_preview_header(
        &self,
        file: &Change,
        compact: bool,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Div {
        let v = &self.view;
        row()
            .flex_shrink_0()
            .h(px(if compact { 34. } else { 38. }))
            .gap_2()
            .px_3()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                Icon::new(Asset::FileDiff)
                    .with_size(px(14.))
                    .text_color(surfaces.sub),
            )
            .child({
                let header_file = file.clone();
                let header_wid = v.library.workspace().map(|w| w.id.clone());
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
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            s.show_review_file_menu(
                                header_file.clone(),
                                header_wid.clone(),
                                event.position,
                                window,
                                cx,
                            );
                        }),
                    )
                    .child(file.path.clone())
            })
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
                            .tooltip(t(
                                "Discard unstaged changes to this file",
                                "丢弃此文件的未暂存改动",
                            ))
                            .accessibility_label(t("Discard file changes", "丢弃文件改动"))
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
                .child({
                    let is_staged = file.area == Area::Staged;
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
                    let icon = if is_staged { Asset::Minus } else { Asset::Plus };
                    let label = if is_staged {
                        t("Unstage", "取消暂存")
                    } else {
                        t("Stage File", "暂存文件")
                    };
                    let wid = workspace.id.clone();
                    let target = file.clone();
                    Button::new("stage-file")
                        .ghost()
                        .xsmall()
                        .h(px(22.))
                        .px_2()
                        .rounded(px(6.))
                        .bg(pill_bg)
                        .border_1()
                        .border_color(pill_border)
                        .disabled(self.is_processing())
                        .accessibility_label(label)
                        .tooltip(label)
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
                            s.click(
                                Click::Run(Command::Stage(wid.clone(), target.clone())),
                                w,
                                cx,
                            );
                        }))
                })
            })
            .when(self.connection.is_none() && self.view.file.is_some(), |d| {
                let file_path = self.view.file.as_ref().map(|f| f.path.clone()).unwrap_or_default();
                let weak_rev = cx.weak_entity();
                d.child(
                    Button::new("review-ask-ai-file")
                        .ghost()
                        .small()
                        .h(px(26.))
                        .px_1p5()
                        .rounded(px(7.))
                        .icon(
                            Icon::new(Asset::BotMessageSquare)
                                .with_size(px(14.))
                                .text_color(cx.theme().ring),
                        )
                        .tooltip(t(
                            "Ask current thread or a Bot to review this file",
                            "请当前对话/群聊或指定 Bot 复核此文件",
                        ))
                        .accessibility_label(t("Ask AI to review", "请 AI 复核"))
                        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, window, cx| {
                            let w_cur = weak_rev.clone();
                            let path_cur = file_path.clone();
                            menu = menu.item(
                                PopupMenuItem::new(t(
                                    "Insert into current chat / group",
                                    "发送到当前对话 / 群聊",
                                ))
                                .icon(Asset::MessageSquare)
                                .on_click(move |_, w, cx| {
                                    let prompt = tf!(
                                        "Please review @{path_cur} for edge cases and regression risks.",
                                        "请复核 @{path_cur} 的变更边界与潜在风险。"
                                    );
                                    let _ = w_cur.update(cx, |s, cx| {
                                        if let Some(gid) = s.view.library.active_group() {
                                            s.groups.input.update(cx, |input, cx| {
                                                input.set_value(prompt.clone(), w, cx);
                                                input.focus(w, cx);
                                            });
                                            s.ui_state.group_drafts.insert(gid, prompt);
                                        } else if let Some(slug) =
                                            s.view.library.session().map(|t| t.slug.clone())
                                        {
                                            s.chats.input.update(cx, |input, cx| {
                                                input.set_value(prompt.clone(), w, cx);
                                                input.focus(w, cx);
                                            });
                                            s.ui_state.set_draft(&slug, &prompt);
                                        }
                                        s.schedule_ui_state_save(cx);
                                        cx.notify();
                                    });
                                }),
                            );
                            let bots: Vec<(Uuid, String)> = weak_rev
                                .read_with(cx, |s, _| {
                                    s.view
                                        .library
                                        .global_bots
                                        .iter()
                                        .map(|b| (b.id, b.name.clone()))
                                        .collect()
                                })
                                .unwrap_or_default();
                            if !bots.is_empty() {
                                let w_sub = weak_rev.clone();
                                let path_sub = file_path.clone();
                                menu = menu.separator().submenu_with_icon(
                                    Some(Icon::new(Asset::Bot)),
                                    t("Consult Bot in Side Panel", "唤起 Bot 复核"),
                                    window,
                                    cx,
                                    move |mut sub, _, _| {
                                        for (bid, bname) in &bots {
                                            let bid = *bid;
                                            let w_bot = w_sub.clone();
                                            let path_bot = path_sub.clone();
                                            sub = sub.item(
                                                PopupMenuItem::new(format!("@{bname}"))
                                                    .icon(Asset::Bot)
                                                    .on_click(move |_, w, cx| {
                                                        let question = tf!(
                                                            "Please review @{path_bot} for edge cases and regression risks.",
                                                            "请复核 @{path_bot} 的变更边界与潜在风险。"
                                                        );
                                                        let _ = w_bot.update(cx, |s, cx| {
                                                            if let Some(slug) = s
                                                                .view
                                                                .library
                                                                .session()
                                                                .map(|t| t.slug.clone())
                                                            {
                                                                s.start_bot_consult(
                                                                    &slug, bid, question, w, cx,
                                                                );
                                                            } else if let Some(ws_id) = s
                                                                .view
                                                                .library
                                                                .workspace()
                                                                .map(|ws| ws.id.clone())
                                                            {
                                                                s.start_bot_chat_in_workspace(
                                                                    bid, ws_id, cx,
                                                                );
                                                            }
                                                        });
                                                    }),
                                            );
                                        }
                                        sub
                                    },
                                );
                            }
                            menu
                        }),
                )
            })
            .child(
                Button::new("toggle-diff-wide")
                    .ghost()
                    .small()
                    .size(px(26.))
                    .rounded(px(7.))
                    .icon(Asset::Maximize2)
                    .tooltip(t("Expand diff preview", "放大预览 Diff"))
                    .accessibility_label(t("Expand preview", "放大预览"))
                    .on_click(cx.listener(|s, _, w, cx| s.click(Click::ToggleDiffModal, w, cx))),
            )
    }

    pub(super) fn review_diff_modal(
        &self,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let v = &self.view;
        let file = v.file.as_ref()?;
        let (content, truncated) = patch_content(&v.patch);
        let dark = cx.theme().is_dark();
        let backdrop = Hsla::from(rgba(if dark { 0x050712a8 } else { 0x10182b52 }));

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
                        .aria_label(tf!("Diff preview · {}", "差异预览 · {}", file.path))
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
                        .child(self.review_modal_header(file, surfaces, cx))
                        .child(
                            col()
                                .id("diff-modal-patch")
                                .accessibility_id("diff-modal-patch")
                                .role(Role::Document)
                                .aria_label(tf!("Changes in {}", "{} 的变更内容", file.path))
                                .aria_value(v.patch.clone())
                                .flex_1()
                                .min_w_0()
                                .min_h_0()
                                .when(!truncated, |d| d.mb(px(13.)))
                                .overflow_hidden()
                                .map(|body| {
                                    if self.diff_loading {
                                        body.child(
                                            hint(t("Loading diff…", "正在读取差异…"), cx).p_4(),
                                        )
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
                                                    .font_family(mono_font(cx))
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
                                hint(
                                    t("… Showing first 800 lines", crate::git::DIFF_LIMIT_NOTICE),
                                    cx,
                                )
                                .px_4()
                                .py_1p5()
                                .border_t_1()
                                .border_color(surfaces.line),
                            )
                        })
                        .with_animation(
                            "diff-modal-card-enter",
                            Animation::new(Duration::from_millis(190)),
                            |el, t| {
                                let ease = 1. - (1. - t).powi(3);
                                el.mt(px(10. * (1. - ease))).opacity(ease)
                            },
                        ),
                )
                .with_animation(
                    "diff-modal-backdrop-enter",
                    Animation::new(Duration::from_millis(150)),
                    move |el, t| {
                        let ease = 1. - (1. - t).powi(3);
                        el.bg(backdrop.opacity(backdrop.a * ease))
                    },
                )
                .into_any_element(),
        )
    }

    fn review_modal_header(&self, file: &Change, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let v = &self.view;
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
        let accent = area_accent(file.area, surfaces);
        let busy = self.is_processing() || self.tx.is_none();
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
                    .font_family(mono_font(cx))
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
                        .font_family(mono_font(cx))
                        .when(add > 0, |d| {
                            d.child(div().text_color(surfaces.positive).child(format!("+{add}")))
                        })
                        .when(del > 0, |d| {
                            d.child(div().text_color(surfaces.negative).child(format!("−{del}")))
                        }),
                )
            })
            .when_some(position.filter(|_| total > 0), |r, idx| {
                r.child(
                    row()
                        .flex_shrink_0()
                        .gap_0p5()
                        .p(px(2.))
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .border_1()
                        .border_color(surfaces.line)
                        .child(
                            Button::new("diff-modal-prev")
                                .ghost()
                                .xsmall()
                                .size(px(22.))
                                .rounded(px(6.))
                                .icon(IconName::ChevronLeft)
                                .tooltip(t("Previous file", "上一个文件"))
                                .accessibility_label(t("Previous file", "上一个文件"))
                                .disabled(prev_file.is_none() || busy)
                                .when_some(prev_file, |b, prev| {
                                    b.on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(Click::SelectFile(prev.clone()), w, cx);
                                    }))
                                }),
                        )
                        .child(
                            div()
                                .px_1()
                                .text_xs()
                                .font_family(mono_font(cx))
                                .text_color(surfaces.sub)
                                .child(format!("{} / {total}", idx + 1)),
                        )
                        .child(
                            Button::new("diff-modal-next")
                                .ghost()
                                .xsmall()
                                .size(px(22.))
                                .rounded(px(6.))
                                .icon(IconName::ChevronRight)
                                .tooltip(t("Next file", "下一个文件"))
                                .accessibility_label(t("Next file", "下一个文件"))
                                .disabled(next_file.is_none() || busy)
                                .when_some(next_file, |b, next| {
                                    b.on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(Click::SelectFile(next.clone()), w, cx);
                                    }))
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
                                .tooltip(t(
                                    "Discard unstaged changes to this file",
                                    "丢弃此文件的未暂存改动",
                                ))
                                .accessibility_label(t("Discard file changes", "丢弃文件改动"))
                                .disabled(busy)
                                .child(
                                    row()
                                        .gap_1()
                                        .text_xs()
                                        .text_color(surfaces.negative)
                                        .child(Icon::new(Asset::Undo2).with_size(px(13.)))
                                        .child(t("Discard", "丢弃")),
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
                    .child({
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
                        let icon = if is_staged { Asset::Minus } else { Asset::Plus };
                        let label = if is_staged {
                            t("Unstage", "取消暂存")
                        } else {
                            t("Stage File", "暂存文件")
                        };
                        Button::new("diff-modal-stage")
                            .ghost()
                            .xsmall()
                            .h(px(24.))
                            .px_2()
                            .rounded(px(6.))
                            .bg(pill_bg)
                            .border_1()
                            .border_color(pill_border)
                            .disabled(busy)
                            .accessibility_label(label)
                            .tooltip(label)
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
                                s.click(
                                    Click::Run(Command::Stage(wid.clone(), target.clone())),
                                    w,
                                    cx,
                                );
                            }))
                    })
            })
            .child(
                Button::new("diff-modal-close")
                    .ghost()
                    .small()
                    .size(px(28.))
                    .rounded(px(7.))
                    .icon(Asset::X)
                    .tooltip(t("Close preview (Esc)", "关闭预览（Esc）"))
                    .accessibility_label(t("Close expanded preview", "关闭放大预览"))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.set_diff_modal_open(false, cx);
                    })),
            )
    }
}

fn patch_content(patch: &str) -> (&str, bool) {
    match patch.rsplit_once('\n') {
        Some((content, crate::git::DIFF_LIMIT_NOTICE)) => (content, true),
        _ => (patch, false),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BRANCH_MENU_MAX_HEIGHT, PopupMenu, branch_menu_sections, populate_review_branch_menu,
    };

    fn remote(full: &str) -> crate::git::RemoteBranch {
        let (remote, name) = full.split_once('/').unwrap();
        crate::git::RemoteBranch {
            full_name: full.to_owned(),
            remote: remote.to_owned(),
            name: name.to_owned(),
        }
    }

    #[test]
    fn branch_menu_sections_deduplicates_local_and_preserves_untracked_remotes() {
        let local = vec!["dev-scene4.6".to_owned(), "dev-scene4.7".to_owned()];
        let remotes = vec![
            remote("origin/dev-scene4.6"),
            remote("origin/fyjl-scene4.6"),
            remote("upstream/fyjl-scene4.6"),
            remote("origin/dev-scene4.7"),
            remote("origin/fyjl-scene4.6"),
        ];

        let sections = branch_menu_sections(&local, &remotes);
        assert_eq!(sections.local, local);
        assert_eq!(
            sections.remote,
            vec![
                remote("origin/fyjl-scene4.6"),
                remote("upstream/fyjl-scene4.6"),
            ]
        );
    }

    #[gpui::test]
    fn review_branch_menu_caps_height_and_renders_remote_branches(cx: &mut gpui::TestAppContext) {
        use gpui::{Context, Entity, IntoElement, ParentElement, Render, Styled, Window, div};
        use std::cell::RefCell;
        use std::rc::Rc;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });

        let local = vec!["dev-scene4.6".to_owned(), "dev-scene4.7".to_owned()];
        let mut remotes = vec![remote("origin/dev-scene4.6")];
        for i in 0..30 {
            remotes.push(remote(&format!("origin/fyjl-scene4.{i}")));
        }
        let sections = branch_menu_sections(&local, &remotes);
        assert_eq!(sections.remote.len(), 30);

        let menu_height = Rc::new(RefCell::new(0.0_f32));
        let tracked_height = menu_height.clone();

        struct MenuHarness {
            menu: Entity<PopupMenu>,
            height: Rc<RefCell<f32>>,
        }

        impl Render for MenuHarness {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let height = self.height.clone();
                div().relative().size_full().child(
                    div().relative().child(self.menu.clone()).child(
                        gpui::canvas(
                            move |bounds, _, _| {
                                *height.borrow_mut() = f32::from(bounds.size.height);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0()
                        .size_full(),
                    ),
                )
            }
        }

        let (_, cx) = cx.add_window_view(|window, cx| {
            let menu = PopupMenu::build(window, cx, |menu, _, _| {
                populate_review_branch_menu(
                    menu,
                    "dev-scene4.6",
                    &sections,
                    |_, _, _| {},
                    |_, _, _| {},
                    |_, _| {},
                )
            });
            MenuHarness {
                menu,
                height: tracked_height,
            }
        });
        cx.run_until_parked();

        let rendered_height = *menu_height.borrow();
        assert!(
            rendered_height > 0.0 && rendered_height <= BRANCH_MENU_MAX_HEIGHT + 24.0,
            "expected scrollable menu height to stay bounded near {BRANCH_MENU_MAX_HEIGHT}, got {rendered_height}"
        );
    }

    #[gpui::test]
    fn review_file_context_menu_opens_for_existing_video_and_deleted_files(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::{Area, Change, Workspace};
        use gpui::{point, px};

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let artifacts = root.path().join("artifacts");
        std::fs::create_dir(&artifacts).unwrap();
        std::fs::write(
            artifacts.join("seam-60.mp4"),
            b"\x00\x00\x00\x18ftypmp42\x00\x00\x00\x00mp42isom",
        )
        .unwrap();
        let unavailable_dir = root.path().join("no-backend");
        std::fs::write(&unavailable_dir, []).unwrap();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut workspace = Workspace::new(unavailable_dir, w, cx);
            workspace.error = None;
            workspace.view.work_dir = Some(root.path().to_path_buf());
            workspace
        });

        for file in [
            Change {
                path: "artifacts/seam-60.mp4".into(),
                area: Area::Staged,
                status: 'A',
            },
            Change {
                path: "artifacts/removed.txt".into(),
                area: Area::Working,
                status: 'D',
            },
        ] {
            workspace.update_in(cx, |ws, window, cx| {
                ws.context_menu = None;
                ws.show_review_file_menu(
                    file,
                    Some("ws-1".into()),
                    point(px(40.), px(40.)),
                    window,
                    cx,
                );
                assert!(ws.context_menu.is_some());
            });
        }
    }

    #[test]
    fn review_action_menu_icons_are_complete_and_unique() {
        use super::{ReviewMenuAction, review_action_icon};
        use std::collections::HashSet;

        let actions = [
            ReviewMenuAction::Fetch,
            ReviewMenuAction::StageAll,
            ReviewMenuAction::UnstageAll,
            ReviewMenuAction::StageCurrentFile,
            ReviewMenuAction::UnstageCurrentFile,
            ReviewMenuAction::DiscardCurrentFile,
            ReviewMenuAction::Commit,
            ReviewMenuAction::UndoLastCommit,
            ReviewMenuAction::Refresh,
        ];
        let mut seen = HashSet::new();
        for action in actions {
            let icon = review_action_icon(action);
            assert!(
                seen.insert(icon),
                "duplicate icon {:?} for review action {:?}",
                icon,
                action
            );
        }
        assert_eq!(seen.len(), actions.len());
    }
}
