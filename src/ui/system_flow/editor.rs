use super::model::Branch;
use super::scroll_edges::VerticalScroll;
use super::*;

struct Exit {
    condition: Entity<InputState>,
    to: String,
    _sub: Subscription,
}

pub(super) struct Editor {
    pub(super) index: usize,
    pub(super) creating: bool,
    pub(super) session_snapshot: Page,
    pub(super) label: Entity<InputState>,
    kind: Kind,
    exits: Vec<Exit>,
    _label_sub: Subscription,
}

fn make_condition_input(
    value: String,
    kind: Kind,
    window: &mut Window,
    cx: &mut Context<FlowPanel>,
) -> (Entity<InputState>, Subscription) {
    let placeholder = if kind == Kind::Decision {
        t("Condition (e.g. Yes)", "条件（如：是）")
    } else {
        t("Label (optional)", "标签（可选）")
    };
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(value)
            .placeholder(placeholder)
    });
    let sub = cx.subscribe_in(&input, window, |panel, _, event: &InputEvent, _, cx| {
        if matches!(event, InputEvent::Change) {
            panel.sync_live_edit(cx);
        } else if matches!(event, InputEvent::PressEnter { .. }) {
            panel.finish_edit(cx);
        }
    });
    (input, sub)
}

impl Editor {
    fn new(page: &Page, index: usize, window: &mut Window, cx: &mut Context<FlowPanel>) -> Self {
        let step = &page.nodes[index];
        let label = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(step.label.clone())
                .placeholder(t(
                    "Node label (use \\n for line break)",
                    "节点文字（可用 \\n 换行）",
                ))
        });
        let label_sub = cx.subscribe_in(&label, window, |panel, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                panel.sync_live_edit(cx);
            } else if matches!(event, InputEvent::PressEnter { .. }) {
                panel.finish_edit(cx);
            }
        });
        let exits = step
            .branches
            .iter()
            .map(|branch| {
                let (condition, sub) =
                    make_condition_input(branch.condition.clone(), step.kind, window, cx);
                Exit {
                    condition,
                    to: branch.to.clone(),
                    _sub: sub,
                }
            })
            .collect();
        Self {
            index,
            creating: false,
            session_snapshot: page.clone(),
            label,
            kind: step.kind,
            exits,
            _label_sub: label_sub,
        }
    }
}

impl FlowPanel {
    pub(super) fn sync_edit_session_snapshot(&mut self) {
        if let Some(edit) = &mut self.edit {
            edit.session_snapshot = self.doc.page().clone();
        }
    }

