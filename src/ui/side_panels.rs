use super::{file_tree::FileTree, *};
use gpui::assets::IconName as Asset;

pub(super) const SIDE_PANEL_INSET: f32 = 12.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SideTab {
    Files,
    Review,
    Terminal,
    SideChat,
    Browser,
}

impl SideTab {
    pub(super) const ALL: [Self; 5] = [
        Self::Files,
        Self::Review,
        Self::Terminal,
        Self::SideChat,
        Self::Browser,
    ];

    pub(super) fn available(self, is_git: bool) -> bool {
        self != Self::Review || is_git
    }

    pub(super) fn can_open(self, view: &View) -> bool {
        matches!(self, Self::SideChat | Self::Browser)
            || (view.work_dir.is_some() && self.available(view.is_git))
    }

    pub(super) fn default_for(view: &View) -> Self {
        if view.work_dir.is_some() {
            Self::Files
        } else {
            Self::SideChat
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Terminal => "终端",
            Self::Review => "审查",
            Self::Files => "文件",
            Self::SideChat => "协作",
            Self::Browser => "浏览器",
        }
    }

    fn shortcut_hint(self) -> &'static str {
        match self {
            Self::Files => "Ctrl+1",
            Self::Review => "Ctrl+2",
            Self::Terminal => "Ctrl+3",
            Self::SideChat => "Ctrl+4",
            Self::Browser => "Ctrl+5",
        }
    }

    fn icon_asset(self) -> Asset {
        match self {
            Self::Terminal => Asset::SquareTerminal,
            Self::Review => Asset::GitPullRequest,
            Self::Files => Asset::Files,
            Self::SideChat => Asset::Network,
            Self::Browser => Asset::Globe,
        }
    }
}

#[derive(Default)]
pub(super) struct SidePanels {
    active: Option<SideTab>,
    pub(super) open: bool,
    pub(super) file_scroll: UniformListScrollHandle,
    pub(super) files: Option<Entity<FileTree>>,
    pub(super) review_draft: String,
    pub(super) collaboration_view: side_chat::CollaborationView,
    pub(super) active_side_chat: Option<String>,
    pub(super) pending_focus_side_chat: Option<String>,
}

impl SidePanels {
    pub(super) fn select(&mut self, tab: SideTab) {
        self.active = Some(tab);
    }

    pub(super) fn close(&mut self, tab: SideTab) {
        if self.active == Some(tab) {
            self.open = false;
        }
    }
}

impl Workspace {
    pub(super) fn active_side_tab(&self) -> Option<SideTab> {
        self.panels
            .active
            .filter(|tab| tab.can_open(&self.view))
            .or_else(|| {
                let fallback = SideTab::default_for(&self.view);
                fallback.can_open(&self.view).then_some(fallback)
            })
    }

