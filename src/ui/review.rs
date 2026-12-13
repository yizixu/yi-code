use super::*;
use crate::git::Change;
use gpui::component::diff::{Diff, DiffFile, DiffParseOptions, DiffState};

impl Workspace {
    pub(super) fn set_patch(
        &mut self,
        file: Option<Change>,
        patch: Arc<str>,
        cx: &mut Context<Self>,
    ) {
        if self.view.file != file || self.view.patch != patch {
            let (content, truncated) = patch_content(&patch);
            self.diff_preview =
                DiffFile::parse_with(content, DiffParseOptions::new().truncated_hunks(truncated))
                    .ok()
                    .filter(|files| files.iter().any(|f| f.additions() + f.deletions() > 0))
                    .map(|files| cx.new(|cx| DiffState::new(files, cx)));
        }
        self.view.file = file;
        self.view.patch = patch;
    }

    pub(super) fn diff(&self, cx: &Context<Self>) -> Div {
        let v = &self.view;
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .map(|panel| {
                if v.files.is_empty() {
                    return panel.child(
                        col().flex_1().justify_center().items_center().gap_2().when(
                            v.git_error.is_empty(),
                            |d| {
                                d.child(
                                    Icon::new(gpui::assets::IconName::CircleCheck)
                                        .with_size(px(26.))
                                        .text_color(Surfaces::new(cx).positive),
                                )
                                .child(hint("工作树干净", cx))
                            },
                        ),
                    );
                }
                let mut files = col().id("git-files").relative().px_2().py_1();
                for area in [Area::Staged, Area::Working, Area::Untracked] {
                    let group = v.files.iter().enumerate().filter(|(_, f)| f.area == area);
                    let count = group.clone().count();
                    if count > 0 {
                        files = files.child(
                            row()
                                .h(px(25.))
                                .flex_shrink_0()
                                .px_2()
                                .gap_2()
                                .child(hint(area.title(), cx).font_weight(FontWeight::SEMIBOLD))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(count.to_string()),
                                ),
                        );
                        files = files.children(group.map(|(i, f)| self.review_file(i, f, cx)));
                    }
                }
                panel
                    .child(
                        scroll_edges::VerticalScroll::new(files)
                            .track_scroll(&self.panels.file_scroll)
                            .max_h(relative(0.33))
                            .scrollbar(),
                    )
                    .when_some(v.file.as_ref(), |d, f| d.child(self.review_preview(f, cx)))
            })
            .when(!v.head.is_empty(), |d| {
                d.child(
                    row()
                        .flex_shrink_0()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(
                            Icon::new(gpui::assets::IconName::GitCommitHorizontal)
                                .small()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(
                            col()
                                .id("review-head")
                                .flex_1()
                                .min_w_0()
                                .tooltip({
                                    let head = v.head.clone();
                                    move |w, cx| Tooltip::new(head.clone()).build(w, cx)
                                })
                                .child(hint("最近提交", cx))
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(rems(0.8125))
                                        .child(v.head.clone()),
                                ),
                        )
                        .when_some(v.library.workspace(), |row, workspace| {
                            row.child(self.action(
                                "review",
                                "核对并提交",
                                Click::Run(Command::Review(workspace.id.clone())),
                                cx,
                            ))
                        }),
                )
            })
    }

    fn review_file(&self, index: usize, file: &Change, cx: &Context<Self>) -> Button {
        let (directory, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
        let status_color = match file.status {
            'A' | '?' => Surfaces::new(cx).positive,
            'D' | 'U' => Surfaces::new(cx).negative,
            _ => cx.theme().ring,
        };
        let selected = self.view.file.as_ref() == Some(file);
        let action = Click::SelectFile(file.clone());
        Button::new(("file", index))
            .ghost()
            .selected(selected)
            .w_full()
            .h(px(28.))
            .px_2()
            .accessibility_label(format!("{} · {}", file.area.title(), file.path))
            .tooltip(file.path.clone())
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap_2()
                    .child(
                        Icon::new(gpui::assets::IconName::FileText)
                            .xsmall()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .overflow_hidden()
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .when(selected, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(name.to_owned()),
                            )
                            .when(!directory.is_empty(), |d| {
                                d.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(directory.to_owned()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .w(px(19.))
                            .flex_shrink_0()
                            .text_center()
                            .font_family(MONO)
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(status_color)
                            .child(file.status.to_string()),
                    ),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)))
    }

    fn review_preview(&self, file: &Change, cx: &Context<Self>) -> Div {
        let v = &self.view;
        let name = file.path.rsplit('/').next().unwrap_or(&file.path);
        let (content, truncated) = patch_content(&v.patch);
        let stats = self
            .diff_preview
            .as_ref()
            .and_then(|state| state.read(cx).files().first());
        col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .mx_2()
            .my_2()
            .rounded_lg()
            .overflow_hidden()
            .border_1()
            .border_color(cx.theme().border)
            .bg(Surfaces::new(cx).preview)
            .child(
                row()
                    .flex_shrink_0()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        col()
                            .id("review-path")
                            .flex_1()
                            .min_w_0()
                            .tooltip({
                                let path = file.path.clone();
                                move |w, cx| Tooltip::new(path.clone()).build(w, cx)
                            })
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name.to_owned()),
                            )
                            .when_some(stats.filter(|_| !truncated), |d, f| {
                                d.child(
                                    row()
                                        .gap_2()
                                        .text_xs()
                                        .font_family(MONO)
                                        .child(
                                            div()
                                                .text_color(Surfaces::new(cx).positive)
                                                .child(format!("+{}", f.additions())),
                                        )
                                        .child(
                                            div()
                                                .text_color(Surfaces::new(cx).negative)
                                                .child(format!("−{}", f.deletions())),
                                        ),
                                )
                            }),
                    )
                    .when_some(v.library.workspace(), |d, workspace| {
                        d.child(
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
                            .h_8()
                            .px_2p5(),
                        )
                    }),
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
                    .overflow_hidden()
                    .map(|body| {
                        if self.diff_loading {
                            body.child(hint("正在读取差异…", cx).p_3())
                        } else if let Some(preview) = &self.diff_preview {
                            body.child(
                                Diff::new(preview)
                                    .header_visible(false)
                                    .soft_wrap(true)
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
}

fn patch_content(patch: &str) -> (&str, bool) {
    match patch.rsplit_once('\n') {
        Some((content, crate::git::DIFF_LIMIT_NOTICE)) => (content, true),
        _ => (patch, false),
    }
}
