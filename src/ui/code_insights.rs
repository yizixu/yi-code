mod cards;

use super::{scroll_edges::VerticalScroll, *};
use crate::{
    attachment::ContextAttachment,
    code_insights::{
        self, ColorMetric, FileMetrics, TagSeverity, VerificationLevel, WorkspaceInsights,
        format_tokens_short, format_tokens_u64, layout_treemap,
    },
};
use cards::LeaderboardTab;
use gpui::{
    assets::IconName as Asset,
    component::{popover::Popover, spinner::Spinner, tooltip::Tooltip},
};
use std::{path::PathBuf, sync::Arc};

const COMPACT_TREEMAP_HEIGHT: f32 = 212.0;
const COMPACT_TREEMAP_TOP_FILES: usize = 35;
const EXPANDED_TREEMAP_TOP_FILES: usize = 63;
const AGGREGATE_TILE_SENTINEL: usize = usize::MAX;

#[derive(Default)]
pub(super) struct CodeInsightsState {
    pub(super) data: Option<Arc<WorkspaceInsights>>,
    pub(super) loading: bool,
    pub(super) scan_seq: u64,
    pub(super) error: Option<String>,
    pub(super) metric: ColorMetric,
    leaderboard: LeaderboardTab,
    pub(super) scope_dir: String,
    pub(super) selected_file: Option<String>,
}

impl CodeInsightsState {
    fn sync_selection(&mut self) {
        let Some(data) = &self.data else {
            self.selected_file = None;
            return;
        };
        let scoped = data.files_in_scope(&self.scope_dir);
        if scoped.is_empty() && !self.scope_dir.is_empty() {
            self.scope_dir.clear();
        }
        let scoped = data.files_in_scope(&self.scope_dir);
        let still_valid = self.selected_file.as_deref().is_some_and(|sel| {
            scoped
                .iter()
                .any(|&idx| data.files.get(idx).is_some_and(|f| f.rel_path == sel))
        });
        if !still_valid {
            self.selected_file = scoped
                .into_iter()
                .max_by_key(|&idx| data.files[idx].sort_key(self.metric))
                .map(|idx| data.files[idx].rel_path.clone());
        }
    }
}

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

fn lerp_hsla(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let ra = gpui::Rgba::from(a);
    let rb = gpui::Rgba::from(b);
    Hsla::from(gpui::Rgba {
        r: lerp_f32(ra.r, rb.r, t),
        g: lerp_f32(ra.g, rb.g, t),
        b: lerp_f32(ra.b, rb.b, t),
        a: lerp_f32(ra.a, rb.a, t),
    })
}

fn treemap_palette(
    intensity: Option<f32>,
    selected: bool,
    dark: bool,
    cx: &App,
) -> (Hsla, Hsla, Hsla, Hsla) {
    let border = if selected {
        cx.theme().ring
    } else if dark {
        Hsla::from(rgba(0xffffff22))
    } else {
        Hsla::from(rgba(0x1f29371f))
    };

    let Some(raw_t) = intensity else {
        // 数据不足或不适用：中性灰玻璃底，不伪造低风险绿灯
        let bg = if dark {
            Hsla::from(rgba(0x333b52c8))
        } else {
            Hsla::from(rgba(0xe2e7f2eb))
        };
        let fg = if dark {
            Hsla::from(rgba(0xd6dceeff))
        } else {
            Hsla::from(rgba(0x3a445cff))
        };
        return (bg, border, fg, fg.opacity(0.74));
    };

    let t = raw_t.clamp(0.0, 1.0);
    let low = if dark {
        Hsla::from(rgba(0x135d4bd6))
    } else {
        Hsla::from(rgba(0xd1f4e6f0))
    };
    let mid = if dark {
        Hsla::from(rgba(0x7c4e18de))
    } else {
        Hsla::from(rgba(0xfde5c0f2))
    };
    let high = if dark {
        Hsla::from(rgba(0x8e243be8))
    } else {
        Hsla::from(rgba(0xfccdd6f5))
    };

    let bg = if t < 0.5 {
        lerp_hsla(low, mid, t * 2.0)
    } else {
        lerp_hsla(mid, high, (t - 0.5) * 2.0)
    };
    let fg = if dark {
        Hsla::from(rgba(0xf8fafcff))
    } else if t >= 0.65 {
        Hsla::from(rgba(0x5f1223ff))
    } else if t >= 0.35 {
        Hsla::from(rgba(0x5c3409ff))
    } else {
        Hsla::from(rgba(0x0b4636ff))
    };
    (bg, border, fg, fg.opacity(if dark { 0.78 } else { 0.76 }))
}

