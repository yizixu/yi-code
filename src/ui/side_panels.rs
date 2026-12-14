use super::{file_tree::FileTree, *};
use gpui::{
    assets::IconName as Asset,
    base::{Tab as BaseTab, Tabs as BaseTabs},
};

pub(super) const SIDE_PANEL_INSET: f32 = 12.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SideTab {
    Files,
    Review,
    Terminal,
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
            Self::Terminal => Icon::new(Asset::SquareTerminal),
            Self::Review => Icon::new(Asset::GitPullRequest),
            Self::Files => Icon::new(Asset::Files),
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
    pub(super) review_draft: String,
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

    pub(super) fn right_sidebar(&self, viewport_h: f32, cx: &Context<Self>) -> Div {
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
                Some(SideTab::Review) => panel.child(self.diff(viewport_h, cx)),
                Some(SideTab::Files) => panel.children(self.panels.files.clone()),
            })
    }

    fn panel_picker(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let mut list = col()
            .flex_1()
            .min_h_0()
            .px_3p5()
            .pt_4()
            .gap_1p5()
            .track_focus(&self.picker_focus)
            .key_context("YiPanelPicker")
            .child(
                div()
                    .px_2()
                    .pb_2()
                    .child(hint("打开面板", cx).font_weight(FontWeight::SEMIBOLD)),
            );
        for tab in [SideTab::Files, SideTab::Review, SideTab::Terminal] {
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
                    .h(px(44.))
                    .px_3()
                    .rounded(px(11.))
                    .bg(surfaces.over)
                    .border_1()
                    .border_color(surfaces.line)
                    .accessibility_label(label)
                    .disabled(self.is_processing() || self.tx.is_none())
                    .child(
                        row()
                            .w_full()
                            .gap_3()
                            .text_color(cx.theme().foreground)
                            .child(tab.icon().with_size(px(17.)).text_color(cx.theme().ring))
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
                                    .rounded(px(6.))
                                    .bg(surfaces.inset)
                                    .border_1()
                                    .border_color(surfaces.line)
                                    .child(hint(shortcut, cx).font_family(MONO)),
                            ),
                    )
                    .on_click(cx.listener(move |s, _, w, cx| s.click(Click::SideTab(tab), w, cx))),
            );
        }
        list
    }

    fn panel_tabs(&self, cx: &Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let active = self.active_side_tab();
        let visible: Vec<SideTab> = self.panels.visible(self.view.is_git).collect();
        let count = visible.len();
        let hover_bg = surfaces.over;
        let hover_fg = cx.theme().foreground;
        let tab_list = BaseTabs::new("side-panel-tabs")
            .flex()
            .flex_row()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap_1()
            .children(visible.into_iter().enumerate().map(|(i, tab)| {
                let is_active = Some(tab) == active;
                let icon_color = if is_active {
                    cx.theme().ring
                } else {
                    surfaces.sub
                };
                BaseTab::new(("side-tab", tab as usize))
                    .selected(is_active)
                    .set_position(i + 1, count)
                    .accessibility_label(tab.name())
                    .flex_1()
                    .min_w_0()
                    .h(px(34.))
                    .px_1p5()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .rounded(px(10.))
                    .border_1()
                    .text_size(rems(0.8125))
                    .cursor_pointer()
                    .when(is_active, |t| {
                        t.bg(surfaces.inspect_active_bg)
                            .border_color(surfaces.inspect_active_border)
                            .text_color(cx.theme().foreground)
                            .font_weight(FontWeight::MEDIUM)
                    })
                    .when(!is_active, |t| {
                        t.bg(transparent_black())
                            .border_color(transparent_black())
                            .text_color(surfaces.sub)
                            .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                    })
                    .on_click(cx.listener(move |s, _, w, cx| s.click(Click::SideTab(tab), w, cx)))
                    .child(tab.icon().with_size(px(14.)).text_color(icon_color))
                    .child(div().whitespace_nowrap().child(tab.name()))
                    .child(
                        Button::new(("close-panel", tab as usize))
                            .ghost()
                            .xsmall()
                            .size(px(16.))
                            .flex_shrink_0()
                            .rounded(px(4.))
                            .icon(
                                Icon::new(IconName::Close)
                                    .with_size(px(10.))
                                    .text_color(surfaces.mut_fg),
                            )
                            .accessibility_label(format!("关闭{}标签", tab.name()))
                            .tooltip(format!("关闭{}标签", tab.name()))
                            .disabled(self.is_processing() || self.tx.is_none())
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.click(Click::ClosePanel(tab), w, cx);
                            })),
                    )
            }));

        row()
            .h(STRIP_HEIGHT)
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .px_2p5()
            .gap_1()
            .border_b_1()
            .border_color(surfaces.line)
            .child(tab_list)
            .child(
                self.toolbar_button(
                    "add-side-panel",
                    "添加面板",
                    IconName::Plus,
                    Click::ChoosePanel,
                    cx,
                )
                .small()
                .size(px(28.))
                .flex_shrink_0()
                .rounded(px(8.))
                .selected(self.panels.choosing),
            )
    }
}
