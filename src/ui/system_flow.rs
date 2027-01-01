mod canvas;
mod editor;
mod routing;
mod scan;

pub(super) use yi_engine::flowchart as model;

use super::*;
use crate::attachment::ContextAttachment;
use gpui::assets::IconName as Asset;
use model::{Document, Kind, Page};
use std::collections::VecDeque;

const FLOW_EN: &str = "Target flow · ";
const FLOW_ZH: &str = "目标流程 · ";

pub(super) fn is_flow(context: &ContextAttachment) -> bool {
    context.label.starts_with(FLOW_EN) || context.label.starts_with(FLOW_ZH)
}

pub(super) fn instruction() -> &'static str {
    t(
        "Use the attached target flow as acceptance criteria. Check the source and update this workspace to implement each action, condition, branch destination and user message. Verify success, failure and retry paths, then report changes and results.",
        "请以所附目标流程为验收标准，核对源码并修改当前工作区代码，落实每个操作、判断条件、分支去向和用户提示。逐条验证成功、失败和重试路径，汇报改动与验证结果。",
    )
}

enum FlowEvent {
    Generate(String),
    Handoff(ContextAttachment),
}

impl EventEmitter<FlowEvent> for FlowPanel {}

struct FlowMenu {
    position: Point<Pixels>,
    menu: Entity<PopupMenu>,
    _dismiss: Subscription,
}

impl FlowMenu {
    fn element(&self) -> impl IntoElement + use<> {
        deferred(
            anchored()
                .position(self.position + point(px(0.), px(4.)))
                .snap_to_window_with_margin(px(8.))
                .child(self.menu.clone()),
        )
        .with_priority(gpui::base::POPUP_PRIORITY)
    }
}

impl Workspace {
    pub(super) fn ensure_flow_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.view.work_dir.as_ref() else {
            return;
        };
        if self.panels.flow.is_some() {
            return;
        }
        let dir = model::flowcharts_dir(&self.ui_state_dir);
        let frosted = self.settings.appearance.frosted_glass;
        let panel = cx.new(|cx| FlowPanel::new(dir, root.clone(), frosted, window, cx));
        cx.subscribe_in(&panel, window, |ws, panel, event, w, cx| {
            if ws.panels.flow.as_ref() != Some(panel) {
                return;
            }
            match event {
                FlowEvent::Generate(scope) => {
                    let label = if scope.is_empty() {
                        t(
                            "Generate the system overview and module flows",
                            "生成系统总览和各模块流程图",
                        )
                        .to_owned()
                    } else {
                        tf!("Generate the {scope} flow", "生成「{scope}」模块流程图")
                    };
                    let state = panel.read(cx);
                    let prompt = if state.demo {
                        model::generation_prompt(scope)
                    } else {
                        state.doc.refinement(scope)
                    };
                    let request = ws.request_flow(prompt, label, cx);
                    panel.update(cx, |panel, cx| match request {
                        Ok(reply) => panel.generate(scope.clone(), reply, cx),
                        Err(msg) => {
                            panel.error = Some(msg.into());
                            cx.notify();
                        }
                    });
                }
                FlowEvent::Handoff(context) => {
                    match ws.insert_flow_into_composer(context, w, cx) {
                        Ok(message) => {
                            ws.panels.expanded = false;
                            ws.push_notice(notices::NoticeLevel::Success, message, cx);
                        }
                        Err(reason) => ws.push_notice(notices::NoticeLevel::Warning, reason, cx),
                    }
                    cx.notify();
                }
            }
        })
        .detach();
        self.panels.flow = Some(panel);
    }

    pub(super) fn flow_panel(&self, width: f32, cx: &mut Context<Self>) -> Option<Div> {
        let panel = self.panels.flow.clone()?;
        let wide = width >= 740.;
        let frosted = self.settings.appearance.frosted_glass;
        let state = panel.read(cx);
        if state.wide != wide || state.frosted_glass != frosted {
            panel.update(cx, |panel, cx| {
                panel.wide = wide;
                panel.frosted_glass = frosted;
                cx.notify();
            });
        }
        let surfaces = Surfaces::for_mode(frosted, cx);
        let badge = {
            let state = panel.read(cx);
            if state.preview.is_some() {
                Some((t("Preview", "新图预览"), surfaces.warning))
            } else if state.demo {
                Some((t("Example", "示例"), surfaces.sub))
            } else if state.doc.has_changes() {
                Some((t("Edited", "已调整"), cx.theme().ring))
            } else {
                None
            }
        };
        let copy_panel = panel.clone();
        Some(
            col()
                .size_full()
                .min_h_0()
                .min_w_0()
                .child(
                    row()
                        .h(px(40.))
                        .px_3()
                        .gap_2()
                        .flex_shrink_0()
                        .items_center()
                        .border_b_1()
                        .border_color(surfaces.line)
                        .child(
                            Icon::new(Asset::Workflow)
                                .with_size(px(16.))
                                .text_color(cx.theme().ring),
                        )
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(t("System Flow", "系统流程图")),
                        )
                        .when_some(badge, |r, (label, color)| {
                            r.child(
                                div()
                                    .px_1p5()
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(color.opacity(0.14))
                                    .border_1()
                                    .border_color(color.opacity(0.28))
                                    .text_size(px(10.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(color)
                                    .child(label),
                            )
                        })
                        .child(div().flex_1())
                        .child(
                            tool(
                                "flow-copy-mermaid",
                                Asset::Copy,
                                t("Copy Mermaid source", "复制 Mermaid 源码"),
                            )
                            .on_click(move |_, _, cx| {
                                copy_panel.update(cx, |panel, cx| panel.copy_mermaid(cx));
                            }),
                        )
                        .child(self.panel_expand_button("flow-expand", 26., 7., &surfaces, cx)),
                )
                .child(panel),
        )
    }
}

