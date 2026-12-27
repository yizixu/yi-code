use super::{scroll_edges::VerticalScroll, *};
use crate::{
    attachment::ContextAttachment,
    code_insights::{
        self, ColorMetric, FileMetrics, FunctionRankEntry, ModuleSummary, QualityTag,
        WorkspaceInsights, format_file_diagnosis_report, format_function_diagnosis_report,
        layout_treemap,
    },
};
use gpui::{
    assets::IconName as Asset,
    component::{spinner::Spinner, tooltip::Tooltip},
};
use std::{path::PathBuf, sync::Arc};

const COMPACT_TREEMAP_HEIGHT: f32 = 208.0;
const COMPACT_TREEMAP_MAX_TILES: usize = 36;
const EXPANDED_TREEMAP_MAX_TILES: usize = 64;
const LEADERBOARD_LIMIT: usize = 40;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum LeaderboardTab {
    #[default]
    HotspotFiles,
    ComplexFunctions,
    Modules,
}

impl LeaderboardTab {
    const ALL: [Self; 3] = [Self::HotspotFiles, Self::ComplexFunctions, Self::Modules];

    fn label(self) -> &'static str {
        match self {
            Self::HotspotFiles => "高危文件",
            Self::ComplexFunctions => "复杂函数",
            Self::Modules => "模块分布",
        }
    }
}

