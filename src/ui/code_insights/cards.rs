use super::{difficulty_color, tag_severity_color, verification_color};
use crate::{
    code_insights::{
        CouplingKind, EvidenceTag, FileMetrics, FunctionRankEntry, WorkspaceCouplingPair,
        WorkspaceInsights, default_diagnosis_prompt, format_file_diagnosis_report,
        format_function_diagnosis_report, format_tokens_short,
    },
    ui::{
        appearance::Surfaces,
        mono_font, {Workspace, col, row},
    },
};
use gpui::{
    assets::IconName as Asset,
    component::{button::*, tooltip::Tooltip, *},
    prelude::*,
    *,
};
use yi_session::{i18n::t, tf};

const LEADERBOARD_LIMIT: usize = 40;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LeaderboardTab {
    #[default]
    Difficulty,
    EditWindows,
    Coupling,
    Verification,
}

impl LeaderboardTab {
    pub(super) const ALL: [Self; 4] = [
        Self::Difficulty,
        Self::EditWindows,
        Self::Coupling,
        Self::Verification,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Difficulty => t("Difficulty", "接手难度"),
            Self::EditWindows => t("Edit windows", "编辑窗口"),
            Self::Coupling => t("Co-change", "修改联动"),
            Self::Verification => t("Needs tests", "验证待补"),
        }
    }
}

/// 统一构建文件级 AI 诊断载荷，消除卡片与榜单间的重复逻辑。
pub(super) fn build_file_diagnosis_payload(
    file: &FileMetrics,
    focus_tag: Option<&EvidenceTag>,
) -> (String, String, String, String) {
    let label = match focus_tag {
        Some(tag) => tf!(
            "AI Diagnosis · {} ({})",
            "AI 诊断 · {} ({})",
            file.file_name,
            tag.title
        ),
        None => tf!(
            "AI Handoff Diagnosis · {}",
            "AI 接手诊断 · {}",
            file.file_name
        ),
    };
    let score_text = file
        .difficulty_score
        .map(|s| tf!("Difficulty {s}", "难度 {s}"))
        .unwrap_or_else(|| t("Insufficient data", "数据不足").into());
    let summary = tf!(
        "{} · File {} T · Window {} T",
        "{} · 全文 {} T · 窗口 {} T",
        score_text,
        format_tokens_short(file.total_tokens),
        format_tokens_short(file.max_fn_tokens),
    );
    let report = format_file_diagnosis_report(file, focus_tag);
    let rel_path = &file.rel_path;
    let target_desc = match focus_tag {
        Some(tag) => {
            let title = &tag.title;
            let detail = &tag.detail;
            tf!(
                "\"{title} ({detail})\" in `{rel_path}`",
                "`{rel_path}` 中的「{title}（{detail}）」"
            )
        }
        None => tf!("file `{rel_path}`", "文件 `{rel_path}`"),
    };
    let prompt = default_diagnosis_prompt(&target_desc);
    (label, summary, report, prompt)
}

/// 统一构建函数级 AI 诊断载荷。
pub(super) fn build_function_diagnosis_payload(
    entry: &FunctionRankEntry,
) -> (String, String, String, String) {
    let label = tf!("AI Diagnosis · {}()", "AI 诊断 · {}()", entry.func.name);
    let summary = tf!(
        "L{} · Window {} T · {}",
        "L{} · 窗口 {} T · {}",
        entry.func.start_line,
        format_tokens_short(entry.func.tokens),
        entry.func.verification.label()
    );
    let report = format_function_diagnosis_report(entry);
    let prompt = default_diagnosis_prompt(&tf!(
        "function `{}` ({}:L{}-L{})",
        "函数 `{}` ({}:L{}-L{})",
        entry.func.name,
        entry.rel_path,
        entry.func.start_line,
        entry.func.end_line
    ));
    (label, summary, report, prompt)
}

