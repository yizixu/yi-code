use super::model::Branch;
use super::scroll_edges::VerticalScroll;
use super::*;

struct Exit {
    condition: Entity<InputState>,
    to: String,
}

pub(super) struct Editor {
    pub(super) index: usize,
    pub(super) creating: bool,
    name: Entity<InputState>,
    label: Entity<InputState>,
    kind: Kind,
    exits: Vec<Exit>,
}

impl Editor {
    fn new(page: &Page, index: usize, window: &mut Window, cx: &mut Context<FlowPanel>) -> Self {
        let step = &page.nodes[index];
        let mut input = |value: &str, placeholder: &'static str| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .default_value(value.to_owned())
                    .placeholder(placeholder)
            })
        };
        let name = input(&page.name, t("Flow name", "流程名称"));
        let label = input(&step.label, t("Node label", "节点内容"));
        let exits = step
            .branches
            .iter()
            .map(|branch| Exit {
                condition: input(&branch.condition, t("Condition", "条件")),
                to: branch.to.clone(),
            })
            .collect();
        Self {
            index,
            creating: false,
            name,
            label,
            kind: step.kind,
            exits,
        }
    }
}

impl FlowPanel {
    pub(super) fn select_node(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_edit(cx) {
            return;
        }
        self.edit = index.map(|i| Editor::new(self.doc.page(), i, window, cx));
        cx.notify();
    }

