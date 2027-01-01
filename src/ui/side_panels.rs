use super::{file_tree::FileTree, *};
use gpui::{assets::IconName as Asset, component::popover::Popover};

pub(super) const SIDE_PANEL_INSET: f32 = 12.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SideTab {
    Files,
    Review,
    Terminal,
    SideChat,
    Browser,
    SystemFlow,
}

impl SideTab {
    pub(super) const ALL: [Self; 6] = [
        Self::Files,
        Self::Review,
        Self::Terminal,
        Self::SideChat,
        Self::Browser,
        Self::SystemFlow,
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
            Self::Terminal => t("Terminal", "终端"),
            Self::Review => t("Review", "审查"),
            Self::Files => t("Files", "文件"),
            Self::SideChat => t("Collaboration", "协作"),
            Self::Browser => t("Browser", "浏览器"),
            Self::SystemFlow => t("System Flow", "系统流程图"),
        }
    }

    fn shortcut_hint(self) -> &'static str {
        match self {
            Self::Files => "Ctrl+1",
            Self::Review => "Ctrl+2",
            Self::Terminal => "Ctrl+3",
            Self::SideChat => "Ctrl+4",
            Self::Browser => "Ctrl+5",
            Self::SystemFlow => "Ctrl+6",
        }
    }

    fn icon_asset(self) -> Asset {
        match self {
            Self::Terminal => Asset::SquareTerminal,
            Self::Review => Asset::GitPullRequest,
            Self::Files => Asset::Files,
            Self::SideChat => Asset::Network,
            Self::Browser => Asset::Globe,
            Self::SystemFlow => Asset::Workflow,
        }
    }
}

#[derive(Default)]
pub(super) struct SidePanels {
    active: Option<SideTab>,
    pub(super) open: bool,
    pub(super) expanded: bool,
    pub(super) file_scroll: UniformListScrollHandle,
    pub(super) files: Option<Entity<FileTree>>,
    pub(super) review_draft: String,
    pub(super) collaboration_view: side_chat::CollaborationView,
    pub(super) active_side_chat: Option<String>,
    pub(super) pending_focus_side_chat: Option<String>,
    pub(super) flow: Option<Entity<system_flow::FlowPanel>>,
}

impl SidePanels {
    pub(super) fn select(&mut self, tab: SideTab) {
        self.active = Some(tab);
    }