pub(super) struct FlowPanel {
    dir: PathBuf,
    root: PathBuf,
    index: scan::Index,
    filename: String,
    doc: Document,
    demo: bool,
    preview: Option<Document>,
    scope: Entity<InputState>,
    rename_input: Option<Entity<InputState>>,
    busy: Option<&'static str>,
    load_error: Option<String>,
    error: Option<String>,
    save_error: Option<String>,
    wide: bool,
    frosted_glass: bool,
    canvas: canvas::FlowCanvas,
    edit: Option<editor::Editor>,
    canvas_menu: Option<FlowMenu>,
    history: VecDeque<Page>,
    redo: VecDeque<Page>,
}

impl FlowPanel {
    fn new(
        dir: PathBuf,
        root: PathBuf,
        frosted_glass: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let filename = model::flowchart_file_name(&root);
        let loaded = Document::load(&dir.join(&filename));
        let load_error = loaded.as_ref().err().map(|err| {
            tf!(
                "Could not read flowchart. {err:#}",
                "读取流程图失败，{err:#}"
            )
        });
        let doc = loaded.ok().flatten();
        let demo = doc.is_none();
        let doc = doc.unwrap_or_else(|| Document::new(vec![Page::example()], 0));
        let scope = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t(
                "Module name, or blank for overview/current",
                "输入模块名，留空针对全系统或当前图",
            ))
        });
        cx.subscribe_in(&scope, window, |panel, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                panel.scan(cx);
            }
        })
        .detach();
        let mut panel = Self {
            dir,
            root,
            index: scan::Index::default(),
            filename,
            doc,
            demo,
            preview: None,
            scope,
            rename_input: None,
            busy: None,
            load_error,
            error: None,
            save_error: None,
            wide: false,
            frosted_glass,
            canvas: Default::default(),
            edit: None,
            canvas_menu: None,
            history: VecDeque::new(),
            redo: VecDeque::new(),
        };
        if panel.load_error.is_none() {
            panel.arrange(cx);
        }
        panel
    }

    pub(super) fn has_load_error(&self) -> bool {
        self.load_error.is_some()
    }

    pub(super) fn has_preview(&self) -> bool {
        self.preview.is_some()
    }

    pub(super) fn document_snapshot(&self) -> (Document, bool) {
        (self.doc.clone(), self.demo)
    }

    pub(super) fn flush_live_edit(&mut self, cx: &mut Context<Self>) -> bool {
        self.sync_live_edit(cx)
    }

    fn has_live_edit_changes(&self) -> bool {
        self.edit
            .as_ref()
            .is_some_and(|edit| *self.doc.page() != edit.session_snapshot)
    }

    pub(super) fn dismiss_inline_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.canvas_menu.take().is_some() {
            cx.notify();
            return true;
        }
        if self.rename_input.take().is_some() {
            self.error = None;
            cx.notify();
            return true;
        }
        if self.edit.is_some() {
            self.finish_edit(cx);
            return true;
        }
        false
    }

    pub(super) fn apply_cli_write(
        &mut self,
        pages: Vec<Page>,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let _ = self.finish_edit(cx);
        self.rename_input = None;
        self.canvas_menu = None;
        self.preview = None;
        self.load_error = None;
        self.busy = None;
        self.doc.apply_write(self.demo, pages, replace);
        self.history.clear();
        self.redo.clear();
        self.scope
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.save();
        if let Some(err) = self.save_error.clone() {
            anyhow::bail!("{err}");
        }
        self.reset_view();
        self.arrange(cx);
        Ok(())
    }

    pub(super) fn apply_cli_select(
        &mut self,
        target: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let index = self.doc.resolve_page_index(target)?;
        self.switch_page(index, window, cx);
        Ok(())
    }

    pub(super) fn apply_cli_delete(
        &mut self,
        page: Option<&str>,
        all: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<serde_json::Value> {
        let _ = self.finish_edit(cx);
        self.rename_input = None;
        self.canvas_menu = None;
        if self.demo {
            return Ok(serde_json::json!({
                "deleted": false,
                "remaining": 0,
                "panel_opened": false,
            }));
        }
        let remaining = self.doc.delete_page(page, all)?;
        self.history.clear();
        self.redo.clear();
        self.preview = None;
        if remaining {
            self.save();
            if let Some(err) = self.save_error.clone() {
                anyhow::bail!("{err}");
            }
            self.reset_view();
            self.arrange(cx);
            Ok(serde_json::json!({
                "deleted": true,
                "remaining": self.doc.pages.len(),
                "active_page": self.doc.page().name,
                "panel_opened": false,
            }))
        } else {
            let _ = std::fs::remove_file(self.dir.join(&self.filename));
            self.doc = Document::new(vec![Page::example()], 0);
            self.demo = true;
            self.error = None;
            self.save_error = None;
            self.scope
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.reset_view();
            self.arrange(cx);
            Ok(serde_json::json!({
                "deleted": true,
                "remaining": 0,
                "panel_opened": false,
            }))
        }
    }

    pub(super) fn apply_cli_baseline(&mut self, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let _ = self.finish_edit(cx);
        anyhow::ensure!(
            !self.demo,
            t(
                "No saved flowchart for this workspace",
                "当前工作区暂无已保存的流程图"
            )
        );
        self.doc.accept_baseline();
        self.save();
        if let Some(err) = self.save_error.clone() {
            anyhow::bail!("{err}");
        }
        cx.notify();
        Ok(())
    }

    fn visible(&self) -> &Document {
        self.preview.as_ref().unwrap_or(&self.doc)
    }

    fn editable(&self) -> bool {
        !self.demo && self.preview.is_none() && self.busy.is_none()
    }

    fn push_history(&mut self, page: Page) {
        if self.history.len() == 30 {
            self.history.pop_front();
        }
        self.history.push_back(page);
        self.redo.clear();
    }

    fn module_page_for_node(&self, index: usize) -> Option<usize> {
        let doc = self.visible();
        let node = doc.page().nodes.get(index)?;
        doc.pages
            .iter()
            .position(|page| page.name == node.label)
            .filter(|i| *i != doc.active)
    }

    fn switch_page(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.finish_edit(cx) {
            return;
        }
        self.rename_input = None;
        let document = self.preview.as_mut().unwrap_or(&mut self.doc);
        if index >= document.pages.len() || document.active == index {
            return;
        }
        document.active = index;
        self.scope
            .update(cx, |input, cx| input.set_value("", window, cx));
        if self.preview.is_none() {
            self.history.clear();
            self.redo.clear();
            self.save();
        }
        self.reset_view();
        self.arrange(cx);
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() || !self.finish_edit(cx) {
            return;
        }
        let current = self.doc.page().name.clone();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(current)
                .placeholder(t("Flowchart name", "流程图名称"))
        });
        cx.subscribe_in(&input, window, |panel, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                panel.commit_rename(cx);
            }
        })
        .detach();
        input.focus_handle(cx).focus(window, cx);
        self.rename_input = Some(input);
        self.error = None;
        cx.notify();
    }

    fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(input) = self.rename_input.as_ref() else {
            return;
        };
        let next = input.read(cx).value().trim().to_owned();
        if next.is_empty() {
            self.error = Some(t("Flowchart name cannot be empty", "流程图名称不能为空").into());
            cx.notify();
            return;
        }
        let current = self.doc.page().name.clone();
        if next != current && self.doc.pages.iter().any(|p| p.name == next) {
            self.error = Some(
                t(
                    "A flow with this name already exists",
                    "已有同名流程，请更换名称",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        self.rename_input = None;
        self.error = None;
        if next != current {
            let before = self.doc.page().clone();
            self.doc.page_mut().name = next;
            self.push_history(before);
            self.save();
        }
        cx.notify();
    }

    fn copy_mermaid(&mut self, cx: &mut Context<Self>) {
        let _ = self.sync_live_edit(cx);
        let source = self.visible().page().to_mermaid();
        cx.write_to_clipboard(ClipboardItem::new_string(source));
        notices::push_global_notice(
            notices::NoticeLevel::Success,
            t(
                "Copied Mermaid source to clipboard",
                "已复制 Mermaid 源码到剪贴板",
            ),
            cx,
        );
    }

    fn auto_layout(&mut self, cx: &mut Context<Self>) {
        if !self.editable() || !self.finish_edit(cx) {
            return;
        }
        if self.doc.page().nodes.iter().any(|n| n.offset != (0., 0.)) {
            let before = self.doc.page().clone();
            for node in &mut self.doc.page_mut().nodes {
                node.offset = (0., 0.);
            }
            self.push_history(before);
            self.save();
            self.arrange(cx);
        }
        self.reset_view();
        cx.notify();
    }

    fn reset_page_to_baseline(&mut self, cx: &mut Context<Self>) {
        if !self.editable() || !self.finish_edit(cx) {
            return;
        }
        let before = self.doc.page().clone();
        if self.doc.page_mut().reset_to_baseline() {
            self.push_history(before);
            self.save();
            self.reset_view();
            self.arrange(cx);
        }
    }

    fn delete_active_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.editable() || self.doc.pages.len() <= 1 {
            return;
        }
        let _ = self.apply_cli_delete(None, false, window, cx);
    }

    fn request_scope(&mut self, cx: &mut Context<Self>) -> Option<String> {
        if self.busy.is_some() || self.preview.is_some() || !self.finish_edit(cx) {
            return None;
        }
        self.rename_input = None;
        Some(self.scope.read(cx).value().trim().to_owned())
    }

    fn refine(&mut self, cx: &mut Context<Self>) {
        let Some(mut scope) = self.request_scope(cx) else {
            return;
        };
        if scope.is_empty() && !self.demo && !self.doc.page().is_overview() {
            scope = self.doc.page().name.clone();
        }
        cx.emit(FlowEvent::Generate(scope));
    }

    fn scan(&mut self, cx: &mut Context<Self>) {
        let Some(scope) = self.request_scope(cx) else {
            return;
        };
        self.busy = Some(t("Scanning local code…", "正在扫描本地代码…"));
        self.error = None;
        let root = self.root.clone();
        let mut index = std::mem::take(&mut self.index);
        let task = cx.background_executor().spawn(async move {
            let result = index.scan(&root, &scope).map_err(|err| err.to_string());
            (index, scope, result)
        });
        cx.spawn(async move |this, cx| {
            let (index, scope, result) = task.await;
            let _ = this.update(cx, |panel, cx| {
                panel.index = index;
                panel.finish_generation(scope, result, cx);
            });
        })
        .detach();
        cx.notify();
    }

    fn generate(
        &mut self,
        scope: String,
        reply: tokio::sync::oneshot::Receiver<Result<String, String>>,
        cx: &mut Context<Self>,
    ) {
        self.busy = Some(t(
            "Analyzing workspace code…",
            "当前会话正在分析工作区代码…",
        ));
        self.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = match reply.await {
                Ok(Ok(text)) => {
                    let target = scope.clone();
                    cx.background_executor()
                        .spawn(async move {
                            model::parse_reply(&text, &target).map_err(|err| err.to_string())
                        })
                        .await
                }
                Ok(Err(reason)) => Err(reason),
                Err(_) => Err(t(
                    "Chat closed. Generation interrupted.",
                    "会话已关闭，生成中断",
                )
                .to_owned()),
            };
            let _ = this.update(cx, |panel, cx| panel.finish_generation(scope, result, cx));
        })
        .detach();
    }

    fn finish_generation(
        &mut self,
        scope: String,
        result: Result<Vec<Page>, String>,
        cx: &mut Context<Self>,
    ) {
        self.busy = None;
        let mut pages = match result {
            Ok(pages) => pages,
            Err(reason) => {
                self.error = Some(reason);
                cx.notify();
                return;
            }
        };
        if self.demo {
            self.doc = Document::new(pages, 0);
            self.save();
        } else if scope.is_empty() {
            self.preview = Some(Document::new(pages, 0));
        } else if let Some(index) = self.doc.pages.iter().position(|p| p.name == scope) {
            let mut next = self.doc.clone();
            next.active = index;
            next.pages[index] = pages.remove(0);
            self.preview = Some(next);
        } else {
            self.doc.active = self.doc.pages.len();
            self.doc.pages.append(&mut pages);
            self.save();
        }
        if self.preview.is_none() {
            self.history.clear();
            self.redo.clear();
        }
        self.reset_view();
        self.arrange(cx);
    }

    fn save(&mut self) {
        self.demo = false;
        self.error = None;
        self.save_error = self
            .doc
            .save(&self.dir, &self.filename)
            .err()
            .map(|err| tf!("Could not save. {err:#}", "保存失败，{err:#}"));
    }

    fn handoff(&mut self, all: bool, cx: &mut Context<Self>) {
        if !self.editable() || !self.finish_edit(cx) {
            return;
        }
        match self.doc.context(all) {
            Ok(context) => cx.emit(FlowEvent::Handoff(context)),
            Err(err) => self.error = Some(err.to_string()),
        }
        cx.notify();
    }

    fn create(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.finish_edit(cx) {
            return;
        }
        self.rename_input = None;
        let value = self.scope.read(cx).value().trim().to_owned();
        let mut name = value;
        if name.is_empty() {
            name = t("New flow", "新流程").to_owned();
            let mut number = 2;
            while self.doc.pages.iter().any(|page| page.name == name) {
                name = tf!("New flow {number}", "新流程 {number}");
                number += 1;
            }
        } else if !self.demo && self.doc.pages.iter().any(|page| page.name == name) {
            self.error = Some(
                t(
                    "Flow already exists. Enter another name in the scope field.",
                    "已有同名流程，请在输入栏填写新名称",
                )
                .into(),
            );
            cx.notify();
            return;
        }
        if self.demo {
            self.doc.pages.clear();
            self.doc.baseline_pages.clear();
        }
        self.doc.pages.push(Page::blank(name));
        self.doc.active = self.doc.pages.len() - 1;
        self.history.clear();
        self.redo.clear();
        self.save();
        self.reset_view();
        self.arrange(cx);
        self.select_node(Some(0), w, cx);
        self.scope
            .update(cx, |field, cx| field.set_value("", w, cx));
    }

    fn page_picker(&self, surfaces: &Surfaces, cx: &Context<Self>) -> impl IntoElement + use<> {
        let doc = self.visible();
        let current = doc.active;
        let total = doc.pages.len();
        let items: Vec<_> = doc
            .pages
            .iter()
            .map(|p| (p.name.clone(), p.has_changes()))
            .collect();
        let weak = cx.weak_entity();
        Button::new("flow-page")
            .small()
            .ghost()
            .h(px(26.))
            .min_w_0()
            .px_2()
            .rounded(px(7.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .tooltip(t("Switch flowchart", "切换流程图"))
            .accessibility_label(t("Switch flowchart", "切换流程图"))
            .child(
                row()
                    .gap_1p5()
                    .min_w_0()
                    .items_center()
                    .child(
                        Icon::new(Asset::Layers)
                            .with_size(px(13.))
                            .text_color(cx.theme().ring),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .child(doc.page().name.clone()),
                    )
                    .when(total > 1, |r| {
                        r.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(10.))
                                .text_color(surfaces.mut_fg)
                                .child(format!("{}/{total}", current + 1)),
                        )
                    })
                    .child(Icon::new(Asset::ChevronDown).with_size(px(12.))),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(320.));
                for (i, (name, changed)) in items.iter().enumerate() {
                    let weak = weak.clone();
                    let label = if *changed {
                        format!("{name} •")
                    } else {
                        name.clone()
                    };
                    menu = menu.item(PopupMenuItem::new(label).checked(i == current).on_click(
                        move |_, w, cx| {
                            let _ = weak.update(cx, |s, cx| s.switch_page(i, w, cx));
                        },
                    ));
                }
                let weak_new = weak.clone();
                menu.separator().item(
                    PopupMenuItem::new(t("New blank flowchart", "新建空白流程图"))
                        .icon(Asset::Plus)
                        .on_click(move |_, w, cx| {
                            let _ = weak_new.update(cx, |s, cx| s.create(w, cx));
                        }),
                )
            })
    }

    fn page_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let can_reset = self.editable()
            && self.doc.page().can_reset_to_baseline()
            && self.doc.page().has_changes();
        let can_delete = self.editable() && self.doc.pages.len() > 1;
        let editable = self.editable();
        let weak = cx.weak_entity();
        tool(
            "flow-page-menu",
            Asset::Ellipsis,
            t("More flowchart actions", "更多流程图操作"),
        )
        .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
            let w_new = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(t("New blank flowchart", "新建空白流程图"))
                    .icon(Asset::Plus)
                    .disabled(!editable)
                    .on_click(move |_, w, cx| {
                        let _ = w_new.update(cx, |s, cx| s.create(w, cx));
                    }),
            );
            let w_ren = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(t("Rename current flowchart", "重命名当前流程图"))
                    .icon(Asset::Pencil)
                    .disabled(!editable)
                    .on_click(move |_, w, cx| {
                        let _ = w_ren.update(cx, |s, cx| s.start_rename(w, cx));
                    }),
            );
            let w_copy = weak.clone();
            menu = menu.separator().item(
                PopupMenuItem::new(t("Copy Mermaid source", "复制 Mermaid 源码"))
                    .icon(Asset::Copy)
                    .on_click(move |_, _, cx| {
                        let _ = w_copy.update(cx, |s, cx| s.copy_mermaid(cx));
                    }),
            );
            let w_rst = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(t("Revert page to baseline", "还原此图初始版本"))
                    .icon(Asset::RotateCcw)
                    .disabled(!can_reset)
                    .on_click(move |_, _, cx| {
                        let _ = w_rst.update(cx, |s, cx| s.reset_page_to_baseline(cx));
                    }),
            );
            let w_del = weak.clone();
            menu.separator().item(
                PopupMenuItem::new(t("Delete current flowchart", "删除当前流程图"))
                    .icon(Asset::Trash)
                    .disabled(!can_delete)
                    .on_click(move |_, w, cx| {
                        let _ = w_del.update(cx, |s, cx| s.delete_active_page(w, cx));
                    }),
            )
        })
    }

    fn controls(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let editable = self.editable();
        let overview_idx = self
            .visible()
            .pages
            .iter()
            .position(Page::is_overview)
            .filter(|&i| i != self.visible().active);

        if let Some(input) = &self.rename_input {
            return row()
                .gap_1p5()
                .flex_shrink_0()
                .items_center()
                .child(
                    div().flex_1().min_w_0().child(
                        KitInput::new(input)
                            .small()
                            .aria_label(t("Flowchart name", "流程图名称")),
                    ),
                )
                .child(
                    Button::new("flow-rename-cancel")
                        .small()
                        .ghost()
                        .label(t("Cancel", "取消"))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.rename_input = None;
                            s.error = None;
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("flow-rename-save")
                        .small()
                        .primary()
                        .label(t("Save", "保存"))
                        .on_click(cx.listener(|s, _, _, cx| s.commit_rename(cx))),
                );
        }

        row()
            .gap_1()
            .flex_shrink_0()
            .min_w_0()
            .items_center()
            .when(self.demo, |d| {
                d.child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(surfaces.sub)
                        .child(t("Sign-in example", "登录示例")),
                )
                .child(div().flex_1())
                .child(
                    Button::new("flow-use-example")
                        .small()
                        .ghost()
                        .h(px(26.))
                        .px_2()
                        .border_1()
                        .border_color(surfaces.line)
                        .rounded(px(7.))
                        .icon(Asset::Pencil)
                        .label(t("Edit example", "开始编辑示例"))
                        .disabled(self.busy.is_some())
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.save();
                            cx.notify();
                        })),
                )
            })
            .when(!self.demo, |d| {
                d.when_some(overview_idx, |r, idx| {
                    r.child(
                        Button::new("flow-back-overview")
                            .small()
                            .ghost()
                            .h(px(26.))
                            .px_1p5()
                            .icon(Asset::ArrowLeft)
                            .label(t("Overview", "总览"))
                            .tooltip(t("Back to system overview", "返回系统总览"))
                            .on_click(cx.listener(move |s, _, w, cx| s.switch_page(idx, w, cx))),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(self.page_picker(surfaces, cx)),
                )
            })
            .when(editable, |d| {
                d.child(
                    tool(
                        "flow-undo",
                        Asset::Undo2,
                        t("Undo the last change", "撤销上一次调整"),
                    )
                    .disabled(self.history.is_empty() && !self.has_live_edit_changes())
                    .on_click(cx.listener(|s, _, _, cx| {
                        if s.edit.is_some() {
                            let _ = s.finish_edit(cx);
                        }
                        if let Some(previous) = s.history.pop_back() {
                            let current = s.doc.page().clone();
                            s.redo.push_back(current);
                            s.edit = None;
                            *s.doc.page_mut() = previous;
                            s.save();
                            s.arrange(cx);
                        }
                    })),
                )
                .child(
                    tool("flow-redo", Asset::Redo2, t("Redo", "重做"))
                        .disabled(self.redo.is_empty())
                        .on_click(cx.listener(|s, _, _, cx| {
                            if let Some(next) = s.redo.pop_back() {
                                let current = s.doc.page().clone();
                                s.history.push_back(current);
                                s.edit = None;
                                *s.doc.page_mut() = next;
                                s.save();
                                s.arrange(cx);
                            }
                        })),
                )
                .child(
                    tool("flow-auto", Asset::LayoutGrid, t("Auto layout", "自动排版"))
                        .on_click(cx.listener(|s, _, _, cx| s.auto_layout(cx))),
                )
                .child(
                    Button::new("flow-add")
                        .small()
                        .ghost()
                        .h(px(26.))
                        .px_1p5()
                        .icon(Asset::Plus)
                        .label(t("Node", "节点"))
                        .tooltip(t("Add a standalone node", "新建独立节点"))
                        .on_click(cx.listener(|s, _, w, cx| s.add_step(None, w, cx))),
                )
                .child(self.page_menu(cx))
            })
    }

    fn footer(&self, surfaces: &Surfaces, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let page = self.visible().page();
        row()
            .gap_2()
            .flex_shrink_0()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .map(|d| {
                        if !page.source.is_empty() {
                            d.child(
                                truncated_label(
                                    "flow-source",
                                    page.source.clone(),
                                    px(11.),
                                    FontWeight::NORMAL,
                                    window,
                                    cx,
                                )
                                .text_color(surfaces.mut_fg),
                            )
                        } else if self.editable() && self.edit.is_none() {
                            d.child(
                                hint(
                                    t(
                                        "Click node to edit · Double-click to open module · Right-click for menu",
                                        "点击编辑节点 · 双击跳转子图 · 右键打开菜单",
                                    ),
                                    cx,
                                )
                                .truncate(),
                            )
                        } else {
                            d
                        }
                    }),
            )
            .when(self.editable(), |d| {
                d.child(
                    Button::new("flow-handoff")
                        .small()
                        .primary()
                        .icon(Asset::Sparkles)
                        .label(t("Send to AI", "交给 AI"))
                        .accessibility_label(t("Add current flow to chat", "将当前流程带入会话"))
                        .tooltip(t(
                            "Add this flow and changes to your chat draft for review",
                            "将当前目标流程和调整带入会话，确认后发送",
                        ))
                        .on_click(cx.listener(|s, _, _, cx| s.handoff(false, cx))),
                )
                .when(self.doc.pages.len() > 1, |d| {
                    let weak = cx.weak_entity();
                    d.child(
                        tool(
                            "flow-more",
                            Asset::ChevronDown,
                            t("Add all flows", "带入全部流程"),
                        )
                        .dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
                            let weak = weak.clone();
                            menu.item(
                                PopupMenuItem::new(t(
                                    "Add all flows to chat",
                                    "将全部流程带入会话",
                                ))
                                .on_click(move |_, _, cx| {
                                    let _ = weak.update(cx, |s, cx| s.handoff(true, cx));
                                }),
                            )
                        }),
                    )
                })
            })
    }
}