    pub(super) fn finish_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(edit) = &self.edit else { return true };
        let name = edit.name.read(cx).value().trim().to_owned();
        let label = edit.label.read(cx).value().trim().to_owned();
        let mut page = self.doc.page().clone();
        if name.is_empty() || label.is_empty() {
            self.error = Some(
                t(
                    "Enter a flow name and node label",
                    "请填写流程名称和节点内容",
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        if name != page.name && self.doc.pages.iter().any(|p| p.name == name) {
            self.error = Some(
                t(
                    "A flow with this name already exists",
                    "已有同名流程，请更换名称",
                )
                .into(),
            );
            cx.notify();
            return false;
        }
        page.name = name;
        let step = &mut page.nodes[edit.index];
        step.label = label;
        step.kind = edit.kind;
        step.branches = edit
            .exits
            .iter()
            .map(|exit| Branch {
                to: exit.to.clone(),
                condition: exit.condition.read(cx).value().trim().to_owned(),
            })
            .collect();
        let creating = edit.creating;
        self.edit = None;
        self.error = None;
        if creating || page != *self.doc.page() {
            if !creating {
                self.remember();
            }
            *self.doc.page_mut() = page;
            self.save();
            self.arrange(cx);
        }
        cx.notify();
        true
    }

    pub(super) fn add_step(
        &mut self,
        from: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_edit(cx) {
            return;
        }
        self.remember();
        let index = self
            .doc
            .page_mut()
            .add(from, Kind::Step, t("New step", "新步骤"));
        let mut edit = Editor::new(self.doc.page(), index, window, cx);
        edit.creating = true;
        edit.label.focus_handle(cx).focus(window, cx);
        self.edit = Some(edit);
        self.reset_view();
        self.arrange(cx);
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        if self.edit.take().is_some_and(|edit| edit.creating)
            && let Some(previous) = self.history.pop_back()
        {
            *self.doc.page_mut() = previous;
            self.arrange(cx);
        }
        self.error = None;
        cx.notify();
    }

    fn remove_step(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.take() else { return };
        if self.doc.page().nodes.len() > 1 {
            self.remember();
            self.doc.page_mut().remove(edit.index);
            self.save();
            self.reset_view();
            self.arrange(cx);
        }
    }

    fn target_menu(&self, branch: Option<usize>, cx: &Context<Self>) -> impl IntoElement + use<> {
        let edit = self.edit.as_ref().unwrap();
        let current = branch.map(|i| edit.exits[i].to.as_str());
        let choices: Vec<_> = self
            .doc
            .page()
            .nodes
            .iter()
            .map(|node| {
                (
                    node.id.clone(),
                    node.label.clone(),
                    Some(node.id.as_str()) == current,
                )
            })
            .collect();
        let label = choices
            .iter()
            .find(|c| c.2)
            .map(|c| c.1.as_str())
            .unwrap_or(t("Link to node", "连接已有节点"))
            .to_owned();
        let panel = cx.weak_entity();
        Button::new(("flow-target", branch.unwrap_or(edit.exits.len())))
            .small()
            .ghost()
            .min_w_0()
            .px_1p5()
            .accessibility_label(if branch.is_some() {
                tf!("Destination · {label}", "分支去向 · {label}")
            } else {
                label.clone()
            })
            .tooltip(label.clone())
            .child(
                row()
                    .min_w_0()
                    .gap_1()
                    .child(
                        Icon::new(if branch.is_some() {
                            Asset::ArrowRight
                        } else {
                            Asset::Plus
                        })
                        .with_size(px(13.)),
                    )
                    .child(div().min_w_0().truncate().text_xs().child(label))
                    .child(Icon::new(Asset::ChevronDown).with_size(px(12.))),
            )
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                menu = menu.scrollable(true).max_h(px(250.));
                for (id, title, selected) in choices.iter().cloned() {
                    let weak = panel.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{title} · {id}"))
                            .checked(selected)
                            .on_click(move |_, w, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    let Some(edit) = &mut s.edit else { return };
                                    if let Some(i) = branch {
                                        edit.exits[i].to = id.clone();
                                    } else {
                                        let default = edit.kind.next_condition(
                                            edit.exits
                                                .iter()
                                                .map(|exit| exit.condition.read(cx).value()),
                                        );
                                        let condition = cx.new(|cx| {
                                            InputState::new(w, cx)
                                                .placeholder(t("Condition", "条件"))
                                                .default_value(default)
                                        });
                                        edit.exits.push(Exit {
                                            condition,
                                            to: id.clone(),
                                        });
                                    }
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            })
    }

    pub(super) fn inspector(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let edit = self.edit.as_ref().unwrap();
        let index = edit.index;
        let node = &self.doc.page().nodes[index];
        let module = self
            .doc
            .pages
            .iter()
            .position(|page| page.name == node.label)
            .filter(|i| *i != self.doc.active);
        let kinds = [Kind::Step, Kind::Decision, Kind::Terminal];
        let kind_tabs = segmented_tabs("flow-node-kinds", surfaces)
            .aria_label(t("Node type", "节点类型"))
            .w_auto()
            .max_w_full()
            .flex_wrap()
            .children(kinds.into_iter().enumerate().map(|(position, kind)| {
                segmented_tab(
                    ("flow-kind", kind as usize),
                    kind.name(),
                    edit.kind == kind,
                    surfaces,
                    cx,
                )
                .flex_auto()
                .set_position(position + 1, kinds.len())
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(edit) = &mut s.edit {
                        edit.kind = kind;
                    }
                    cx.notify();
                }))
            }));
        let links = edit.exits.iter().enumerate().map(|(i, exit)| {
            row()
                .w_full()
                .gap_1()
                .child(
                    div().w(px(82.)).child(
                        KitInput::new(&exit.condition)
                            .small()
                            .aria_label(t("Branch condition", "分支条件")),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(self.target_menu(Some(i), cx)),
                )
                .child(
                    tool(
                        ("flow-remove-exit", i),
                        Asset::X,
                        t("Delete connection", "删除连线"),
                    )
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(edit) = &mut s.edit {
                            edit.exits.remove(i);
                        }
                        cx.notify();
                    })),
                )
        });
        let content = col()
            .id("flow-editor-scroll")
            .w_full()
            .gap_1p5()
            .pr_1()
            .child(
                row().gap_2().child(hint(t("Flow", "流程名"), cx)).child(
                    div().flex_1().min_w_0().child(
                        KitInput::new(&edit.name)
                            .small()
                            .aria_label(t("Flow name", "流程名称")),
                    ),
                ),
            )
            .child(
                row()
                    .gap_1()
                    .flex_wrap()
                    .child(kind_tabs)
                    .when_some(module, |r, i| {
                        r.child(
                            Button::new("flow-open-module")
                                .ghost()
                                .xsmall()
                                .label(t("Open flow", "查看子图"))
                                .on_click(cx.listener(move |s, _, w, cx| s.switch_page(i, w, cx))),
                        )
                    }),
            )
            .child(
                KitInput::new(&edit.label)
                    .small()
                    .aria_label(t("Node label", "节点内容")),
            )
            .children(links)
            .child(
                row().gap_1().child(self.target_menu(None, cx)).child(
                    Button::new("flow-add-next")
                        .ghost()
                        .xsmall()
                        .icon(Asset::Plus)
                        .label(t("Next step", "后续步骤"))
                        .tooltip(t("Save and connect a new step", "保存并连接一个新步骤"))
                        .on_click(cx.listener(move |s, _, w, cx| s.add_step(Some(index), w, cx))),
                ),
            );
        col()
            .flex_shrink_0()
            .min_h_0()
            .min_w_0()
            .gap_1p5()
            .p_2()
            .rounded(px(10.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .when(self.wide, |d| d.w(px(300.)).h_full())
            .when(!self.wide, |d| d.w_full().h(px(238.)))
            .child(VerticalScroll::new(content).flex_1().scrollbar())
            .child(
                row()
                    .gap_1p5()
                    .flex_shrink_0()
                    .child(
                        tool(
                            "flow-delete",
                            Asset::Trash,
                            t("Delete node and its connections", "删除节点及关联连线"),
                        )
                        .disabled(edit.creating || self.doc.page().nodes.len() == 1)
                        .text_color(surfaces.negative)
                        .on_click(cx.listener(|s, _, _, cx| s.remove_step(cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("flow-cancel-edit")
                            .small()
                            .ghost()
                            .label(t("Cancel", "取消"))
                            .on_click(cx.listener(|s, _, _, cx| s.cancel_edit(cx))),
                    )
                    .child(
                        Button::new("flow-save-edit")
                            .primary()
                            .small()
                            .label(t("Save", "保存"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.finish_edit(cx);
                            })),
                    ),
            )
    }
}