    pub(super) fn right_activity_bar(&self, cx: &mut Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let active = self.active_side_tab();
        let open = self.panels.open;
        let busy = self.is_processing();
        let ready = self.tx.is_some();
        let changes = self.view.files.chunk_by(|a, b| a.path == b.path).count();
        let (count, pending, unread) = self.collaboration_counts();

        let buttons = SideTab::ALL.into_iter().map(|tab| {
            let can_open = tab.can_open(&self.view);
            let disabled = busy || !ready || !can_open;
            let is_active = active == Some(tab) && can_open;
            let open_active = open && is_active;

            let dot_color = if open_active || !can_open {
                None
            } else {
                match tab {
                    SideTab::Review if changes > 0 => Some(cx.theme().ring),
                    SideTab::SideChat if count == 0 && unread => Some(surfaces.positive_badge_fg),
                    _ => None,
                }
            };

            let tip = if !can_open {
                if tab == SideTab::Review && self.view.work_dir.is_some() {
                    format!("{} · 当前目录不是 Git 仓库", tab.name())
                } else {
                    format!("{} · 仅在项目工作区可用", tab.name())
                }
            } else {
                match tab {
                    SideTab::Review if changes > 0 => {
                        format!(
                            "{}（{}）· {changes} 处变更",
                            tab.name(),
                            tab.shortcut_hint()
                        )
                    }
                    SideTab::SideChat if count > 0 => format!(
                        "协作（Ctrl+4）· {} 个进行中，{pending} 个待处理",
                        count - pending
                    ),
                    SideTab::SideChat if unread => "协作（Ctrl+4）· 有未读结果".into(),
                    _ => format!("{}（{}）", tab.name(), tab.shortcut_hint()),
                }
            };

            let icon_color = if open_active {
                cx.theme().ring
            } else if is_active {
                cx.theme().foreground
            } else if !can_open {
                surfaces.sub.opacity(0.45)
            } else {
                surfaces.soft
            };

            div()
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .w_full()
                .child(
                    Button::new(("right-activity-tab", tab as usize))
                        .ghost()
                        .size(px(34.))
                        .px_0()
                        .rounded(px(10.))
                        .disabled(disabled)
                        .when(!disabled, |b| b.cursor_pointer())
                        .border_1()
                        .border_color(if open_active {
                            surfaces.accent_edge
                        } else {
                            transparent_black()
                        })
                        .when(open_active, |b| b.bg(surfaces.tint))
                        .when(is_active && !open_active, |b| {
                            b.bg(surfaces.over.opacity(0.65))
                        })
                        .accessibility_label(tab.name())
                        .tooltip(tip)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(icon_color)
                                .child(Icon::new(tab.icon_asset()).with_size(px(17.))),
                        )
                        .on_click(cx.listener(move |s, _, w, cx| {
                            if s.panels.open && s.active_side_tab() == Some(tab) {
                                s.click(Click::ToggleSidebar, w, cx);
                            } else {
                                s.click(Click::SideTab(tab), w, cx);
                            }
                        })),
                )
                .when_some(dot_color, |d, color| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(5.))
                            .right(px(5.))
                            .size(px(6.))
                            .rounded_full()
                            .bg(color),
                    )
                })
                .when(tab == SideTab::SideChat && count > 0, |d| {
                    d.child(
                        row()
                            .absolute()
                            .top(px(0.))
                            .right(px(1.))
                            .min_w(px(16.))
                            .h(px(16.))
                            .px_1()
                            .justify_center()
                            .rounded_full()
                            .text_size(px(10.))
                            .line_height(px(14.))
                            .font_weight(FontWeight::BOLD)
                            .bg(if pending > 0 {
                                surfaces.warning
                            } else {
                                cx.theme().ring
                            })
                            .text_color(surfaces.terminal)
                            .child(if count > 99 {
                                "99+".into()
                            } else {
                                count.to_string()
                            }),
                    )
                })
        });

        col()
            .w(px(ACTIVITY_BAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .py_1()
            .px(px(5.))
            .items_center()
            .gap_1p5()
            .children(buttons)
    }

    pub(super) fn right_sidebar(
        &self,
        width: f32,
        viewport_h: f32,
        browser_surface_allowed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let active = self.active_side_tab();
        col()
            .size_full()
            .min_h_0()
            .min_w_0()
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
                None => panel,
                Some(SideTab::Terminal) => panel.child(self.side_terminal(window, cx)),
                Some(SideTab::Review) => panel.child(self.diff(viewport_h, cx)),
                Some(SideTab::Files) => panel.children(self.panels.files.clone()),
                Some(SideTab::SideChat) => panel.child(self.side_chat_panel(width, window, cx)),
                Some(SideTab::Browser) => {
                    panel.child(self.side_browser(browser_surface_allowed, window, cx))
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn side_panels_select_and_close_tracks_active_tab() {
        let mut panels = SidePanels::default();
        panels.select(SideTab::Files);
        panels.open = true;
        assert_eq!(panels.active, Some(SideTab::Files));

        panels.select(SideTab::Terminal);
        assert_eq!(panels.active, Some(SideTab::Terminal));

        // Closing a non-active tab keeps the drawer open.
        panels.close(SideTab::Files);
        assert!(panels.open);

        // Closing the active tab collapses the drawer.
        panels.close(SideTab::Terminal);
        assert!(!panels.open);
    }

    #[::core::prelude::v1::test]
    fn browser_tab_is_available_in_both_standalone_and_workspace_views() {
        let mut view = View::default();
        assert!(SideTab::Browser.can_open(&view));
        assert!(!SideTab::Files.can_open(&view));

        view.work_dir = Some(PathBuf::from(r"D:\code\yi-code"));
        assert!(SideTab::Browser.can_open(&view));
        assert!(SideTab::Files.can_open(&view));
    }
}