    pub(super) fn close(&mut self, tab: SideTab) {
        if self.active == Some(tab) {
            self.open = false;
            self.expanded = false;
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

    pub(super) fn is_right_sidebar_expanded(&self) -> bool {
        self.panels.open && self.panels.expanded && self.active_side_tab().is_some()
    }

    pub(super) fn panel_expand_button(
        &self,
        id: impl Into<ElementId>,
        size: f32,
        radius: f32,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Button {
        render_panel_expand_button(
            id,
            self.is_right_sidebar_expanded(),
            size,
            radius,
            surfaces,
            cx,
        )
        .on_click(cx.listener(|s, _, w, cx| {
            s.click(Click::ToggleRightSidebarExpand, w, cx);
        }))
    }

    fn activity_quota_button(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let ready = self.tx.is_some();
        let weak = cx.weak_entity();
        let weak_open = weak.clone();
        let weak_quota = weak;
        let quota_dot = self.quota_lowest_remaining().and_then(|remaining| {
            if remaining <= 10. {
                Some(surfaces.negative)
            } else if remaining <= 20. {
                Some(surfaces.warning)
            } else {
                None
            }
        });
        let quota_trigger = Button::new("sidebar-quota-trigger")
            .ghost()
            .size(px(34.))
            .px_0()
            .rounded(px(10.))
            .disabled(!ready)
            .when(ready, |b| b.cursor_pointer())
            .accessibility_label(t("Quota", "额度查询"))
            .tooltip(t("Quota", "额度查询"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(surfaces.soft)
                    .child(Icon::new(Asset::Gauge).with_size(px(17.))),
            );
        div()
            .debug_selector(|| "activity-quota-slot".into())
            .relative()
            .flex_shrink_0()
            .child(
                Popover::new("sidebar-quota")
                    .anchor(Anchor::RightCenter)
                    .offset(px(10.))
                    .p_0()
                    .w(px(368.))
                    .bg(cx.theme().popover)
                    .rounded(px(14.))
                    .border_1()
                    .border_color(surfaces.line)
                    .shadow(Surfaces::pane_shadow(cx))
                    .on_open_change(move |open, window, cx| {
                        let open = *open;
                        let _ = weak_open.update(cx, |s, cx| {
                            s.set_browser_overlay_open("sidebar-quota", open, window, cx);
                            if open {
                                s.ensure_quota_fresh(cx);
                            }
                        });
                    })
                    .trigger(quota_trigger)
                    .content(move |_, window, cx| {
                        let popover = cx.weak_entity();
                        if let Some(workspace) = weak_quota.upgrade() {
                            let max_body_h = Workspace::quota_popover_max_body_height(f32::from(
                                window.viewport_size().height,
                            ));
                            workspace.read(cx).quota_popover_panel(
                                weak_quota.clone(),
                                popover,
                                max_body_h,
                                cx,
                            )
                        } else {
                            div()
                        }
                    }),
            )
            .when_some(quota_dot, |d, color| {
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
    }

    pub(super) fn right_activity_bar(&self, toast_progress: f32, cx: &mut Context<Self>) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let active = self.active_side_tab();
        let open = self.panels.open;
        let busy = self.is_processing();
        let ready = self.tx.is_some();
        let changes = self.view.files.chunk_by(|a, b| a.path == b.path).count();
        let (count, pending, unread) = self.collaboration_counts();

        let buttons = SideTab::ALL.into_iter().map(|tab| {
            let can_open = self.connection.is_none() && tab.can_open(&self.view);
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

            let name = tab.name();
            let shortcut = tab.shortcut_hint();
            let tip = if self.connection.is_some() {
                tf!("{name} · Open on the host", "{name} · 请在主机上打开")
            } else if !can_open {
                if tab == SideTab::Review && self.view.work_dir.is_some() {
                    tf!(
                        "{name} · Not a Git repository",
                        "{name} · 当前目录不是 Git 仓库"
                    )
                } else {
                    tf!(
                        "{name} · Available in project workspaces only",
                        "{name} · 仅在项目工作区可用"
                    )
                }
            } else {
                match tab {
                    SideTab::Review if changes > 0 => {
                        if is_zh() {
                            format!("{name}（{shortcut}）· {changes} 处变更")
                        } else {
                            let noun = if changes == 1 { "change" } else { "changes" };
                            format!("{name} ({shortcut}) · {changes} {noun}")
                        }
                    }
                    SideTab::SideChat if count > 0 => {
                        let active_count = count - pending;
                        tf!(
                            "Collaboration (Ctrl+4) · {active_count} running, {pending} pending",
                            "协作（Ctrl+4）· {active_count} 个进行中，{pending} 个待处理"
                        )
                    }
                    SideTab::SideChat if unread => t(
                        "Collaboration (Ctrl+4) · Unread results",
                        "协作（Ctrl+4）· 有未读结果",
                    )
                    .into(),
                    _ => tf!("{name} ({shortcut})", "{name}（{shortcut}）"),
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
                    let badge = if tab == SideTab::SideChat {
                        effects::pulse_beacon(("right-tab-beacon", tab as usize), color, 6.)
                    } else {
                        div().size(px(6.)).rounded_full().bg(color)
                    };
                    d.child(div().absolute().top(px(5.)).right(px(5.)).child(badge))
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

        let quota_btn = self.activity_quota_button(&surfaces, cx);
        let notices_btn = self.activity_notices_button(&surfaces, toast_progress, cx);

        col()
            .w(px(ACTIVITY_BAR_WIDTH))
            .h_full()
            .flex_shrink_0()
            .py_1()
            .px(px(5.))
            .items_center()
            .justify_between()
            .child(col().w_full().items_center().gap_1p5().children(buttons))
            .child(
                col()
                    .w_full()
                    .items_center()
                    .gap_1()
                    .child(quota_btn)
                    .child(notices_btn),
            )
    }

    pub(super) fn right_sidebar_bg(&self, surfaces: &Surfaces) -> Hsla {
        if self.active_side_tab() == Some(SideTab::SideChat)
            && self.active_side_chat_session().is_some()
        {
            surfaces.content
        } else {
            surfaces.sidebar
        }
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
                Some(SideTab::SystemFlow) => panel.children(self.flow_panel(width, cx)),
            })
    }
}

pub(super) fn render_panel_expand_button(
    id: impl Into<ElementId>,
    expanded: bool,
    size: f32,
    radius: f32,
    surfaces: &Surfaces,
    cx: &App,
) -> Button {
    let label = if expanded {
        t("Exit Full Width", "退出铺满")
    } else {
        t("Expand to Full Width", "铺满应用宽度")
    };
    let tip = if expanded {
        t("Exit Full Width (Ctrl+Shift+M)", "退出铺满（Ctrl+Shift+M）")
    } else {
        t(
            "Expand to Full Width (Ctrl+Shift+M)",
            "铺满应用宽度（Ctrl+Shift+M）",
        )
    };
    let icon_size = if size >= 30. { 15. } else { 14. };
    Button::new(id)
        .ghost()
        .small()
        .size(px(size))
        .px_0()
        .flex_shrink_0()
        .rounded(px(radius))
        .cursor_pointer()
        .border_1()
        .border_color(if expanded {
            surfaces.accent_edge
        } else {
            transparent_black()
        })
        .when(expanded, |b| b.bg(surfaces.tint))
        .icon(
            Icon::new(if expanded {
                Asset::Minimize2
            } else {
                Asset::Maximize2
            })
            .with_size(px(icon_size))
            .text_color(if expanded {
                cx.theme().ring
            } else {
                surfaces.soft
            }),
        )
        .tooltip(tip)
        .accessibility_label(label)
}

#[cfg(test)]
mod tests {
    use super::{SidePanels, SideTab};
    use crate::{
        agent::Agent,
        ui::{View, Workspace},
    };
    use std::path::PathBuf;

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

        // Closing the active tab collapses the drawer and exits full-width mode.
        panels.expanded = true;
        panels.close(SideTab::Terminal);
        assert!(!panels.open);
        assert!(!panels.expanded);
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

    #[gpui::test]
    fn right_sidebar_expand_shortcut_works_across_panels_and_restores(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::store::Store;
        use gpui::Focusable as _;

        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.new_session(0, 0, Agent::AntigravityChat).unwrap();
        let work_dir = root.path().to_path_buf();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.view.library = store.library;
            // Keep the panel animation test on GPUI's deterministic scheduler.
            let tab = crate::ui::terminal_pane::tests::mock_tab(
                "PowerShell",
                crate::stream::Status::Running,
                false,
            );
            ws.terminals
                .entry(work_dir.clone())
                .or_default()
                .tabs
                .push(tab);
            ws.view.work_dir = Some(work_dir);
            ws.view.is_git = true;
            ws.left_sidebar_open = true;
            ws.panels.open = false;
            ws.sidebar_search.focus_handle(cx).focus(w, cx);
            ws
        });

        // Pressing Ctrl+Shift+M from inside an input opens and expands the right sidebar.
        cx.simulate_keystrokes("ctrl-shift-m");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.panels.open);
            assert!(ws.is_right_sidebar_expanded());
            assert_eq!(ws.active_side_tab(), Some(SideTab::Files));
            assert!(ws.left_sidebar_open);
        });

        // Switching across any right panel keeps full-width mode active.
        for (shortcut, expected) in [
            ("ctrl-2", SideTab::Review),
            ("ctrl-3", SideTab::Terminal),
            ("ctrl-4", SideTab::SideChat),
            ("ctrl-6", SideTab::SystemFlow),
            ("ctrl-5", SideTab::Browser),
        ] {
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();
            workspace.read_with(cx, |ws, _| {
                assert!(ws.panels.open);
                assert!(ws.is_right_sidebar_expanded());
                assert_eq!(ws.active_side_tab(), Some(expected));
            });
        }

        // Pressing Ctrl+Shift+M again restores split layout while keeping the active panel open.
        cx.simulate_keystrokes("ctrl-shift-m");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.panels.open);
            assert!(!ws.is_right_sidebar_expanded());
            assert_eq!(ws.active_side_tab(), Some(SideTab::Browser));
            assert!(ws.left_sidebar_open);
        });

        // Re-expanding and pressing Ctrl+B exits full-width and shows the left sidebar.
        cx.simulate_keystrokes("ctrl-shift-m");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| assert!(ws.is_right_sidebar_expanded()));
        cx.simulate_keystrokes("ctrl-b");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(ws.panels.open);
            assert!(!ws.is_right_sidebar_expanded());
            assert!(ws.left_sidebar_open);
        });

        // Re-expanding and closing the active panel via its tab shortcut collapses and clears expanded.
        cx.simulate_keystrokes("ctrl-shift-m");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| assert!(ws.is_right_sidebar_expanded()));
        cx.simulate_keystrokes("ctrl-5");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| {
            assert!(!ws.panels.open);
            assert!(!ws.is_right_sidebar_expanded());
            assert!(!ws.panels.expanded);
        });
    }
}