impl Workspace {
    pub(super) fn render_selected_file_card(
        &self,
        data: &WorkspaceInsights,
        file: &FileMetrics,
        expanded: bool,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let score_color = file
            .difficulty_score
            .map(|s| difficulty_color(s, surfaces))
            .unwrap_or(surfaces.mut_fg);
        let open_path = file.abs_path.clone();
        let top_line = file.functions.first().map(|f| f.start_line);
        let (diag_label, diag_summary, diag_report, diag_prompt) =
            build_file_diagnosis_payload(file, None);

        let fn_limit = if expanded { 5 } else { 3 };
        let fn_rows = file
            .functions
            .iter()
            .take(fn_limit)
            .enumerate()
            .map(|(i, func)| {
                let fn_abs = file.abs_path.clone();
                let line = func.start_line;
                let ver_color = verification_color(func.verification, surfaces);
                row()
                    .id(("selected-file-fn", i))
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .cursor_pointer()
                    .hover(|s| s.bg(surfaces.over))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        s.open_insights_source(fn_abs.clone(), Some(line), window, cx);
                    }))
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .font_family(mono_font(cx))
                                    .text_xs()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(format!("{}()", func.name)),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(surfaces.mut_fg)
                                    .flex_shrink_0()
                                    .child(format!("L{}", func.start_line)),
                            ),
                    )
                    .child(
                        row()
                            .flex_shrink_0()
                            .items_center()
                            .gap_1p5()
                            .text_size(px(10.5))
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(surfaces.soft)
                                    .child(format!("{} T", format_tokens_short(func.tokens))),
                            )
                            .child(
                                div()
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(ver_color.opacity(0.14))
                                    .text_color(ver_color)
                                    .child(func.verification.label()),
                            ),
                    )
            });

        let evidence_chips = file.evidence_tags.iter().enumerate().map(|(i, tag)| {
            let color = tag_severity_color(tag.severity, surfaces);
            let target_rel = tag.target_rel_path.clone();
            let target_line = tag.target_line;
            let target_abs = target_rel
                .as_deref()
                .and_then(|rel| data.files.iter().find(|f| f.rel_path == rel))
                .map(|f| f.abs_path.clone());
            let clickable = target_abs.is_some();
            let label = format!("{} · {}", tag.title, tag.detail);
            let tip = if clickable {
                tf!(
                    "{label}\nClick to jump to source",
                    "{label}\n点击跳转定位相关源码"
                )
            } else {
                label.clone()
            };

            div()
                .id(("evidence-tag-chip", i))
                .px_1p5()
                .py(px(2.))
                .rounded(px(5.))
                .bg(color.opacity(0.14))
                .border_1()
                .border_color(color.opacity(0.28))
                .text_size(px(10.5))
                .text_color(color)
                .font_weight(FontWeight::MEDIUM)
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .when(clickable, |d| {
                    let abs = target_abs.unwrap();
                    d.cursor_pointer()
                        .hover(|s| s.bg(color.opacity(0.22)))
                        .on_click(cx.listener(move |s, _, window, cx| {
                            s.open_insights_source(abs.clone(), target_line, window, cx);
                        }))
                })
                .child(label)
        });

        let status_chips = file.status_tags.iter().map(|st| {
            div()
                .px_1p5()
                .py(px(1.5))
                .rounded(px(4.))
                .bg(surfaces.over)
                .border_1()
                .border_color(surfaces.line)
                .text_size(px(10.))
                .text_color(surfaces.mut_fg)
                .flex_shrink_0()
                .child(st.label())
        });

        let coupling_rows = file
            .coupling_links
            .iter()
            .take(3)
            .enumerate()
            .map(|(i, link)| {
                let peer_rel = link.peer_rel_path.clone();
                let peer_abs = data
                    .files
                    .iter()
                    .find(|f| f.rel_path == peer_rel)
                    .map(|f| f.abs_path.clone());
                let badge_color = match link.kind {
                    CouplingKind::CrossLayerHistory => surfaces.negative,
                    CouplingKind::SameModuleHistory => surfaces.warning,
                    CouplingKind::Explicit => cx.theme().ring,
                    CouplingKind::RelatedTest => surfaces.positive,
                };
                row()
                    .id(("selected-coupling-link", i))
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(px(6.))
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .when(peer_abs.is_some(), |r| {
                        let abs = peer_abs.unwrap();
                        r.cursor_pointer()
                            .hover(|s| s.bg(surfaces.over))
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.open_insights_source(abs.clone(), None, window, cx);
                            }))
                    })
                    .child(
                        row()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                div()
                                    .px_1()
                                    .rounded(px(4.))
                                    .bg(badge_color.opacity(0.14))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(badge_color)
                                    .flex_shrink_0()
                                    .child(link.kind.label()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .truncate()
                                    .text_color(cx.theme().foreground)
                                    .child(link.peer_rel_path.clone()),
                            ),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .text_color(surfaces.sub)
                            .child(format!(
                                "{}/{} ({}%) · L{:.1}",
                                link.co_commits,
                                link.source_commits,
                                (link.probability * 100.0).round() as u32,
                                link.lift
                            )),
                    )
            });

        let dup_rows = file.duplicates.iter().take(2).enumerate().map(|(i, dup)| {
            let open_abs = file.abs_path.clone();
            let line = dup.start_line;
            let text = if dup.same_file {
                tf!(
                    "In-file duplicate: L{}-L{} ↔ L{}-L{} ({} lines)",
                    "同文件重复：L{}-L{} ↔ L{}-L{}（{} 行）",
                    dup.start_line,
                    dup.end_line,
                    dup.peer_start_line,
                    dup.peer_end_line,
                    dup.line_count
                )
            } else {
                tf!(
                    "Cross-file duplicate: L{}-L{} ↔ {}:L{} ({} lines)",
                    "跨文件重复：L{}-L{} ↔ {}:L{}（{} 行）",
                    dup.start_line,
                    dup.end_line,
                    dup.peer_rel_path,
                    dup.peer_start_line,
                    dup.line_count
                )
            };
            row()
                .id(("selected-dup-row", i))
                .w_full()
                .px_2()
                .py_1()
                .rounded(px(6.))
                .items_center()
                .gap_1p5()
                .cursor_pointer()
                .hover(|s| s.bg(surfaces.over))
                .on_click(cx.listener(move |s, _, window, cx| {
                    s.open_insights_source(open_abs.clone(), Some(line), window, cx);
                }))
                .child(
                    Icon::new(Asset::Copy)
                        .with_size(px(11.5))
                        .text_color(surfaces.warning)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(surfaces.soft)
                        .truncate()
                        .child(text),
                )
        });

        let test_entry_summary =
            if file.inline_test_count > 0 || !file.related_test_files.is_empty() {
                let mut parts = Vec::new();
                if file.inline_test_count > 0 {
                    parts.push(tf!(
                        "{} inline unit tests",
                        "同文件 {} 个单测",
                        file.inline_test_count
                    ));
                }
                for tf_path in file.related_test_files.iter().take(2) {
                    parts.push(tf_path.clone());
                }
                parts.join(" · ")
            } else {
                t(
                    "No direct or related test entrypoint found",
                    "暂未发现直接或关联测试入口",
                )
                .into()
            };

        let ver_color = verification_color(file.verification_level, surfaces);

        col()
            .w_full()
            .p_2p5()
            .rounded(px(12.))
            .bg(surfaces.card)
            .border_1()
            .border_color(surfaces.accent_edge)
            .gap_2()
            // 标题行
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                row()
                                    .items_center()
                                    .gap_1p5()
                                    .child(
                                        Icon::new(Asset::FileCode)
                                            .with_size(px(13.5))
                                            .text_color(cx.theme().ring)
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(file.rel_path.clone()),
                                    ),
                            )
                            .child(
                                row()
                                    .items_center()
                                    .gap_1p5()
                                    .flex_wrap()
                                    .child(div().text_size(px(11.)).text_color(surfaces.sub).child(
                                        tf!(
                                            "File {} T · {} slices · Window {} T · Coverage {}%",
                                            "全文 {} T · {} 切片 · 窗口 {} T · 可用度 {}%",
                                            format_tokens_short(file.total_tokens),
                                            file.read_slices,
                                            format_tokens_short(file.max_fn_tokens),
                                            file.evidence_coverage,
                                        ),
                                    ))
                                    .children(status_chips),
                            ),
                    )
                    .child(
                        div()
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .bg(score_color.opacity(0.16))
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(score_color)
                            .flex_shrink_0()
                            .child(
                                file.difficulty_score
                                    .map(|s| tf!("Difficulty {s}", "难度 {s}"))
                                    .unwrap_or_else(|| t("N/A", "不适用").into()),
                            ),
                    ),
            )
            // 证据载荷标签
            .when(!file.evidence_tags.is_empty(), |d| {
                d.child(row().flex_wrap().gap_1().children(evidence_chips))
            })
            // 编辑窗口函数列表
            .when(!file.functions.is_empty(), |d| {
                d.child(
                    col()
                        .w_full()
                        .p_1p5()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .gap_0p5()
                        .child(
                            div()
                                .px_1()
                                .pb_0p5()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.mut_fg)
                                .child(t(
                                    "Largest local edit windows (click to open source)",
                                    "最大局部编辑窗口（点击直达源码）",
                                )),
                        )
                        .children(fn_rows),
                )
            })
            // 历史修改联动
            .when(!file.coupling_links.is_empty(), |d| {
                d.child(
                    col()
                        .w_full()
                        .p_1p5()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .gap_0p5()
                        .child(
                            div()
                                .px_1()
                                .pb_0p5()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(surfaces.mut_fg)
                                .child(t(
                                    "Historical co-changes (verify synchronized edits before changing)",
                                    "历史修改联动（修改前请核实同步变更）",
                                )),
                        )
                        .children(coupling_rows),
                )
            })
            // 精确重复区间
            .when(!file.duplicates.is_empty(), |d| {
                d.child(
                    col()
                        .w_full()
                        .p_1p5()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .gap_0p5()
                        .children(dup_rows),
                )
            })
            // 验证入口速览
            .child(
                row()
                    .w_full()
                    .px_2()
                    .py_1()
                    .rounded(px(7.))
                    .bg(surfaces.inset)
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
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(ver_color)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(surfaces.sub)
                                    .truncate()
                                    .child(tf!(
                                        "Verification ({}): {}",
                                        "验证入口（{}）：{}",
                                        file.verification_level.label(),
                                        test_entry_summary
                                    )),
                            ),
                    )
                    .when(!file.fan_in_files.is_empty(), |r| {
                        r.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(surfaces.mut_fg)
                                .flex_shrink_0()
                                .child(tf!("Direct fan-in {}", "直接扇入 {}", file.fan_in_files.len())),
                        )
                    }),
            )
            // 操作按钮栏
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_end()
                    .gap_1p5()
                    .child(
                        Button::new("insights-open-selected-file")
                            .ghost()
                            .small()
                            .cursor_pointer()
                            .icon(Icon::new(Asset::FileText).with_size(px(13.)))
                            .label(t("Open Source", "打开源码"))
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.open_insights_source(open_path.clone(), top_line, window, cx);
                            })),
                    )
                    .child(
                        Button::new("insights-diagnose-selected-file")
                            .small()
                            .cursor_pointer()
                            .icon(Icon::new(Asset::Sparkles).with_size(px(13.)))
                            .label(t("AI Diagnosis", "AI 诊断"))
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.send_insights_diagnosis_to_ai(
                                    diag_label.clone(),
                                    diag_summary.clone(),
                                    diag_report.clone(),
                                    diag_prompt.clone(),
                                    window,
                                    cx,
                                );
                            })),
                    ),
            )
    }

    pub(super) fn render_leaderboard_card(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_tab = self.panels.insights.leaderboard;

        let tabs = row()
            .gap_1()
            .flex_wrap()
            .children(LeaderboardTab::ALL.into_iter().map(|tab| {
                let active = tab == active_tab;
                div()
                    .id(("insights-leaderboard-tab", tab as usize))
                    .px_2()
                    .py_1()
                    .rounded(px(7.))
                    .text_xs()
                    .cursor_pointer()
                    .border_1()
                    .when(active, |d| {
                        d.bg(surfaces.tint)
                            .border_color(surfaces.accent_edge)
                            .text_color(cx.theme().ring)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!active, |d| {
                        d.border_color(transparent_black())
                            .text_color(surfaces.sub)
                            .hover(|s| s.bg(surfaces.over).text_color(cx.theme().foreground))
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.panels.insights.leaderboard = tab;
                        cx.notify();
                    }))
                    .child(tab.label())
            }));

        let body = match active_tab {
            LeaderboardTab::Difficulty => self.render_difficulty_files_list(data, surfaces, cx),
            LeaderboardTab::EditWindows => self.render_edit_windows_list(data, surfaces, cx),
            LeaderboardTab::Coupling => self.render_coupling_pairs_list(data, surfaces, cx),
            LeaderboardTab::Verification => {
                self.render_verification_pending_list(data, surfaces, cx)
            }
        };

        col()
            .w_full()
            .p_2p5()
            .rounded(px(12.))
            .bg(surfaces.card)
            .border_1()
            .border_color(surfaces.line)
            .gap_2()
            .child(row().w_full().items_center().justify_between().child(tabs))
            .child(body)
    }

    fn render_difficulty_files_list(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.panels.insights;
        let metric = state.metric;
        let mut indices = data.files_in_scope(&state.scope_dir);
        indices.sort_by_key(|&idx| std::cmp::Reverse(data.files[idx].sort_key(metric)));
        indices.truncate(LEADERBOARD_LIMIT);

        col()
            .w_full()
            .gap_1()
            .children(indices.into_iter().enumerate().map(|(rank, idx)| {
                let file = &data.files[idx];
                let is_selected = state.selected_file.as_deref() == Some(file.rel_path.as_str());
                let score_color = file
                    .difficulty_score
                    .map(|s| difficulty_color(s, surfaces))
                    .unwrap_or(surfaces.mut_fg);

                let rel_path = file.rel_path.clone();
                let open_abs = file.abs_path.clone();
                let jump_line = file.functions.first().map(|f| f.start_line);
                let (diag_label, diag_summary, diag_report, diag_prompt) =
                    build_file_diagnosis_payload(file, None);

                let top_evidence = file
                    .evidence_tags
                    .first()
                    .map(|t| (t.title.clone(), tag_severity_color(t.severity, surfaces)));

                row()
                    .id(("difficulty-file-row", idx))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(if is_selected {
                        surfaces.accent_edge
                    } else {
                        transparent_black()
                    })
                    .when(is_selected, |d| d.bg(surfaces.tint))
                    .when(!is_selected, |d| d.hover(|s| s.bg(surfaces.over)))
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.panels.insights.selected_file = Some(rel_path.clone());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(18.))
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if rank < 3 {
                                score_color
                            } else {
                                surfaces.mut_fg
                            })
                            .child(format!("{}", rank + 1)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                row()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(file.file_name.clone()),
                                    )
                                    .when_some(top_evidence, |r, (title, color)| {
                                        r.child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(color.opacity(0.14))
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(color)
                                                .flex_shrink_0()
                                                .child(title),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(surfaces.mut_fg)
                                    .truncate()
                                    .child(tf!(
                                        "{} · {} T · Win {} T · {}",
                                        "{} · {} T · 窗 {} T · {}",
                                        if file.dir_path.is_empty() {
                                            "."
                                        } else {
                                            &file.dir_path
                                        },
                                        format_tokens_short(file.total_tokens),
                                        format_tokens_short(file.max_fn_tokens),
                                        file.verification_level.label(),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(score_color)
                            .flex_shrink_0()
                            .child(
                                file.difficulty_score
                                    .map(|s| format!("{s}"))
                                    .unwrap_or_else(|| "—".into()),
                            ),
                    )
                    .child(
                        Button::new(("difficulty-open", idx))
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .tooltip(t("Open source file", "打开文件源码"))
                            .icon(
                                Icon::new(Asset::ArrowUpRight)
                                    .with_size(px(13.))
                                    .text_color(surfaces.soft),
                            )
                            .on_click(cx.listener(move |s, _, window, cx| {
                                cx.stop_propagation();
                                s.open_insights_source(open_abs.clone(), jump_line, window, cx);
                            })),
                    )
                    .child(
                        Button::new(("difficulty-ai", idx))
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .tooltip(t(
                                "Send to session for AI handoff diagnosis",
                                "带入会话进行 AI 接手诊断",
                            ))
                            .icon(
                                Icon::new(Asset::Sparkles)
                                    .with_size(px(12.5))
                                    .text_color(cx.theme().ring),
                            )
                            .on_click(cx.listener(move |s, _, window, cx| {
                                cx.stop_propagation();
                                s.send_insights_diagnosis_to_ai(
                                    diag_label.clone(),
                                    diag_summary.clone(),
                                    diag_report.clone(),
                                    diag_prompt.clone(),
                                    window,
                                    cx,
                                );
                            })),
                    )
            }))
    }

    fn render_edit_windows_list(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let entries =
            data.top_edit_windows_in_scope(&self.panels.insights.scope_dir, LEADERBOARD_LIMIT);
        if entries.is_empty() {
            return empty_list_hint(
                t(
                    "No production functions over 180 tokens detected in this scope",
                    "当前范围内未识别到超过 180 Token 的生产函数",
                ),
                surfaces,
            );
        }
        self.render_function_rank_rows("edit-win-row", "edit-win-ai", &entries, surfaces, cx)
    }

    fn render_verification_pending_list(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let entries =
            data.verification_pending_in_scope(&self.panels.insights.scope_dir, LEADERBOARD_LIMIT);
        if entries.is_empty() {
            return empty_list_hint(
                t(
                    "All key production functions in this scope have direct or strongly related tests",
                    "当前范围内重点生产函数均已有直接或强关联验证入口",
                ),
                surfaces,
            );
        }
        self.render_function_rank_rows(
            "verify-pending-row",
            "verify-pending-ai",
            &entries,
            surfaces,
            cx,
        )
    }

    fn render_function_rank_rows(
        &self,
        id_prefix: &'static str,
        ai_prefix: &'static str,
        entries: &[FunctionRankEntry],
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        col()
            .w_full()
            .gap_1()
            .children(entries.iter().enumerate().map(|(rank, entry)| {
                let win_color = if entry.func.tokens > 3_000 {
                    surfaces.negative
                } else if entry.func.tokens > 800 {
                    surfaces.warning
                } else {
                    surfaces.positive
                };
                let ver_color = verification_color(entry.func.verification, surfaces);
                let abs_path = entry.abs_path.clone();
                let line = entry.func.start_line;
                let (diag_label, diag_summary, diag_report, diag_prompt) =
                    build_function_diagnosis_payload(entry);

                row()
                    .id((id_prefix, rank))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .rounded(px(8.))
                    .hover(|s| s.bg(surfaces.over))
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .tooltip(|w, cx| {
                        Tooltip::new(t(
                            "Click to jump to this function in source",
                            "点击直接跳转到该函数源码行",
                        ))
                        .build(w, cx)
                    })
                    .on_click(cx.listener(move |s, _, window, cx| {
                        s.open_insights_source(abs_path.clone(), Some(line), window, cx);
                    }))
                    .child(
                        div()
                            .w(px(18.))
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if rank < 3 { win_color } else { surfaces.mut_fg })
                            .child(format!("{}", rank + 1)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                row()
                                    .items_center()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(
                                        div()
                                            .font_family(mono_font(cx))
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .truncate()
                                            .child(format!("{}()", entry.func.name)),
                                    )
                                    .child(
                                        div()
                                            .px_1()
                                            .rounded(px(4.))
                                            .bg(ver_color.opacity(0.14))
                                            .text_size(px(10.))
                                            .text_color(ver_color)
                                            .flex_shrink_0()
                                            .child(entry.func.verification.label()),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(surfaces.mut_fg)
                                    .truncate()
                                    .child(tf!(
                                        "{}:L{} · {} lines",
                                        "{}:L{} · {} 行",
                                        entry.rel_path,
                                        entry.func.start_line,
                                        entry.func.code_lines
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(win_color)
                            .flex_shrink_0()
                            .child(format!("{} T", format_tokens_short(entry.func.tokens))),
                    )
                    .child(
                        Button::new((ai_prefix, rank))
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .tooltip(t(
                                "Send to session for AI diagnosis",
                                "带入会话进行 AI 诊断",
                            ))
                            .icon(
                                Icon::new(Asset::Sparkles)
                                    .with_size(px(12.5))
                                    .text_color(cx.theme().ring),
                            )
                            .on_click(cx.listener(move |s, _, window, cx| {
                                cx.stop_propagation();
                                s.send_insights_diagnosis_to_ai(
                                    diag_label.clone(),
                                    diag_summary.clone(),
                                    diag_report.clone(),
                                    diag_prompt.clone(),
                                    window,
                                    cx,
                                );
                            })),
                    )
            }))
    }

    fn render_coupling_pairs_list(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let pairs =
            data.coupling_pairs_in_scope(&self.panels.insights.scope_dir, LEADERBOARD_LIMIT);
        if pairs.is_empty() {
            let msg = if !data.is_git {
                t(
                    "Current directory is not a Git repository; historical co-change stats unavailable",
                    "当前目录非 Git 仓库，无法统计历史修改联动",
                )
                .to_owned()
            } else {
                tf!(
                    "{} valid commits in last 90 days ({} bulk >20-file commits filtered); no pairs met thresholds (≥3 co-changes, ≥50% probability, Lift ≥1.5)",
                    "近 90 天有效提交 {} 次（已过滤 {} 次 >20 文件大提交），暂未发现达到阈值（≥3 次共变、≥50% 概率、Lift≥1.5）的联动对",
                    data.valid_commit_count,
                    data.skipped_large_commits
                )
            };
            return empty_list_hint(&msg, surfaces);
        }

        col()
            .w_full()
            .gap_1()
            .children(pairs.into_iter().enumerate().map(
                |(rank, pair): (usize, &WorkspaceCouplingPair)| {
                    let color = match pair.kind {
                        CouplingKind::CrossLayerHistory => surfaces.negative,
                        CouplingKind::SameModuleHistory => surfaces.warning,
                        CouplingKind::Explicit => cx.theme().ring,
                        CouplingKind::RelatedTest => surfaces.positive,
                    };
                    let target_rel = pair.file_a.clone();
                    row()
                        .id(("coupling-pair-row", rank))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .rounded(px(8.))
                        .hover(|s| s.bg(surfaces.over))
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .tooltip(|w, cx| {
                            Tooltip::new(t(
                                "Click to select file on left and view co-change card",
                                "点击选中左侧文件查看联动体检卡",
                            ))
                            .build(w, cx)
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.panels.insights.selected_file = Some(target_rel.clone());
                            cx.notify();
                        }))
                        .child(
                            div()
                                .px_1p5()
                                .py(px(1.5))
                                .rounded(px(4.))
                                .bg(color.opacity(0.15))
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(color)
                                .flex_shrink_0()
                                .child(pair.kind.label()),
                        )
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .truncate()
                                        .child(format!(
                                            "{} ↔ {}",
                                            pair.file_a.rsplit('/').next().unwrap_or(&pair.file_a),
                                            pair.file_b.rsplit('/').next().unwrap_or(&pair.file_b),
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(surfaces.mut_fg)
                                        .truncate()
                                        .child(format!("{}  ·  {}", pair.file_a, pair.file_b)),
                                ),
                        )
                        .child(
                            col()
                                .items_end()
                                .flex_shrink_0()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(color)
                                        .child(format!(
                                            "{}/{} ({}%)",
                                            pair.co_commits,
                                            pair.source_commits,
                                            (pair.probability * 100.0).round() as u32
                                        )),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .text_color(surfaces.mut_fg)
                                        .child(format!("Lift {:.1}", pair.lift)),
                                ),
                        )
                },
            ))
    }
}

fn empty_list_hint(text: &str, surfaces: &Surfaces) -> Div {
    div()
        .py_6()
        .px_3()
        .w_full()
        .text_center()
        .text_xs()
        .text_color(surfaces.mut_fg)
        .child(text.to_owned())
}