pub(super) fn difficulty_color(score: u8, surfaces: &Surfaces) -> Hsla {
    if score >= 60 {
        surfaces.negative
    } else if score >= 30 {
        surfaces.warning
    } else {
        surfaces.positive
    }
}

pub(super) fn tag_severity_color(severity: TagSeverity, surfaces: &Surfaces) -> Hsla {
    match severity {
        TagSeverity::Severe | TagSeverity::High => surfaces.negative,
        TagSeverity::Medium => surfaces.warning,
    }
}

pub(super) fn verification_color(level: VerificationLevel, surfaces: &Surfaces) -> Hsla {
    match level {
        VerificationLevel::Direct | VerificationLevel::StrongRelated => surfaces.positive,
        VerificationLevel::Nearby => surfaces.warning,
        VerificationLevel::NotFound => surfaces.negative,
        VerificationLevel::Unknown => surfaces.mut_fg,
    }
}

fn file_tooltip_text(file: &FileMetrics) -> String {
    let difficulty_text = file
        .difficulty_score
        .map(|s| format!("{s}/100 {}", file.difficulty_grade()))
        .unwrap_or_else(|| t("Insufficient data / N/A", "数据不足/不适用").into());
    let mut lines = vec![
        file.rel_path.clone(),
        tf!(
            "{} · ~{} tokens ({} slices / {} lines)",
            "{} · 全文约 {} Token（{} 切片 / {} 行）",
            file.language.label(),
            format_tokens_short(file.total_tokens),
            file.read_slices,
            file.total_lines
        ),
        tf!(
            "AI handoff difficulty: {} (coverage {}%) · Max edit window {} T",
            "AI 接手难度：{}（可用度 {}%）· 最大编辑窗口 {} T",
            difficulty_text,
            file.evidence_coverage,
            format_tokens_short(file.max_fn_tokens)
        ),
        tf!(
            "Verification: {}",
            "验证入口：{}",
            file.verification_level.label()
        ),
    ];
    if let Some(top_link) = file.coupling_links.first() {
        lines.push(tf!(
            "Top co-change: [{}] {} ({}/{} commits)",
            "最强联动：[{}] {} ({}/{} 次)",
            top_link.kind.label(),
            top_link.peer_file_name,
            top_link.co_commits,
            top_link.source_commits
        ));
    }
    if let Some(tag) = file.evidence_tags.first() {
        lines.push(tf!(
            "Primary evidence: {} · {}",
            "主要证据：{} · {}",
            tag.title,
            tag.detail
        ));
    }
    lines.push(
        t(
            "Click to inspect AI handoff card · Click again to open source",
            "单击查看 AI 接手体检卡 · 再次点击打开源码",
        )
        .into(),
    );
    lines.join("\n")
}