#[derive(Default)]
pub(super) struct CodeInsightsState {
    pub(super) data: Option<Arc<WorkspaceInsights>>,
    pub(super) loading: bool,
    pub(super) scan_seq: u64,
    pub(super) error: Option<String>,
    pub(super) metric: ColorMetric,
    pub(super) leaderboard: LeaderboardTab,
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
    // Interpolate in RGB space via Rgba to avoid hue wrap-around artifacts between green and red.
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
    intensity: f32,
    selected: bool,
    dark: bool,
    surfaces: &Surfaces,
    cx: &App,
) -> (Hsla, Hsla, Hsla, Hsla) {
    let t = intensity.clamp(0.0, 1.0);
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
    let border = if selected {
        cx.theme().ring
    } else if dark {
        Hsla::from(rgba(0xffffff22))
    } else {
        Hsla::from(rgba(0x1f29371f))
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
    let sub_fg = fg.opacity(if dark { 0.78 } else { 0.76 });
    let _ = surfaces;
    (bg, border, fg, sub_fg)
}

fn risk_badge_color(score: u8, surfaces: &Surfaces) -> Hsla {
    if score >= 65 {
        surfaces.negative
    } else if score >= 38 {
        surfaces.warning
    } else {
        surfaces.positive
    }
}

fn health_score_color(score: u8, surfaces: &Surfaces) -> Hsla {
    if score >= 75 {
        surfaces.positive
    } else if score >= 55 {
        surfaces.warning
    } else {
        surfaces.negative
    }
}

fn format_compact_lines(lines: u64) -> String {
    if lines >= 1_000_000 {
        format!("{:.1}M", lines as f64 / 1_000_000.0)
    } else if lines >= 10_000 {
        format!("{:.1}k", lines as f64 / 1_000.0)
    } else if lines >= 1_000 {
        format!("{:.2}k", lines as f64 / 1_000.0)
    } else {
        lines.to_string()
    }
}

fn file_tooltip_text(file: &FileMetrics) -> String {
    let mut lines = vec![
        file.rel_path.clone(),
        format!(
            "{} · 有效 {} 行（总 {} 行）· 函数 {} 个",
            file.language.label(),
            file.code_lines,
            file.total_lines,
            file.function_count
        ),
        format!(
            "综合风险 {}/100 · 分支复杂度 {} · 最大嵌套 {} 层",
            file.risk_score, file.complexity, file.max_nesting
        ),
    ];
    if file.churn_commits > 0 {
        lines.push(format!("近 90 天 Git 提交修改：{} 次", file.churn_commits));
    }
    if !file.tags.is_empty() {
        let tags: Vec<&str> = file.tags.iter().map(|t| t.label()).collect();
        lines.push(format!("风险标签：{}", tags.join(" / ")));
    }
    lines.push("单击查看解剖 · 再次点击打开源码".into());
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
                        s.panels.insights.error = Some(format!("扫描代码工程失败：{err:#}"));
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
                file_tree::FileTreeEvent::OpenImagePreview(preview) => {
                    s.click(Click::OpenImagePreview(preview.clone()), w, cx);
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

    fn open_insights_source(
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

    fn send_insights_diagnosis_to_ai(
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
                    .child("代码工程质量"),
            )
            .when_some(state.data.as_ref(), |r, data| {
                r.child(
                    div()
                        .text_xs()
                        .text_color(surfaces.mut_fg)
                        .flex_shrink_0()
                        .child(format!("{}ms", data.scan_ms)),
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
                    .tooltip("重新扫描代码质量")
                    .accessibility_label("重新扫描代码质量")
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
                            .child("正在扫描工程复杂度与 Git 演化热度…"),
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
                        .label("开始扫描代码质量")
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
                            .child("未检测到可分析的源代码文件"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(surfaces.mut_fg)
                            .child("支持 Rust、TS/JS、Python、Go、C/C++、Java、Kotlin、Swift 等"),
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
                        EXPANDED_TREEMAP_MAX_TILES,
                        &surfaces,
                        cx,
                    ))
                    .when_some(self.selected_insights_file(&data), |d, selected_file| {
                        d.child(self.render_selected_file_card(selected_file, true, &surfaces, cx))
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
                        COMPACT_TREEMAP_MAX_TILES,
                        &surfaces,
                        cx,
                    ))
                    .when_some(self.selected_insights_file(&data), |d, selected_file| {
                        d.child(self.render_selected_file_card(selected_file, false, &surfaces, cx))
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
        let health_color = health_score_color(data.health_score, surfaces);
        let hotspot_color = if data.hotspot_file_count > 0 {
            surfaces.negative
        } else {
            surfaces.positive
        };
        let fn_color = if data.issue_function_count > 0 {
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
                "健康指数",
                format!("{} 分", data.health_score),
                data.health_grade().into(),
                health_color,
            ))
            .child(metric_cell(
                "代码规模",
                format_compact_lines(data.total_code_lines),
                format!("{} 个文件", data.files.len()),
                cx.theme().foreground,
            ))
            .child(metric_cell(
                "高危热点",
                format!("{}", data.hotspot_file_count),
                "重点关注文件".into(),
                hotspot_color,
            ))
            .child(metric_cell(
                "超标函数",
                format!("{}", data.issue_function_count),
                "超长或高复杂".into(),
                fn_color,
            ))
    }

    fn render_treemap_card(
        &self,
        data: &WorkspaceInsights,
        canvas_w: f32,
        canvas_h: f32,
        max_tiles: usize,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.panels.insights;
        let metric = state.metric;
        let dark = cx.theme().is_dark();

        let scoped_indices = data.files_in_scope(&state.scope_dir);
        let mut by_size = scoped_indices.clone();
        by_size.sort_by(|&a, &b| data.files[b].code_lines.cmp(&data.files[a].code_lines));
        let hidden_tail = by_size.len().saturating_sub(max_tiles);
        by_size.truncate(max_tiles);

        let items: Vec<(usize, f32)> = by_size
            .iter()
            .map(|&idx| (idx, (data.files[idx].code_lines.max(12)) as f32))
            .collect();
        let rects = layout_treemap(&items, canvas_w, canvas_h);

        let metric_pills = row()
            .gap_1()
            .children(ColorMetric::ALL.into_iter().map(|m| {
                let active = m == metric;
                let disabled = m == ColorMetric::GitChurn && (!data.is_git || data.max_churn == 0);
                div()
                    .id(("treemap-metric", m as usize))
                    .px_2()
                    .py_0p5()
                    .rounded(px(6.))
                    .text_size(px(11.))
                    .border_1()
                    .when(active, |d| {
                        d.bg(surfaces.tint)
                            .border_color(surfaces.accent_edge)
                            .text_color(cx.theme().ring)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!active && !disabled, |d| {
                        d.border_color(transparent_black())
                            .text_color(surfaces.sub)
                            .cursor_pointer()
                            .hover(|s| s.bg(surfaces.over).text_color(cx.theme().foreground))
                    })
                    .when(disabled, |d| {
                        d.border_color(transparent_black())
                            .text_color(surfaces.mut_fg.opacity(0.45))
                    })
                    .when(disabled, |d| {
                        d.tooltip(|w, cx| {
                            Tooltip::new("当前目录暂无近 90 天 Git 提交记录").build(w, cx)
                        })
                    })
                    .when(!disabled, |d| {
                        d.on_click(cx.listener(move |s, _, _, cx| {
                            s.panels.insights.metric = m;
                            s.panels.insights.sync_selection();
                            cx.notify();
                        }))
                    })
                    .child(m.label())
            }));

        let breadcrumbs = self.render_scope_breadcrumbs(&state.scope_dir, surfaces, cx);

        let tiles = rects.into_iter().filter_map(|r| {
            if r.w < 4.0 || r.h < 4.0 {
                return None;
            }
            let file = data.files.get(r.index)?;
            let selected = state.selected_file.as_deref() == Some(file.rel_path.as_str());
            let intensity = file.intensity(metric, data.max_churn);
            let (bg, border, fg, sub_fg) = treemap_palette(intensity, selected, dark, surfaces, cx);

            let rel_path = file.rel_path.clone();
            let abs_path = file.abs_path.clone();
            let jump_line = file.functions.first().map(|f| f.start_line);
            let tip = file_tooltip_text(file);

            let show_name = r.w >= 44.0 && r.h >= 20.0;
            let show_meta = r.w >= 68.0 && r.h >= 38.0;
            let meta_text = match metric {
                ColorMetric::OverallRisk => format!("{}行 · R{}", file.code_lines, file.risk_score),
                ColorMetric::Complexity => format!("C{} · 嵌{}", file.complexity, file.max_nesting),
                ColorMetric::GitChurn => {
                    format!("{}次提交 · {}行", file.churn_commits, file.code_lines)
                }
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
                row()
                    .w_full()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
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
                    .text_size(px(10.5))
                    .text_color(surfaces.mut_fg)
                    .child(
                        row()
                            .items_center()
                            .gap_1p5()
                            .child("面积 = 代码行数")
                            .child("·")
                            .child(
                                row()
                                    .items_center()
                                    .gap_1()
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.positive))
                                    .child("健康")
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.warning))
                                    .child("关注")
                                    .child(div().size(px(7.)).rounded_full().bg(surfaces.negative))
                                    .child("高危"),
                            ),
                    )
                    .when(hidden_tail > 0, |r| {
                        r.child(format!("已聚合其余 {hidden_tail} 个小文件"))
                    }),
            )
    }

    fn render_scope_breadcrumbs(
        &self,
        scope_dir: &str,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row_el = row().items_center().gap_1().min_w_0();
        let is_root = scope_dir.is_empty();
        row_el = row_el.child(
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
                .child("全部模块"),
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
                row_el = row_el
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
        row_el
    }

    fn render_selected_file_card(
        &self,
        file: &FileMetrics,
        expanded: bool,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let score_color = risk_badge_color(file.risk_score, surfaces);
        let open_path = file.abs_path.clone();
        let top_line = file.functions.first().map(|f| f.start_line);

        let diag_label = format!("代码质量诊断 · {}", file.file_name);
        let diag_summary = format!(
            "风险 {}/100 · {} 行 · 分支 {}",
            file.risk_score, file.code_lines, file.complexity
        );
        let diag_report = format_file_diagnosis_report(file);
        let diag_prompt = format!(
            "请结合 `{}` 的代码质量指标审查该文件的主要复杂度与耦合来源，并给出安全、渐进式的拆分重构方案。",
            file.rel_path
        );

        let fn_limit = if expanded { 5 } else { 3 };
        let fn_rows = file
            .functions
            .iter()
            .take(fn_limit)
            .enumerate()
            .map(|(i, func)| {
                let fn_abs = file.abs_path.clone();
                let line = func.start_line;
                let fn_color = risk_badge_color(func.risk_score, surfaces);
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
                            .gap_2()
                            .text_size(px(10.5))
                            .child(div().text_color(surfaces.sub).child(format!(
                                "{}行 · C{} · 嵌{}",
                                func.code_lines, func.complexity, func.max_nesting
                            )))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(fn_color)
                                    .child(format!("R{}", func.risk_score)),
                            ),
                    )
            });

        col()
            .w_full()
            .p_2p5()
            .rounded(px(12.))
            .bg(surfaces.card)
            .border_1()
            .border_color(surfaces.accent_edge)
            .gap_2()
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
                                div()
                                    .text_size(px(11.))
                                    .text_color(surfaces.sub)
                                    .truncate()
                                    .child(format!(
                                        "有效 {} 行 · 函数 {} 个 · 分支 {} · 最大嵌套 {} 层{}",
                                        file.code_lines,
                                        file.function_count,
                                        file.complexity,
                                        file.max_nesting,
                                        if file.churn_commits > 0 {
                                            format!(" · 90天改 {} 次", file.churn_commits)
                                        } else {
                                            String::new()
                                        }
                                    )),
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
                            .child(format!("风险 {}", file.risk_score)),
                    ),
            )
            .when(!file.tags.is_empty(), |d| {
                d.child(
                    row().flex_wrap().gap_1().children(
                        file.tags
                            .iter()
                            .copied()
                            .map(|tag| render_quality_tag(tag, surfaces)),
                    ),
                )
            })
            .when(!file.functions.is_empty(), |d| {
                d.child(
                    col()
                        .w_full()
                        .p_1()
                        .rounded(px(8.))
                        .bg(surfaces.inset)
                        .gap_0p5()
                        .children(fn_rows),
                )
            })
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
                            .label("打开源码")
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.open_insights_source(open_path.clone(), top_line, window, cx);
                            })),
                    )
                    .child(
                        Button::new("insights-diagnose-selected-file")
                            .small()
                            .cursor_pointer()
                            .icon(Icon::new(Asset::Sparkles).with_size(px(13.)))
                            .label("AI 诊断重构")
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

    fn render_leaderboard_card(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.panels.insights;
        let active_tab = state.leaderboard;

        let tabs = row()
            .gap_1()
            .children(LeaderboardTab::ALL.into_iter().map(|tab| {
                let active = tab == active_tab;
                div()
                    .id(("insights-leaderboard-tab", tab as usize))
                    .px_2p5()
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

        let list_body = match active_tab {
            LeaderboardTab::HotspotFiles => self.render_hotspot_files_list(data, surfaces, cx),
            LeaderboardTab::ComplexFunctions => {
                self.render_complex_functions_list(data, surfaces, cx)
            }
            LeaderboardTab::Modules => self.render_modules_list(data, surfaces, cx),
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
            .child(list_body)
    }

    fn render_hotspot_files_list(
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
                let score_color = risk_badge_color(file.risk_score, surfaces);

                let rel_path = file.rel_path.clone();
                let open_abs = file.abs_path.clone();
                let jump_line = file.functions.first().map(|f| f.start_line);

                let diag_label = format!("代码质量诊断 · {}", file.file_name);
                let diag_summary = format!(
                    "风险 {}/100 · {} 行 · 分支 {}",
                    file.risk_score, file.code_lines, file.complexity
                );
                let diag_report = format_file_diagnosis_report(file);
                let diag_prompt = format!(
                    "请结合 `{}` 的代码质量指标，指出主要坏味道与耦合风险，并给出拆分重构步骤。",
                    file.rel_path
                );

                row()
                    .id(("hotspot-file-row", idx))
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
                                    .children(
                                        file.tags
                                            .iter()
                                            .take(2)
                                            .copied()
                                            .map(|t| render_quality_tag(t, surfaces)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(surfaces.mut_fg)
                                    .truncate()
                                    .child(format!(
                                        "{} · {}行 · C{}{}",
                                        if file.dir_path.is_empty() {
                                            "."
                                        } else {
                                            &file.dir_path
                                        },
                                        file.code_lines,
                                        file.complexity,
                                        if file.churn_commits > 0 {
                                            format!(" · {}次改", file.churn_commits)
                                        } else {
                                            String::new()
                                        }
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(score_color)
                            .flex_shrink_0()
                            .child(format!("{}", file.risk_score)),
                    )
                    .child(
                        Button::new(("hotspot-open", idx))
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .tooltip("打开文件源码")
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
                        Button::new(("hotspot-ai", idx))
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .tooltip("带入会话让 AI 诊断重构")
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

    fn render_complex_functions_list(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let scope = self.panels.insights.scope_dir.trim_matches('/');
        let filtered: Vec<&FunctionRankEntry> = data
            .top_functions
            .iter()
            .filter(|entry| {
                scope.is_empty()
                    || entry.rel_path.starts_with(scope)
                        && entry
                            .rel_path
                            .as_bytes()
                            .get(scope.len())
                            .is_some_and(|&b| b == b'/')
            })
            .take(LEADERBOARD_LIMIT)
            .collect();

        if filtered.is_empty() {
            return div()
                .py_6()
                .w_full()
                .text_center()
                .text_xs()
                .text_color(surfaces.mut_fg)
                .child("当前范围内未发现高复杂度函数");
        }

        col()
            .w_full()
            .gap_1()
            .children(filtered.into_iter().enumerate().map(|(rank, entry)| {
                let score_color = risk_badge_color(entry.func.risk_score, surfaces);
                let abs_path = entry.abs_path.clone();
                let line = entry.func.start_line;

                let diag_label = format!("函数诊断 · {}()", entry.func.name);
                let diag_summary = format!(
                    "L{} · {} 行 · 分支 {}",
                    entry.func.start_line, entry.func.code_lines, entry.func.complexity
                );
                let diag_report = format_function_diagnosis_report(entry);
                let diag_prompt = format!(
                    "请审查函数 `{}` ({}:L{}) 的高复杂度与嵌套来源，给出职责清晰、行为等价的拆分重构方案。",
                    entry.func.name, entry.rel_path, entry.func.start_line
                );

                row()
                    .id(("complex-fn-row", rank))
                    .w_full()
                    .px_2()
                    .py_1p5()
                    .rounded(px(8.))
                    .hover(|s| s.bg(surfaces.over))
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .tooltip(|w, cx| Tooltip::new("点击直接跳转到该函数源码行").build(w, cx))
                    .on_click(cx.listener(move |s, _, window, cx| {
                        s.open_insights_source(abs_path.clone(), Some(line), window, cx);
                    }))
                    .child(
                        div()
                            .w(px(18.))
                            .flex_shrink_0()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if rank < 3 { score_color } else { surfaces.mut_fg })
                            .child(format!("{}", rank + 1)),
                    )
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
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
                                    .text_size(px(10.5))
                                    .text_color(surfaces.mut_fg)
                                    .truncate()
                                    .child(format!(
                                        "{}:L{} · {}行 · 分支 {} · 嵌套 {} 层",
                                        entry.rel_path,
                                        entry.func.start_line,
                                        entry.func.code_lines,
                                        entry.func.complexity,
                                        entry.func.max_nesting
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::BOLD)
                            .text_color(score_color)
                            .flex_shrink_0()
                            .child(format!("R{}", entry.func.risk_score)),
                    )
                    .child(
                        Button::new(("complex-fn-ai", rank))
                            .ghost()
                            .small()
                            .size(px(24.))
                            .px_0()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .tooltip("带入会话让 AI 重构该函数")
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

    fn render_modules_list(
        &self,
        data: &WorkspaceInsights,
        surfaces: &Surfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let current_scope = &self.panels.insights.scope_dir;
        col()
            .w_full()
            .gap_1()
            .children(data.modules.iter().enumerate().map(
                |(idx, module): (usize, &ModuleSummary)| {
                    let is_active =
                        !module.dir_path.is_empty() && current_scope == &module.dir_path;
                    let target_dir = module.dir_path.clone();
                    let risk_color = risk_badge_color(module.max_risk, surfaces);

                    row()
                        .id(("insights-module-row", idx))
                        .w_full()
                        .px_2()
                        .py_1p5()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(if is_active {
                            surfaces.accent_edge
                        } else {
                            transparent_black()
                        })
                        .when(is_active, |d| d.bg(surfaces.tint))
                        .when(!is_active, |d| d.hover(|s| s.bg(surfaces.over)))
                        .items_center()
                        .gap_2()
                        .cursor_pointer()
                        .tooltip(|w, cx| {
                            Tooltip::new("点击将热力图与榜单下钻到该目录").build(w, cx)
                        })
                        .on_click(cx.listener(move |s, _, _, cx| {
                            if s.panels.insights.scope_dir == target_dir {
                                s.panels.insights.scope_dir.clear();
                            } else {
                                s.panels.insights.scope_dir = target_dir.clone();
                            }
                            s.panels.insights.sync_selection();
                            cx.notify();
                        }))
                        .child(
                            Icon::new(if is_active {
                                Asset::FolderOpen
                            } else {
                                Asset::Folder
                            })
                            .with_size(px(14.))
                            .text_color(if is_active {
                                cx.theme().ring
                            } else {
                                surfaces.soft
                            })
                            .flex_shrink_0(),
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
                                        .child(module.display_name.clone()),
                                )
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(surfaces.mut_fg)
                                        .truncate()
                                        .child(format!(
                                            "{} 文件 · {} 行 · 均值风险 {}{}",
                                            module.file_count,
                                            module.code_lines,
                                            module.avg_risk,
                                            if module.churn_commits > 0 {
                                                format!(" · {} 次改", module.churn_commits)
                                            } else {
                                                String::new()
                                            }
                                        )),
                                ),
                        )
                        .when(module.hotspot_files > 0, |r| {
                            r.child(
                                div()
                                    .px_1p5()
                                    .py_0p5()
                                    .rounded(px(5.))
                                    .bg(surfaces.negative.opacity(0.16))
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(surfaces.negative)
                                    .flex_shrink_0()
                                    .child(format!("{} 热点", module.hotspot_files)),
                            )
                        })
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::BOLD)
                                .text_color(risk_color)
                                .flex_shrink_0()
                                .child(format!("峰 {}", module.max_risk)),
                        )
                },
            ))
    }
}

fn render_quality_tag(tag: QualityTag, surfaces: &Surfaces) -> Div {
    let color = if tag.is_severe() {
        surfaces.negative
    } else {
        surfaces.warning
    };
    div()
        .px_1p5()
        .py(px(1.))
        .rounded(px(4.))
        .bg(color.opacity(0.15))
        .text_size(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .flex_shrink_0()
        .child(tag.label())
}

#[cfg(test)]
mod tests {
    use crate::{
        agent::Agent,
        store::Store,
        ui::{SideTab, Workspace},
    };

    #[gpui::test]
    fn insights_shortcut_opens_panel_and_scans_workspace(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let src_dir = root.path().join("src");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::write(
            src_dir.join("core.rs"),
            "pub fn process(v: i32) -> i32 {\n    if v > 10 {\n        for i in 0..v {\n            if i % 2 == 0 {\n                return i;\n            }\n        }\n    }\n    0\n}\n",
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
            let data = ws.panels.insights.data.as_ref().expect("insights scanned");
            assert_eq!(data.files.len(), 1);
            assert_eq!(data.files[0].file_name, "core.rs");
            assert_eq!(
                ws.panels.insights.selected_file.as_deref(),
                Some("src/core.rs")
            );
        });
    }
}