    /// Applies valid in-progress inspector inputs immediately to `self.doc`,
    /// saves to disk, and re-runs layout so the canvas and `yi flow read`
    /// always reflect the user's latest edits.
    pub(super) fn sync_live_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(edit) = &self.edit else {
            return true;
        };
        if !self.editable() {
            return false;
        }
        let Some(current_node) = self.doc.page().nodes.get(edit.index) else {
            self.edit = None;
            return false;
        };
        let label = edit.label.read(cx).value().trim().to_owned();
        if label.is_empty() {
            return false;
        }
        let branches: Vec<Branch> = edit
            .exits
            .iter()
            .map(|exit| Branch {
                to: exit.to.clone(),
                condition: exit.condition.read(cx).value().trim().to_owned(),
            })
            .collect();
        let unchanged = current_node.label == label
            && current_node.kind == edit.kind
            && current_node.branches == branches;
        if unchanged {
            return true;
        }
        let step = &mut self.doc.page_mut().nodes[edit.index];
        step.label = label;
        step.kind = edit.kind;
        step.branches = branches;
        self.error = None;
        self.save();
        self.arrange(cx);
        true
    }

    pub(super) fn select_node(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.finish_edit(cx) {
            return;
        }
        self.edit = index
            .filter(|&i| i < self.doc.page().nodes.len())
            .map(|i| Editor::new(self.doc.page(), i, window, cx));
        cx.notify();
    }

    pub(super) fn finish_edit(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(edit) = &self.edit else { return true };
        let label = edit.label.read(cx).value().trim().to_owned();
        if label.is_empty() {
            self.error = Some(t("Enter a node label", "请填写节点文字").into());
            cx.notify();
            return false;
        }
        let snapshot = edit.session_snapshot.clone();
        let creating = edit.creating;
        let branches: Vec<Branch> = edit
            .exits
            .iter()
            .map(|exit| Branch {
                to: exit.to.clone(),
                condition: exit.condition.read(cx).value().trim().to_owned(),
            })
            .collect();
        let index = edit.index;
        let kind = edit.kind;
        self.edit = None;
        self.error = None;

        if let Some(step) = self.doc.page_mut().nodes.get_mut(index) {
            step.label = label;
            step.kind = kind;
            step.branches = branches;
        }
        if !creating && *self.doc.page() != snapshot {
            self.push_history(snapshot);
        }
        if creating || self.doc.page() != &snapshot_ref(&self.history, self.doc.page()) {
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
        let before = self.doc.page().clone();
        let index = self
            .doc
            .page_mut()
            .add(from, Kind::Step, t("New step", "新步骤"));
        self.push_history(before);
        self.save();
        let mut edit = Editor::new(self.doc.page(), index, window, cx);
        edit.creating = true;
        edit.label.focus_handle(cx).focus(window, cx);
        self.edit = Some(edit);
        self.arrange(cx);
    }

    pub(super) fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.take() else {
            return;
        };
        if edit.creating {
            if let Some(previous) = self.history.pop_back() {
                *self.doc.page_mut() = previous;
                self.save();
                self.arrange(cx);
            }
        } else if *self.doc.page() != edit.session_snapshot {
            *self.doc.page_mut() = edit.session_snapshot;
            self.save();
            self.arrange(cx);
        }
        self.error = None;
        cx.notify();
    }

    pub(super) fn set_node_kind(&mut self, index: usize, kind: Kind, cx: &mut Context<Self>) {
        if !self.editable() || index >= self.doc.page().nodes.len() {
            return;
        }
        if self.doc.page().nodes[index].kind == kind {
            return;
        }
        if self.edit.as_ref().is_some_and(|e| e.index == index) {
            if let Some(edit) = &mut self.edit {
                edit.kind = kind;
            }
            self.sync_live_edit(cx);
        } else {
            let before = self.doc.page().clone();
            self.doc.page_mut().nodes[index].kind = kind;
            self.push_history(before);
            self.save();
            self.arrange(cx);
        }
    }

    pub(super) fn remove_node_by_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if !self.editable()
            || self.doc.page().nodes.len() <= 1
            || index >= self.doc.page().nodes.len()
        {
            return;
        }
        if self.edit.as_ref().is_some_and(|e| e.index == index) {
            self.edit = None;
        } else if let Some(edit) = &mut self.edit {
            if index < edit.index {
                edit.index -= 1;
            }
        }
        let before = self.doc.page().clone();
        self.doc.page_mut().remove(index);
        self.push_history(before);
        self.save();
        self.reset_view();
        self.arrange(cx);
    }

    fn remove_step(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.edit.as_ref() else {
            return;
        };
        let index = edit.index;
        self.remove_node_by_index(index, cx);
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
            .unwrap_or(t("Link existing node", "连接已有节点"))
            .to_owned();
        let panel = cx.weak_entity();
        Button::new(("flow-target", branch.unwrap_or(edit.exits.len())))
            .small()
            .ghost()
            .w_full()
            .justify_start()
            .min_w_0()
            .px_2()
            .rounded(px(7.))
            .border_1()
            .border_color(Surfaces::for_mode(self.frosted_glass, cx).line)
            .accessibility_label(if branch.is_some() {
                tf!("Destination · {label}", "分支去向 · {label}")
            } else {
                label.clone()
            })
            .tooltip(label.clone())
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .gap_1p5()
                    .child(
                        Icon::new(if branch.is_some() {
                            Asset::ArrowRight
                        } else {
                            Asset::Plus
                        })
                        .with_size(px(12.)),
                    )
                    .child(div().flex_1().min_w_0().truncate().text_xs().child(label))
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
                                let _ =
                                    weak.update(cx, |s, cx| {
                                        let Some(edit) = &mut s.edit else { return };
                                        if let Some(i) = branch {
                                            edit.exits[i].to = id.clone();
                                        } else {
                                            let default =
                                                edit.kind
                                                    .next_condition(edit.exits.iter().map(|exit| {
                                                        exit.condition.read(cx).value()
                                                    }))
                                                    .to_owned();
                                            let kind = edit.kind;
                                            let (condition, sub) =
                                                make_condition_input(default, kind, w, cx);
                                            if let Some(edit) = &mut s.edit {
                                                edit.exits.push(Exit {
                                                    condition,
                                                    to: id.clone(),
                                                    _sub: sub,
                                                });
                                            }
                                        }
                                        s.sync_live_edit(cx);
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
        let module = self.module_page_for_node(index);
        let kinds = [Kind::Step, Kind::Decision, Kind::Terminal];
        let kind_tabs = segmented_tabs("flow-node-kinds", surfaces)
            .aria_label(t("Node type", "节点类型"))
            .w_full()
            .children(kinds.into_iter().enumerate().map(|(position, kind)| {
                segmented_tab(
                    ("flow-kind", kind as usize),
                    kind.name(),
                    edit.kind == kind,
                    surfaces,
                    cx,
                )
                .set_position(position + 1, kinds.len())
                .on_click(cx.listener(move |s, _, _, cx| {
                    if let Some(edit) = &mut s.edit {
                        edit.kind = kind;
                    }
                    s.sync_live_edit(cx);
                    cx.notify();
                }))
            }));

        let decision_warning = edit.kind == Kind::Decision && {
            let mut distinct = std::collections::HashSet::new();
            let valid = edit.exits.len() >= 2
                && edit.exits.iter().all(|exit| {
                    let text = exit.condition.read(cx).value();
                    let trimmed = text.trim().to_owned();
                    !trimmed.is_empty() && distinct.insert(trimmed)
                });
            !valid
        };

        let links = edit.exits.iter().enumerate().map(|(i, exit)| {
            row()
                .w_full()
                .gap_1p5()
                .items_center()
                .child(
                    div().w(px(108.)).flex_shrink_0().child(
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
                    .size(px(22.))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(edit) = &mut s.edit {
                            edit.exits.remove(i);
                        }
                        s.sync_live_edit(cx);
                        cx.notify();
                    })),
                )
        });

        let header = row()
            .flex_shrink_0()
            .px_2p5()
            .py_2()
            .gap_1p5()
            .items_center()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                div()
                    .px_1p5()
                    .py(px(1.))
                    .rounded(px(5.))
                    .bg(surfaces.tint)
                    .border_1()
                    .border_color(surfaces.accent_edge)
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().ring)
                    .child(node.id.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().foreground)
                    .child(if edit.creating {
                        t("New node", "新建节点")
                    } else {
                        t("Edit node", "编辑节点")
                    }),
            )
            .when_some(module, |r, i| {
                r.child(
                    Button::new("flow-open-module")
                        .ghost()
                        .xsmall()
                        .h(px(22.))
                        .px_1p5()
                        .icon(Asset::Layers)
                        .label(t("Open flow", "查看子图"))
                        .on_click(cx.listener(move |s, _, w, cx| s.switch_page(i, w, cx))),
                )
            })
            .child(
                tool("flow-close-inspector", Asset::X, t("Close", "关闭"))
                    .size(px(22.))
                    .on_click(cx.listener(|s, _, _, cx| {
                        s.finish_edit(cx);
                    })),
            );

        let content = col()
            .id("flow-editor-scroll")
            .w_full()
            .gap_2p5()
            .pr_1()
            .child(
                col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(surfaces.sub)
                            .child(t("Node type", "节点类型")),
                    )
                    .child(kind_tabs),
            )
            .child(
                col()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(surfaces.sub)
                            .child(t("Label", "节点文字")),
                    )
                    .child(
                        KitInput::new(&edit.label)
                            .small()
                            .aria_label(t("Node label", "节点内容")),
                    ),
            )
            .child(
                col()
                    .gap_1p5()
                    .child(
                        row()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(surfaces.sub)
                                    .child(tf!(
                                        "Outgoing branches ({})",
                                        "流出分支（{}）",
                                        edit.exits.len()
                                    )),
                            )
                            .child(
                                Button::new("flow-add-next")
                                    .ghost()
                                    .xsmall()
                                    .h(px(22.))
                                    .px_1p5()
                                    .icon(Asset::Plus)
                                    .label(t("Next step", "后续步骤"))
                                    .tooltip(t(
                                        "Add and connect a new step",
                                        "新建并连接一个后续步骤",
                                    ))
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.add_step(Some(index), w, cx)
                                    })),
                            ),
                    )
                    .when(decision_warning, |d| {
                        d.child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded(px(6.))
                                .bg(surfaces.warning.opacity(0.12))
                                .border_1()
                                .border_color(surfaces.warning.opacity(0.28))
                                .text_size(px(11.))
                                .text_color(surfaces.warning)
                                .child(t(
                                    "Add at least two branches with distinct conditions.",
                                    "判断节点建议至少有两条条件不同的分支。",
                                )),
                        )
                    })
                    .children(links)
                    .child(self.target_menu(None, cx)),
            );

        col()
            .flex_shrink_0()
            .min_h_0()
            .min_w_0()
            .rounded(px(12.))
            .border_1()
            .border_color(surfaces.line)
            .bg(surfaces.card)
            .overflow_hidden()
            .when(self.wide, |d| d.w(px(320.)).h_full())
            .when(!self.wide, |d| d.w_full().h(px(256.)))
            .child(header)
            .child(
                VerticalScroll::new(content)
                    .flex_1()
                    .min_h_0()
                    .p_2p5()
                    .scrollbar(),
            )
            .child(
                row()
                    .px_2p5()
                    .py_2()
                    .gap_1p5()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(surfaces.line)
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
                            .label(if edit.creating {
                                t("Cancel", "取消")
                            } else {
                                t("Revert", "还原")
                            })
                            .on_click(cx.listener(|s, _, _, cx| s.cancel_edit(cx))),
                    )
                    .child(
                        Button::new("flow-save-edit")
                            .primary()
                            .small()
                            .label(t("Done", "完成"))
                            .on_click(cx.listener(|s, _, _, cx| {
                                s.finish_edit(cx);
                            })),
                    ),
            )
    }
}

fn snapshot_ref<'a>(history: &'a VecDeque<Page>, fallback: &'a Page) -> Page {
    history.back().cloned().unwrap_or_else(|| fallback.clone())
}