impl Workspace {
    pub(super) fn ensure_code_insights(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(root) = self.view.work_dir.clone() else {
            return;
        };
        if !force {
            if self.panels.insights.loading {
                return;
            }
            if self
                .panels
                .insights
                .data
                .as_ref()
                .is_some_and(|d| d.root == root)
            {
                return;
            }
        }

        self.panels.insights.scan_seq = self.panels.insights.scan_seq.wrapping_add(1);
        let seq = self.panels.insights.scan_seq;
        self.panels.insights.loading = true;
        self.panels.insights.error = None;
        cx.notify();

        let dir_for_scan = root.clone();
        let task = cx
            .background_executor()
            .spawn(async move { code_insights::analyze_workspace(&dir_for_scan) });

        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |s, cx| {
                if s.view.work_dir.as_ref() != Some(&root) || s.panels.insights.scan_seq != seq {
                    return;
                }
                s.panels.insights.loading = false;
                match result {
                    Ok(insights) => {
                        s.panels.insights.data = Some(Arc::new(insights));
                        s.panels.insights.error = None;
                        s.panels.insights.sync_selection();
                    }
                    Err(err) => {
                        s.panels.insights.error = Some(tf!(
                            "Failed to scan codebase: {err:#}",
                            "扫描代码工程失败：{err:#}"
                        ));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn ensure_files_tree(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<file_tree::FileTree>> {
        let root = self.view.work_dir.clone()?;
        let expanded = self.is_right_sidebar_expanded();
        let files = self.panels.files.get_or_insert_with(|| {
            let tree = cx.new(|cx| {
                let mut tree = file_tree::FileTree::new(root, cx);
                tree.panel_expanded = expanded;
                tree
            });
            cx.subscribe_in(&tree, window, |s, _, event, w, cx| match event {
                file_tree::FileTreeEvent::ToggleExpand => {
                    s.click(Click::ToggleRightSidebarExpand, w, cx);
                }
                file_tree::FileTreeEvent::OpenImagePreview(modal) => {
                    s.click(Click::OpenImagePreview(modal.clone()), w, cx);
                }
                file_tree::FileTreeEvent::AnnotateSelection {
                    preview,
                    context,
                    comment,
                    screenshot_png,
                } => match s.insert_context_annotation_into_composer(
                    context.clone(),
                    comment.clone(),
                    screenshot_png.clone(),
                    w,
                    cx,
                ) {
                    Ok(message) => {
                        let _ = preview.update(cx, |p, cx| p.finish_annotation(w, cx));
                        s.push_notice(notices::NoticeLevel::Success, message, cx);
                    }
                    Err(reason) => {
                        s.push_notice(notices::NoticeLevel::Warning, reason, cx);
                    }
                },
            })
            .detach();
            tree
        });
        Some(files.clone())
    }

    pub(super) fn open_insights_source(
        &mut self,
        abs_path: PathBuf,
        line_1_based: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(tree) = self.ensure_files_tree(window, cx) {
            self.click(Click::SideTab(SideTab::Files), window, cx);
            let zero_based = line_1_based.and_then(|l| l.checked_sub(1));
            tree.update(cx, |tree, cx| {
                tree.open_preview(abs_path.as_path().into(), zero_based, cx);
            });
        }
    }

    pub(super) fn send_insights_diagnosis_to_ai(
        &mut self,
        label: String,
        summary: String,
        report: String,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.panels.expanded {
            self.panels.expanded = false;
        }
        let context = ContextAttachment {
            label,
            summary,
            content: report,
        };
        match self.insert_context_annotation_into_composer(context, prompt, None, window, cx) {
            Ok(msg) => self.push_notice(notices::NoticeLevel::Success, msg, cx),
            Err(reason) => self.push_notice(notices::NoticeLevel::Warning, reason, cx),
        }
        cx.notify();
    }

    pub(super) fn code_insights_panel(
        &self,
        width: f32,
        viewport_h: f32,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let state = &self.panels.insights;
        let expanded = self.is_right_sidebar_expanded();
        let wide_split = expanded && width >= 780.0;

        let header = row()
            .flex_shrink_0()
            .px_3p5()
            .pt_3()
            .pb_2()
            .gap_2()
            .items_center()
            .child(
                Icon::new(Asset::Layers)
                    .with_size(px(15.))
                    .text_color(cx.theme().ring)
                    .flex_shrink_0(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t("AI Maintainability", "AI 可维护性")),
            )
            .when_some(state.data.as_ref(), |r, data| {
                r.child(
                    div()
                        .text_xs()
                        .text_color(surfaces.mut_fg)
                        .flex_shrink_0()
                        .child(if expanded {
                            tf!(
                                "{} files · {} valid commits · {}ms",
                                "{} 文件 · 有效提交 {} · {}ms",
                                data.files.len(),
                                data.valid_commit_count,
                                data.scan_ms
                            )
                        } else {
                            format!("{}ms", data.scan_ms)
                        }),
                )
            })
            .child(
                Button::new("code-insights-refresh")
                    .ghost()
                    .small()
                    .size(px(26.))
                    .px_0()
                    .rounded(px(7.))
                    .disabled(state.loading)
                    .when(!state.loading, |b| b.cursor_pointer())
                    .tooltip(t("Rescan AI maintainability", "重新扫描 AI 可维护性"))
                    .accessibility_label(t("Rescan AI maintainability", "重新扫描 AI 可维护性"))
                    .icon(
                        Icon::new(Asset::RotateCw)
                            .with_size(px(13.5))
                            .text_color(surfaces.soft),
                    )
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.ensure_code_insights(true, cx);
                    })),
            )
            .child(self.panel_expand_button("code-insights-expand", 26., 7., &surfaces, cx));

        if state.loading && state.data.is_none() {
            return col().size_full().min_h_0().min_w_0().child(header).child(
                col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2p5()
                    .child(Spinner::new().with_size(px(20.)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(surfaces.sub)
                            .child(t(
                                "Analyzing edit windows, Git co-changes, duplicate anchors, and test entrypoints…",
                                "正在分析编辑窗口、Git 共变、重复锚点与验证入口…",
                            )),
                    ),
            );
        }

        if let Some(err) = &state.error
            && state.data.is_none()
        {
            return col().size_full().min_h_0().min_w_0().child(header).child(
                div()
                    .px_3p5()
                    .py_2()
                    .child(error_message("code-insights-error", err, cx)),
            );
        }

        let Some(data) = state.data.clone() else {
            return col().size_full().min_h_0().min_w_0().child(header).child(
                col().flex_1().items_center().justify_center().child(
                    Button::new("code-insights-start")
                        .small()
                        .cursor_pointer()
                        .label(t("Scan AI Maintainability", "开始扫描 AI 可维护性"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.ensure_code_insights(true, cx);
                        })),
                ),
            );
        };

        if data.files.is_empty() {
            return col().size_full().min_h_0().min_w_0().child(header).child(
                col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .px_6()
                    .gap_1p5()
                    .child(
                        Icon::new(Asset::FileCode)
                            .with_size(px(24.))
                            .text_color(surfaces.mut_fg),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(surfaces.soft)
                            .child(t("No analyzable source files detected", "未检测到可分析的源代码文件")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(surfaces.mut_fg)
                            .child(t(
                                "Supports Rust, TS/JS, Python, Go, and common text source files",
                                "支持 Rust、TS/JS、Python、Go 及常见文本源码",
                            )),
                    ),
            );
        }

        let summary_strip = self.render_insights_summary(&data, &surfaces, cx);

        if wide_split {
            let content_w = (width - 28.0).max(680.0);
            let left_w = (content_w * 0.56).floor();
            let treemap_w = (left_w - 22.0).max(260.0);
            let treemap_h = (viewport_h - 350.0).clamp(240.0, 460.0);

            let left_col = VerticalScroll::new(
                col()
                    .id("code-insights-left-scroll")
                    .w_full()
                    .gap_2p5()
                    .pb_3()
                    .child(self.render_treemap_card(
                        &data,
                        treemap_w,
                        treemap_h,
                        EXPANDED_TREEMAP_TOP_FILES,
                        &surfaces,
                        cx,
                    ))
                    .when_some(self.selected_insights_file(&data), |d, selected_file| {
                        d.child(self.render_selected_file_card(
                            &data,
                            selected_file,
                            true,
                            &surfaces,
                            cx,
                        ))
                    }),
            )
            .scrollbar()
            .w(px(left_w))
            .h_full()
            .flex_shrink_0();

            let right_col = VerticalScroll::new(
                col()
                    .id("code-insights-right-scroll")
                    .w_full()
                    .pb_3()
                    .child(self.render_leaderboard_card(&data, &surfaces, cx)),
            )
            .scrollbar()
            .flex_1()
            .h_full();

            col()
                .size_full()
                .min_h_0()
                .min_w_0()
                .child(header)
                .child(div().px_3p5().pb_2p5().child(summary_strip))
                .child(
                    row()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .px_3p5()
                        .gap_3()
                        .items_stretch()
                        .child(left_col)
                        .child(right_col),
                )
        } else {
            let treemap_w = (width - 46.0).max(220.0);
            let body = VerticalScroll::new(
                col()
                    .id("code-insights-compact-scroll")
                    .w_full()
                    .px_3()
                    .pb_3()
                    .gap_2p5()
                    .child(summary_strip)
                    .child(self.render_treemap_card(
                        &data,
                        treemap_w,
                        COMPACT_TREEMAP_HEIGHT,
                        COMPACT_TREEMAP_TOP_FILES,
                        &surfaces,
                        cx,
                    ))
                    .when_some(self.selected_insights_file(&data), |d, selected_file| {
                        d.child(self.render_selected_file_card(
                            &data,
                            selected_file,
                            false,
                            &surfaces,
                            cx,
                        ))
                    })
                    .child(self.render_leaderboard_card(&data, &surfaces, cx)),
            )
            .scrollbar()
            .flex_1();

            col()
                .size_full()
                .min_h_0()
                .min_w_0()
                .child(header)
                .child(body)
        }
    }

    fn selected_insights_file<'a>(&self, data: &'a WorkspaceInsights) -> Option<&'a FileMetrics> {
        let sel = self.panels.insights.selected_file.as_deref()?;
        data.files.iter().find(|f| f.rel_path == sel)
    }

    fn render_insights_summary(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &App,
    ) -> Div {
        let high_color = if data.high_difficulty_files > 0 {
            surfaces.negative
        } else {
            surfaces.positive
        };
        let win_color = if data.huge_window_functions > 0 {
            surfaces.warning
        } else {
            surfaces.positive
        };
        let ver_color = if data.verification_pending_functions > 0 {
            surfaces.warning
        } else {
            surfaces.positive
        };

        let metric_cell = |title: &'static str, value: String, sub: String, accent: Hsla| {
            col()
                .flex_1()
                .min_w_0()
                .px_2p5()
                .py_2()
                .rounded(px(10.))
                .bg(surfaces.card)
                .border_1()
                .border_color(surfaces.line)
                .gap_0p5()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(surfaces.mut_fg)
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::BOLD)
                        .text_color(accent)
                        .truncate()
                        .child(value),
                )
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(surfaces.sub)
                        .truncate()
                        .child(sub),
                )
        };

        row()
            .w_full()
            .gap_1p5()
            .child(metric_cell(
                t("Read Volume", "阅读总量"),
                format!("{} T", format_tokens_u64(data.total_tokens)),
                tf!(
                    "{} files · {}% coverage",
                    "{} 文件 · 可用 {}%",
                    data.files.len(),
                    data.avg_evidence_coverage
                ),
                cx.theme().foreground,
            ))
            .child(metric_cell(
                t("Hard Files", "高难度文件"),
                format!("{}", data.high_difficulty_files),
                tf!(
                    "{}% of tokens",
                    "占 {}% Token",
                    data.high_difficulty_token_percent()
                ),
                high_color,
            ))
            .child(metric_cell(
                t("Huge Windows", "超大窗口"),
                format!("{}", data.huge_window_functions),
                t(">3k T prod functions", ">3k T 生产函数").into(),
                win_color,
            ))
            .child(metric_cell(
                t("Needs Tests", "验证待补"),
                format!("{}", data.verification_pending_functions),
                t("Missing direct tests", "缺直接验证函数").into(),
                ver_color,
            ))
    }

    fn render_treemap_card(
        &self,
        data: &WorkspaceInsights,
        canvas_w: f32,
        canvas_h: f32,
        top_limit: usize,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.panels.insights;
        let metric = state.metric;
        let dark = cx.theme().is_dark();

        let scoped_indices = data.files_in_scope(&state.scope_dir);
        let mut by_tokens = scoped_indices;
        by_tokens.sort_by(|&a, &b| data.files[b].total_tokens.cmp(&data.files[a].total_tokens));

        // 保留 Top N 个最大 Token 文件，其余全部合并为最后一个真实的“聚合块”以保持面积严格等比例
        let tail_indices: Vec<usize> = if by_tokens.len() > top_limit {
            by_tokens.split_off(top_limit)
        } else {
            Vec::new()
        };
        let tail_tokens: u64 = tail_indices
            .iter()
            .map(|&idx| data.files[idx].total_tokens as u64)
            .sum();
        let tail_high_count: usize = tail_indices
            .iter()
            .filter(|&&idx| data.files[idx].is_high_difficulty())
            .count();

        let mut items: Vec<(usize, f32)> = by_tokens
            .iter()
            .map(|&idx| (idx, (data.files[idx].total_tokens.max(16)) as f32))
            .collect();
        if !tail_indices.is_empty() && tail_tokens > 0 {
            items.push((AGGREGATE_TILE_SENTINEL, tail_tokens as f32));
        }
        let rects = layout_treemap(&items, canvas_w, canvas_h);

        let metric_pills = row()
            .gap_1()
            .flex_wrap()
            .children(ColorMetric::ALL.into_iter().map(|m| {
                let active = m == metric;
                div()
                    .id(("treemap-metric", m as usize))
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .border_1()
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(surfaces.tint)
                            .border_color(surfaces.accent_edge)
                            .text_color(cx.theme().ring)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active, |d| {
                        d.border_color(transparent_black())
                            .text_color(surfaces.sub)
                            .hover(|s| s.bg(surfaces.over).text_color(cx.theme().foreground))
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.panels.insights.metric = m;
                        s.panels.insights.sync_selection();
                        cx.notify();
                    }))
                    .child(m.label())
            }));

        let breadcrumbs = self.render_scope_breadcrumbs(data, &state.scope_dir, surfaces, cx);
        let tail_count = tail_indices.len();

        let tiles = rects.into_iter().filter_map(|r| {
            if r.w < 4.0 || r.h < 4.0 {
                return None;
            }
            if r.index == AGGREGATE_TILE_SENTINEL {
                let (bg, border, fg, sub_fg) = treemap_palette(None, false, dark, cx);
                let show_name = r.w >= 48.0 && r.h >= 20.0;
                let show_meta = r.w >= 70.0 && r.h >= 38.0;
                let tip = tf!(
                    "Aggregate of {tail_count} smaller files\nTotal read cost: ~{} tokens\nHigh-difficulty files: {tail_high_count}\nClick to view the difficulty leaderboard",
                    "其余 {tail_count} 个较小文件聚合块\n累计阅读成本：约 {} Token\n其中高难度文件：{tail_high_count} 个\n点击切换至接手难度榜单查看明细",
                    format_tokens_u64(tail_tokens)
                );
                return Some(
                    div()
                        .id("treemap-tile-aggregate")
                        .absolute()
                        .left(px(r.x))
                        .top(px(r.y))
                        .w(px(r.w))
                        .h(px(r.h))
                        .p(px(1.25))
                        .cursor_pointer()
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.panels.insights.leaderboard = LeaderboardTab::Difficulty;
                            cx.notify();
                        }))
                        .child(
                            col()
                                .size_full()
                                .rounded(px(5.5))
                                .bg(bg)
                                .border_1()
                                .border_color(border)
                                .px_1p5()
                                .py_1()
                                .overflow_hidden()
                                .justify_between()
                                .when(show_name, |d| {
                                    d.child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_size(px(11.))
                                            .line_height(px(14.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(fg)
                                            .child(tf!(
                                                "{tail_count} more files",
                                                "其余 {tail_count} 文件"
                                            )),
                                    )
                                })
                                .when(show_meta, |d| {
                                    d.child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_size(px(10.))
                                            .line_height(px(12.5))
                                            .text_color(sub_fg)
                                            .child(format!("{} T", format_tokens_u64(tail_tokens))),
                                    )
                                }),
                        ),
                );
            }

            let file = data.files.get(r.index)?;
            let selected = state.selected_file.as_deref() == Some(file.rel_path.as_str());
            let intensity = file.color_intensity(metric);
            let (bg, border, fg, sub_fg) = treemap_palette(intensity, selected, dark, cx);

            let rel_path = file.rel_path.clone();
            let abs_path = file.abs_path.clone();
            let jump_line = file.functions.first().map(|f| f.start_line);
            let tip = file_tooltip_text(file);

            let show_name = r.w >= 44.0 && r.h >= 20.0;
            let show_meta = r.w >= 68.0 && r.h >= 38.0;
            let meta_text = match metric {
                ColorMetric::Difficulty => format!(
                    "{} T · {}",
                    format_tokens_short(file.total_tokens),
                    file.difficulty_score
                        .map(|s| format!("D{s}"))
                        .unwrap_or_else(|| t("N/A", "灰").into())
                ),
                ColorMetric::EditWindow => {
                    tf!(
                        "Win {} T",
                        "窗 {} T",
                        format_tokens_short(file.max_fn_tokens)
                    )
                }
                ColorMetric::ChangeCoupling => {
                    if let Some(link) = file.coupling_links.first() {
                        format!(
                            "{} {}/{}",
                            link.kind.label(),
                            link.co_commits,
                            link.source_commits
                        )
                    } else if file.coupling_score.is_some() {
                        tf!("Fan-in {}", "扇入 {}", file.fan_in_files.len())
                    } else {
                        t("Low history", "历史不足").into()
                    }
                }
                ColorMetric::Patchability => tf!(
                    "Dup {}% · Anc {}%",
                    "重{}% · 锚{}%",
                    (file.duplicate_ratio * 100.0).round() as u32,
                    (file.ambiguous_anchor_ratio * 100.0).round() as u32
                ),
                ColorMetric::Verifiability => file.verification_level.label().into(),
            };

            Some(
                div()
                    .id(("treemap-tile", r.index))
                    .absolute()
                    .left(px(r.x))
                    .top(px(r.y))
                    .w(px(r.w))
                    .h(px(r.h))
                    .p(px(1.25))
                    .cursor_pointer()
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        if s.panels.insights.selected_file.as_deref() == Some(rel_path.as_str()) {
                            s.open_insights_source(abs_path.clone(), jump_line, window, cx);
                        } else {
                            s.panels.insights.selected_file = Some(rel_path.clone());
                            cx.notify();
                        }
                    }))
                    .child(
                        col()
                            .size_full()
                            .rounded(px(5.5))
                            .bg(bg)
                            .border_1()
                            .when(selected, |d| d.border_2())
                            .border_color(border)
                            .px_1p5()
                            .py_1()
                            .overflow_hidden()
                            .justify_between()
                            .when(show_name, |d| {
                                d.child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_size(px(11.))
                                        .line_height(px(14.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(fg)
                                        .child(file.file_name.clone()),
                                )
                            })
                            .when(show_meta, |d| {
                                d.child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_size(px(10.))
                                        .line_height(px(12.5))
                                        .text_color(sub_fg)
                                        .child(meta_text),
                                )
                            }),
                    ),
            )
        });

        col()
            .w_full()
            .p_2p5()
            .rounded(px(12.))
            .bg(surfaces.card)
            .border_1()
            .border_color(surfaces.line)
            .gap_2()
            .child(
                col()
                    .w_full()
                    .gap_1p5()
                    .child(breadcrumbs)
                    .child(metric_pills),
            )
            .child(
                div()
                    .relative()
                    .w(px(canvas_w))
                    .h(px(canvas_h))
                    .rounded(px(8.))
                    .bg(surfaces.inset)
                    .overflow_hidden()
                    .children(tiles),
            )
            .child(
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap_1()
                    .text_size(px(10.5))
                    .text_color(surfaces.mut_fg)
                    .child(
                        row()
                            .items_center()
                            .gap_1p5()
                            .child(t("Area = Full-file tokens", "面积 = 全文 Token"))
                            .child("·")
                            .child(
                                row()
                                    .items_center()
                                    .gap_1()
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.positive))
                                    .child(t("Easy", "易"))
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.warning))
                                    .child(t("Watch", "注"))
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.negative))
                                    .child(t("Hard", "难"))
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.mut_fg))
                                    .child(t("N/A", "未知")),
                            ),
                    ),
            )
    }

    fn render_scope_breadcrumbs(
        &self,
        data: &WorkspaceInsights,
        scope_dir: &str,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_root = scope_dir.is_empty();
        let mut crumbs = row().items_center().gap_1().flex_1().min_w_0();

        crumbs = crumbs.child(
            div()
                .id("insights-scope-root")
                .px_1p5()
                .py_0p5()
                .rounded(px(5.))
                .text_xs()
                .when(is_root, |d| {
                    d.font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                })
                .when(!is_root, |d| {
                    d.text_color(surfaces.sub)
                        .cursor_pointer()
                        .hover(|s| s.bg(surfaces.over).text_color(cx.theme().foreground))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.panels.insights.scope_dir.clear();
                            s.panels.insights.sync_selection();
                            cx.notify();
                        }))
                })
                .child(t("All modules", "全部模块")),
        );

        if !is_root {
            let mut acc = String::new();
            let segments: Vec<&str> = scope_dir.split('/').filter(|s| !s.is_empty()).collect();
            for (i, seg) in segments.iter().enumerate() {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(seg);
                let target_scope = acc.clone();
                let is_last = i + 1 == segments.len();
                crumbs = crumbs
                    .child(
                        Icon::new(Asset::ChevronRight)
                            .with_size(px(11.))
                            .text_color(surfaces.mut_fg),
                    )
                    .child(
                        div()
                            .id(("insights-scope-seg", i))
                            .px_1p5()
                            .py_0p5()
                            .rounded(px(5.))
                            .text_xs()
                            .truncate()
                            .when(is_last, |d| {
                                d.font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().ring)
                                    .bg(surfaces.tint)
                            })
                            .when(!is_last, |d| {
                                d.text_color(surfaces.sub)
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(surfaces.over).text_color(cx.theme().foreground)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.panels.insights.scope_dir = target_scope.clone();
                                        s.panels.insights.sync_selection();
                                        cx.notify();
                                    }))
                            })
                            .child((*seg).to_owned()),
                    );
            }
        }

        // 模块下钻选择器（将原“模块分布”榜融合到面包屑筛选入口中）
        let weak = cx.weak_entity();
        let modules = data.modules.clone();
        let active_scope = scope_dir.to_owned();
        let module_picker = Popover::new("insights-module-picker")
            .anchor(Anchor::BottomRight)
            .p_1p5()
            .w(px(268.))
            .bg(cx.theme().popover)
            .rounded(px(12.))
            .border_1()
            .border_color(surfaces.line)
            .shadow(Surfaces::pane_shadow(cx))
            .trigger(
                Button::new("insights-module-picker-trigger")
                    .ghost()
                    .small()
                    .h(px(22.))
                    .px_1p5()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .tooltip(t(
                        "Filter and drill down treemap & lists by directory",
                        "按子目录筛选并下钻热力图与榜单",
                    ))
                    .child(
                        row()
                            .items_center()
                            .gap_1()
                            .text_size(px(11.))
                            .text_color(surfaces.sub)
                            .child(Icon::new(Asset::Folder).with_size(px(12.)))
                            .child(t("Drill down", "下钻目录"))
                            .child(Icon::new(Asset::ChevronDown).with_size(px(11.))),
                    ),
            )
            .content(move |_, _, cx| {
                let surfaces = Surfaces::new(cx);
                let weak_all = weak.clone();
                let mut list = col().w_full().gap_0p5().max_h(px(300.)).overflow_hidden();
                list = list.child(
                    row()
                        .id("module-pick-all")
                        .w_full()
                        .px_2()
                        .py_1()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(active_scope.is_empty(), |r| r.bg(surfaces.tint))
                        .hover(|s| s.bg(surfaces.over))
                        .items_center()
                        .justify_between()
                        .on_click(move |_, _, cx| {
                            let _ = weak_all.update(cx, |s, cx| {
                                s.panels.insights.scope_dir.clear();
                                s.panels.insights.sync_selection();
                                cx.notify();
                            });
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(t("All modules", "全部模块")),
                        )
                        .child(
                            div()
                                .text_size(px(10.5))
                                .text_color(surfaces.mut_fg)
                                .child(tf!("{} modules", "{} 个模块", modules.len())),
                        ),
                );
                for (i, m) in modules.iter().take(18).enumerate() {
                    let weak_m = weak.clone();
                    let dir = m.dir_path.clone();
                    let is_cur = !dir.is_empty() && active_scope == dir;
                    let high_cnt = m.high_difficulty_files;
                    list = list.child(
                        row()
                            .id(("module-pick-item", i))
                            .w_full()
                            .px_2()
                            .py_1()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .when(is_cur, |r| r.bg(surfaces.tint))
                            .hover(|s| s.bg(surfaces.over))
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .on_click(move |_, _, cx| {
                                let target = dir.clone();
                                let _ = weak_m.update(cx, |s, cx| {
                                    s.panels.insights.scope_dir = target;
                                    s.panels.insights.sync_selection();
                                    cx.notify();
                                });
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_xs()
                                    .truncate()
                                    .child(m.display_name.clone()),
                            )
                            .child(
                                row()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_1p5()
                                    .text_size(px(10.5))
                                    .when(high_cnt > 0, |r| {
                                        r.child(
                                            div()
                                                .text_color(surfaces.negative)
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(tf!("{high_cnt} hard", "{high_cnt}高难")),
                                        )
                                    })
                                    .child(div().text_color(surfaces.mut_fg).child(tf!(
                                        "{} files · {} T",
                                        "{} 文件 · {} T",
                                        m.file_count,
                                        format_tokens_u64(m.total_tokens)
                                    ))),
                            ),
                    );
                }
                list
            });

        row()
            .w_full()
            .items_center()
            .justify_between()
            .gap_2()
            .child(crumbs)
            .child(module_picker)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        agent::Agent,
        code_insights::ColorMetric,
        store::Store,
        ui::{SideTab, Workspace},
    };

    #[gpui::test]
    fn insights_shortcut_opens_panel_and_scans_ai_maintainability(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let src_dir = root.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("core.rs"),
            "pub fn process_payload(v: i32) -> i32 {\n    if v > 10 {\n        for i in 0..v {\n            if i % 2 == 0 {\n                return i;\n            }\n        }\n    }\n    0\n}\n\n#[cfg(test)]\nmod core_tests {\n    #[test]\n    fn checks_process_payload() { assert_eq!(super::process_payload(12), 0); }\n}\n",
        )
        .unwrap();

        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let work_dir = root.path().to_path_buf();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.view.library = store.library;
            ws.view.work_dir = Some(work_dir);
            ws.view.is_git = false;
            ws.panels.open = false;
            ws.focus.focus(w, cx);
            ws
        });

        cx.simulate_keystrokes("ctrl-6");
        cx.run_until_parked();

        workspace.read_with(cx, |ws, _| {
            assert!(ws.panels.open);
            assert_eq!(ws.active_side_tab(), Some(SideTab::Insights));
            assert_eq!(ws.panels.insights.metric, ColorMetric::Difficulty);
            let data = ws.panels.insights.data.as_ref().expect("insights scanned");
            assert_eq!(data.files.len(), 1);
            assert_eq!(data.files[0].file_name, "core.rs");
            assert!(data.files[0].total_tokens > 0);
            assert!(data.files[0].inline_test_count >= 1);
            assert_eq!(
                ws.panels.insights.selected_file.as_deref(),
                Some("src/core.rs")
            );
        });
    }
}
