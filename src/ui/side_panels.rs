use super::{file_tree::FileTree, *};
use gpui::component::tab::{Tab, TabBar};

pub(super) const SIDE_PANEL_INSET: f32 = 12.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SideTab {
    Terminal,
    Review,
    Files,
}

impl SideTab {
    pub(super) fn available(self, is_git: bool) -> bool {
        self != Self::Review || is_git
    }

    fn name(self) -> &'static str {
        match self {
            Self::Terminal => "终端",
            Self::Review => "审查",
            Self::Files => "文件",
        }
    }

    fn icon(self) -> Icon {
        match self {
            Self::Terminal => Icon::new(IconName::SquareTerminal),
            Self::Review => Icon::new(gpui::assets::IconName::GitBranch),
            Self::Files => Icon::new(gpui::assets::IconName::Files),
        }
    }
}

#[derive(Default)]
pub(super) struct SidePanels {
    tabs: Vec<SideTab>,
    selected: usize,
    pub(super) open: bool,
    pub(super) file_scroll: ScrollHandle,
    pub(super) files: Option<Entity<FileTree>>,
    pub(super) choosing: bool,
}

impl SidePanels {
    pub(super) fn contains(&self, tab: SideTab) -> bool {
        self.tabs.contains(&tab)
    }

    fn visible(&self, is_git: bool) -> impl Iterator<Item = SideTab> {
        self.tabs
            .iter()
            .copied()
            .filter(move |tab| tab.available(is_git))
    }

    pub(super) fn select(&mut self, tab: SideTab) {
        self.selected = self.tabs.iter().position(|&t| t == tab).unwrap_or_else(|| {
            self.tabs.push(tab);
            self.tabs.len() - 1
        });
        self.choosing = false;
    }

    pub(super) fn close(&mut self, tab: SideTab) {
        if let Some(i) = self.tabs.iter().position(|&t| t == tab) {
            self.tabs.remove(i);
            if i < self.selected || self.selected == self.tabs.len() {
                self.selected = self.selected.saturating_sub(1);
            }
            if self.tabs.is_empty() {
                self.choosing = false;
            }
        }
    }
}

impl Workspace {
    pub(super) fn active_side_tab(&self) -> Option<SideTab> {
        let panels = &self.panels;
        if panels.choosing {
            return None;
        }
        panels
            .tabs
            .get(panels.selected)
            .copied()
            .filter(|tab| tab.available(self.view.is_git))
            .or_else(|| panels.visible(self.view.is_git).next())
    }

    pub(super) fn right_sidebar(&self, cx: &Context<Self>) -> Div {
        let active = self.active_side_tab();
        col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .when(
                self.panels.visible(self.view.is_git).next().is_some(),
                |d| d.child(self.panel_tabs(cx)),
            )
            .when(
                active == Some(SideTab::Review) && !self.view.git_error.is_empty(),
                |d| {
                    d.child(div().px_3().py_1().child(error_message(
                        "git-error",
                        &self.view.git_error,
                        cx,
                    )))
                },
            )
            .map(|panel| match active {
                None => panel.child(self.panel_picker(cx)),
                Some(SideTab::Terminal) => panel.child(self.side_terminal(cx)),
                Some(SideTab::Review) => panel.child(self.diff(cx)),
                Some(SideTab::Files) => panel.children(self.panels.files.clone()),
            })
    }

    fn panel_picker(&self, cx: &Context<Self>) -> Div {
        let mut list = col()
            .flex_1()
            .min_h_0()
            .px_3()
            .pt_4()
            .gap_1()
            .track_focus(&self.picker_focus)
            .key_context("YiPanelPicker")
            .child(
                div()
                    .px_3()
                    .pb_2()
                    .child(hint("打开面板", cx).font_weight(FontWeight::SEMIBOLD)),
            );
        for tab in [SideTab::Terminal, SideTab::Review, SideTab::Files] {
            if !tab.available(self.view.is_git) {
                continue;
            }
            let shortcut = match tab {
                SideTab::Terminal => "T",
                SideTab::Review => "D",
                SideTab::Files => "F",
            };
            let label = format!("打开{}面板", tab.name());
            list = list.child(
                Button::new(("choose-panel", tab as usize))
                    .ghost()
                    .w_full()
                    .h(px(42.))
                    .px_3()
                    .rounded_md()
                    .accessibility_label(label)
                    .disabled(self.is_processing() || self.view.work_dir.is_none())
                    .child(
                        row()
                            .w_full()
                            .gap_3()
                            .text_color(cx.theme().foreground)
                            .child(tab.icon().with_size(px(17.)))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(tab.name()),
                            )
                            .child(div().flex_1())
                            .when(self.panels.contains(tab), |d| {
                                d.child(
                                    Icon::new(IconName::Check)
                                        .small()
                                        .text_color(cx.theme().ring),
                                )
                            })
                            .child(
                                row()
                                    .w(px(24.))
                                    .h(px(22.))
                                    .justify_center()
                                    .rounded_sm()
                                    .bg(Surfaces::new(cx).card)
                                    .child(hint(shortcut, cx).font_family(MONO)),
                            ),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.click(Click::SideTab(tab), w, cx))),
            );
        }
        list
    }

    fn panel_tabs(&self, cx: &Context<Self>) -> TabBar {
        let active = self.active_side_tab();
        TabBar::new("side-panel-tabs")
            .underline()
            .w_full()
            .min_w_0()
            .h(px(36.))
            .flex_shrink_0()
            .px(px(SIDE_PANEL_INSET))
            .when_some(
                self.panels
                    .visible(self.view.is_git)
                    .position(|tab| Some(tab) == active),
                |bar, i| bar.selected_index(i),
            )
            .children(self.panels.visible(self.view.is_git).map(|tab| {
                Tab::new()
                    .prefix(div().pr_1().child(tab.icon().small()))
                    .label(tab.name())
                    .when(Some(tab) == active, |t| t.font_weight(FontWeight::MEDIUM))
                    .when(tab == SideTab::Review, |t| {
                        let changes = self.view.files.chunk_by(|a, b| a.path == b.path).count();
                        t.when(changes > 0, |t| {
                            t.child(
                                div()
                                    .ml_1()
                                    .px_1()
                                    .rounded_sm()
                                    .bg(cx.theme().secondary_hover)
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(changes.to_string()),
                            )
                        })
                    })
                    .suffix(
                        self.toolbar_button(
                            ("close-panel", tab as usize),
                            format!("关闭{}标签", tab.name()),
                            Icon::new(IconName::Close).text_color(cx.theme().muted_foreground),
                            Click::ClosePanel(tab),
                            cx,
                        )
                        .xsmall(),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.click(Click::SideTab(tab), w, cx)))
            }))
            .suffix(
                self.toolbar_button(
                    "add-side-panel",
                    "添加面板",
                    IconName::Plus,
                    Click::ChoosePanel,
                    cx,
                )
                .small()
                .selected(self.panels.choosing),
            )
    }
}