fn tool(id: impl Into<ElementId>, icon: Asset, title: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .size(px(24.))
        .px_0()
        .rounded(px(6.))
        .flex_shrink_0()
        .icon(Icon::new(icon).with_size(px(14.)))
        .tooltip(title)
        .accessibility_label(title)
}

impl Render for FlowPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(error) = &self.load_error {
            return col()
                .p_3()
                .gap_2()
                .child(error_message("flow-load-error", error, cx))
                .child(
                    Button::new("flow-reload")
                        .small()
                        .label(t("Reload", "重新读取"))
                        .on_click(cx.listener(|s, _, w, cx| {
                            *s = Self::new(s.dir.clone(), s.root.clone(), s.frosted_glass, w, cx);
                            cx.notify();
                        })),
                );
        }
        let surfaces = Surfaces::for_mode(self.frosted_glass, cx);
        let preview = self.preview.is_some();
        let actions = row()
            .gap_1p5()
            .flex_shrink_0()
            .items_center()
            .child(
                div().flex_1().min_w_0().child(
                    KitInput::new(&self.scope)
                        .small()
                        .aria_label(t("Scope", "生成范围"))
                        .disabled(self.busy.is_some()),
                ),
            )
            .child(
                Button::new("flow-generate")
                    .small()
                    .primary()
                    .px_2()
                    .label(t("Scan", "本地扫描"))
                    .disabled(self.busy.is_some())
                    .tooltip(t(
                        "Scan local code for entry points and branches. Leave blank for the system overview.",
                        "本地扫描代码入口和分支，留空生成系统总览，也可输入模块名或函数名",
                    ))
                    .on_click(cx.listener(|s, _, _, cx| s.scan(cx))),
            )
            .child(
                Button::new("flow-refine")
                    .small()
                    .ghost()
                    .h(px(28.))
                    .px_2()
                    .border_1()
                    .border_color(surfaces.line)
                    .rounded(px(7.))
                    .icon(Asset::Sparkles)
                    .label(if self.demo {
                        t("AI generate", "AI 生成")
                    } else {
                        t("AI refine", "AI 完善")
                    })
                    .disabled(self.busy.is_some())
                    .tooltip(if self.demo {
                        t(
                            "Generate a flow from source in the current chat",
                            "用当前会话分析代码并生成业务流程图",
                        )
                    } else {
                        t(
                            "Refine the specified module or current chart in the chat. Open the overview to refine the whole system.",
                            "用当前会话核对源码，完善指定模块或当前图。打开总览可完善全系统。",
                        )
                    })
                    .on_click(cx.listener(|s, _, _, cx| s.refine(cx))),
            );
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap_2()
            .when(!self.wide, |d| d.flex_col())
            .child(self.chart(&surfaces, cx))
            .when(self.edit.is_some(), |d| {
                d.child(self.inspector(&surfaces, cx))
            });
        col()
            .relative()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .p_2p5()
            .gap_2()
            .when(!preview, |d| d.child(actions))
            .when(preview, |d| {
                let next_count = self.preview.as_ref().map_or(0, |d| d.pages.len());
                let next_name = self
                    .preview
                    .as_ref()
                    .map(|d| d.page().name.clone())
                    .unwrap_or_default();
                d.child(
                    row()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .flex_shrink_0()
                        .items_center()
                        .rounded(px(9.))
                        .border_1()
                        .border_color(surfaces.warning.opacity(0.32))
                        .bg(surfaces.warning.opacity(0.10))
                        .child(
                            Icon::new(Asset::Sparkles)
                                .with_size(px(13.))
                                .text_color(surfaces.warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .text_color(surfaces.warning)
                                .child(tf!(
                                    "Previewing \"{next_name}\" ({next_count} pages)",
                                    "预览新图「{next_name}」（共 {next_count} 张）"
                                )),
                        )
                        .child(
                            Button::new("flow-discard")
                                .small()
                                .ghost()
                                .label(t("Keep original", "保留原图"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.preview = None;
                                    s.reset_view();
                                    s.arrange(cx);
                                })),
                        )
                        .child(
                            Button::new("flow-accept")
                                .small()
                                .primary()
                                .label(t("Use new", "采用新图"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    if let Some(next) = s.preview.take() {
                                        s.doc = next;
                                        s.history.clear();
                                        s.redo.clear();
                                        s.save();
                                        cx.notify();
                                    }
                                })),
                        ),
                )
            })
            .when_some(self.busy, |d, message| {
                d.child(
                    row()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(surfaces.line)
                        .bg(surfaces.card)
                        .child(gpui::component::spinner::Spinner::new().with_size(px(13.)))
                        .child(hint(message, cx)),
                )
            })
            .when_some(self.error.as_ref(), |d, error| {
                d.child(
                    row()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(surfaces.negative.opacity(0.32))
                        .bg(surfaces.negative.opacity(0.08))
                        .child(div().flex_1().min_w_0().child(error_message(
                            "flow-error",
                            error,
                            cx,
                        )))
                        .child(
                            tool("flow-dismiss-error", Asset::X, t("Dismiss", "关闭")).on_click(
                                cx.listener(|s, _, _, cx| {
                                    s.error = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
            })
            .when_some(self.save_error.as_ref(), |d, error| {
                d.child(
                    row()
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(surfaces.negative.opacity(0.32))
                        .bg(surfaces.negative.opacity(0.08))
                        .child(div().flex_1().min_w_0().child(error_message(
                            "flow-save-error",
                            error,
                            cx,
                        )))
                        .child(
                            Button::new("flow-retry")
                                .small()
                                .label(t("Retry", "重试"))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    s.save();
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(self.controls(&surfaces, cx))
            .child(body)
            .child(self.footer(&surfaces, window, cx))
            .when_some(self.canvas_menu.as_ref(), |d, menu| d.child(menu.element()))
    }
}

#[cfg(test)]
mod tests {
    use super::{Document, Page};
    use crate::{agent::Agent, store::Store, ui::SideTab, ui::Workspace};
    use yi_engine::cli;

    #[test]
    fn saved_flows_restore_the_active_module_and_scope_the_handoff() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let name = crate::store::session_file_name("worktree-a");
        let mut document = Document::new(vec![Page::blank("下单".into()), Page::example()], 1);
        document.page_mut().nodes[1].offset = (8., 4.);
        document.save(dir.path(), &name)?;
        let restored = Document::load(&dir.path().join(name))?.unwrap();
        assert_eq!(restored.page(), document.page());
        let context = restored.context(false)?;
        assert!(
            context
                .content
                .contains(&format!("## {}", restored.page().name))
        );
        assert!(!context.content.contains("## 下单"));
        assert!(!context.content.contains("@@"));
        assert!(restored.context(true)?.content.contains("## 下单"));
        let prompt = restored.refinement(&restored.page().name);
        assert!(prompt.contains(&restored.page().description()));
        assert!(!prompt.contains("## 下单"));
        assert!(restored.refinement("").contains("## 下单"));
        Ok(())
    }

    #[gpui::test]
    fn cli_flow_write_opens_panel_and_read_captures_live_edits(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("library");
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let mut store = Store::open(data_dir.clone()).unwrap();
        let proj = root.path().join("demo-proj");
        std::fs::create_dir_all(&proj).unwrap();
        store.add_with_name(&proj, None).unwrap();
        let proj_index = store
            .library
            .projects
            .iter()
            .position(|p| !p.scratch)
            .unwrap();
        if store.library.projects[proj_index].workspaces.is_empty() {
            store
                .create_workspace(proj_index, "main".into(), crate::store::Checkout::Project)
                .unwrap();
        }
        store
            .new_session(proj_index, 0, Agent::AntigravityChat)
            .unwrap();
        let ws_id = store.library.projects[proj_index].workspaces[0].id.clone();

        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.ui_state_dir = data_dir.clone();
            ws.view.library = store.library;
            ws.view.work_dir = Some(proj.canonicalize().unwrap());
            ws.view.is_git = false;
            ws
        });

        let (tx, mut rx) = tokio::sync::oneshot::channel();
        workspace.update_in(cx, |ws, w, cx| {
            ws.dispatch_cli_for_test(
                cli::Command::Flow {
                    action: cli::Flow::Write {
                        workspace: Some(ws_id.clone()),
                        name: Some("登录".into()),
                        source: Some("src/auth.rs:1".into()),
                        text: Some("A([开始]) --> B[验证]".into()),
                        file: None,
                        replace: true,
                        no_open: false,
                    },
                },
                tx,
                w,
                cx,
            );
        });
        cx.run_until_parked();
        let written = rx.try_recv().unwrap().unwrap();
        assert_eq!(written["panel_opened"], true);
        assert_eq!(written["active_page"], "登录");

        workspace.read_with(cx, |ws, _| {
            assert!(ws.panels.open);
            assert_eq!(ws.active_side_tab(), Some(SideTab::SystemFlow));
            assert!(ws.panels.flow.is_some());
        });

        // Select node 1 in the inspector and edit its label without pressing Done.
        let panel = workspace.read_with(cx, |ws, _| ws.panels.flow.clone().unwrap());
        panel.update_in(cx, |panel, w, cx| {
            panel.select_node(Some(1), w, cx);
            let edit = panel.edit.as_ref().unwrap();
            edit.label.update(cx, |input, cx| {
                input.set_value("校验令牌并刷新会话", w, cx);
            });
        });
        cx.run_until_parked();

        let (tx2, mut rx2) = tokio::sync::oneshot::channel();
        workspace.update_in(cx, |ws, w, cx| {
            ws.dispatch_cli_for_test(
                cli::Command::Flow {
                    action: cli::Flow::Read {
                        workspace: Some(ws_id.clone()),
                        page: None,
                        changes_only: false,
                    },
                },
                tx2,
                w,
                cx,
            );
        });
        cx.run_until_parked();
        let read = rx2.try_recv().unwrap().unwrap();
        assert_eq!(read["panel_open"], true);
        assert_eq!(read["has_changes"], true);
        let page0 = &read["pages"][0];
        assert_eq!(page0["changes"]["modified_nodes"][0]["id"], "B");
        assert_eq!(
            page0["changes"]["modified_nodes"][0]["label_after"],
            "校验令牌并刷新会话"
        );
        assert!(
            page0["changes"]["diff"]
                .as_str()
                .unwrap()
                .contains("+B [Step] 校验令牌并刷新会话")
        );
    }
}
