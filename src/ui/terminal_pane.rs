use super::*;
use crate::terminal::TerminalTheme;
use std::{cell::RefCell, ops::Range, rc::Rc};

fn terminal_theme(cx: &App) -> TerminalTheme {
    let theme = cx.theme();
    TerminalTheme {
        dark: theme.is_dark(),
        foreground: u32::from(theme.foreground.to_rgb()) >> 8,
        background: u32::from(Surfaces::new(cx).terminal.to_rgb()) >> 8,
        cursor: u32::from(theme.caret.to_rgb()) >> 8,
    }
}

pub(super) struct Pane {
    pub focus: FocusHandle,
    marked: Rc<RefCell<String>>,
    channel: Option<Channel>,
    updates: TerminalUpdate,
    watcher: Option<Task<()>>,
}

impl Pane {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let focus = cx.focus_handle();
        cx.on_blur(&focus, window, |s, _, cx| {
            s.terminal.marked.borrow_mut().clear();
            cx.notify();
        })
        .detach();
        Self {
            focus,
            marked: Default::default(),
            channel: None,
            updates: TerminalUpdate::default(),
            watcher: None,
        }
    }

    pub(super) fn clear(&mut self) {
        self.watcher = None;
        self.channel = None;
        self.updates = TerminalUpdate::default();
        self.marked.borrow_mut().clear();
    }

    fn is_session(&self, channel: &Channel) -> bool {
        self.channel
            .as_ref()
            .is_some_and(|selected| selected.same_session(channel))
    }

    fn input(&self) -> Option<&Channel> {
        matches!(self.updates.status, TerminalStatus::Running)
            .then_some(self.channel.as_ref())
            .flatten()
    }
}

// The shell owns the editable line. Only the uncommitted IME composition lives here.
struct GridIme {
    marked: Rc<RefCell<String>>,
    caret: Bounds<Pixels>,
    channel: Channel,
    workspace: WeakEntity<Workspace>,
}

impl InputHandler for GridIme {
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut App,
    ) -> Option<UTF16Selection> {
        let end = self.marked.borrow().encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }
    fn marked_text_range(&mut self, _: &mut Window, _: &mut App) -> Option<Range<usize>> {
        let len = self.marked.borrow().encode_utf16().count();
        (len > 0).then_some(0..len)
    }
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<String> {
        let units: Vec<_> = self.marked.borrow().encode_utf16().collect();
        Some(String::from_utf16_lossy(units.get(range)?))
    }
    fn unmark_text(&mut self, window: &mut Window, _: &mut App) {
        self.marked.borrow_mut().clear();
        window.refresh();
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut App,
    ) {
        self.unmark_text(w, cx);
        if !text.is_empty()
            && let Err(error) = self.channel.send(TerminalInput::Text(text.into()))
        {
            let _ = self.workspace.update(cx, |s, cx| {
                if s.terminal.is_session(&self.channel) {
                    s.error = Some(error.to_string());
                }
                cx.notify();
            });
        }
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        w: &mut Window,
        _: &mut App,
    ) {
        *self.marked.borrow_mut() = text.into();
        w.refresh();
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Bounds<Pixels>> {
        Some(self.caret)
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<usize> {
        None
    }
}

impl Workspace {
    pub(super) fn cli_terminal(
        &mut self,
        action: yi_code::cli::Terminal,
        sender: Option<&str>,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<serde_json::Value> {
        use anyhow::{Context as _, ensure};
        use serde_json::json;
        use yi_code::cli::Terminal as T;
        let id = match &action {
            T::Open { workspace }
            | T::Read { workspace }
            | T::Send { workspace, .. }
            | T::Close { workspace } => workspace,
        };
        let (project, workspace) = self
            .view
            .library
            .workspaces()
            .find(|(_, w)| &w.id == id)
            .context("找不到指定工作区")?;
        let dir = workspace.directory(project).canonicalize()?;
        match action {
            T::Open { .. } => {
                if self.terminals.get(&dir).is_some_and(|session| {
                    matches!(session.updates.borrow().status, TerminalStatus::Exited(_))
                }) {
                    self.terminals.remove(&dir);
                }
                self.terminals
                    .entry(dir.clone())
                    .or_insert_with(|| Session::start(dir.clone(), terminal_theme(cx)));
                Ok(json!({"workspace_id": id, "accepted": true}))
            }
            T::Read { .. } => {
                let state = self
                    .terminals
                    .get(&dir)
                    .context("请先打开工作区终端")?
                    .updates
                    .borrow();
                let (status, detail) = match &state.status {
                    TerminalStatus::Starting => ("starting", None),
                    TerminalStatus::Running => ("running", None),
                    TerminalStatus::Exited(detail) => ("exited", Some(detail)),
                };
                Ok(
                    json!({"status": status, "detail": detail, "screen": state.screen.as_ref().map(|screen| &screen.text)}),
                )
            }
            T::Send {
                mut text, enter, ..
            } => {
                super::cli_commands::require_terminal_user(sender, "终端输入")?;
                ensure!(
                    !text.chars().any(char::is_control),
                    "终端输入含控制字符，请使用单行文本和 --enter"
                );
                let terminal = self.terminals.get(&dir).context("请先打开工作区终端")?;
                ensure!(
                    matches!(terminal.updates.borrow().status, TerminalStatus::Running),
                    "工作区终端还未就绪"
                );
                if enter {
                    text.push('\r');
                }
                terminal.channel.send(TerminalInput::Text(text))?;
                Ok(json!({"accepted": true}))
            }
            T::Close { .. } => {
                super::cli_commands::require_terminal_user(sender, "关闭终端")?;
                self.terminals.remove(&dir).context("工作区终端尚未打开")?;
                if self.view.work_dir.as_ref() == Some(&dir) {
                    self.terminal.clear();
                    self.panels.close(SideTab::Terminal);
                } else if let Some(panels) = self.inactive_panels.get_mut(&dir) {
                    panels.close(SideTab::Terminal);
                }
                cx.notify();
                Ok(json!({"closed": true}))
            }
        }
    }

    pub(super) fn sync_terminal_theme(&self, cx: &App) {
        let theme = terminal_theme(cx);
        for session in self.terminals.values() {
            session.theme.send_if_modified(|current| {
                if *current == theme {
                    return false;
                }
                *current = theme;
                true
            });
        }
    }

    pub(super) fn ensure_side_terminal(&mut self, restart: bool, cx: &mut Context<Self>) {
        let Some(dir) = self.view.work_dir.clone() else {
            return;
        };
        if restart
            && self.terminals.get(&dir).is_some_and(|session| {
                matches!(session.updates.borrow().status, TerminalStatus::Exited(_))
            })
        {
            self.terminals.remove(&dir);
        }
        let session = self
            .terminals
            .entry(dir.clone())
            .or_insert_with(|| Session::start(dir, terminal_theme(cx)));
        let channel = session.channel.clone();
        if self.terminal.is_session(&channel) {
            return;
        }
        self.terminal.clear();
        self.terminal.channel = Some(channel.clone());
        let mut updates = session.updates.clone();
        self.terminal.updates = updates.borrow_and_update().clone();
        self.terminal.watcher = Some(cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let update = updates.borrow_and_update().clone();
                let current = this.update(cx, |s, cx| {
                    if !s.terminal.is_session(&channel) {
                        return false;
                    }
                    s.terminal.updates = update;
                    if s.panels.open && s.active_side_tab() == Some(SideTab::Terminal) {
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    break;
                }
            }
        }));
    }

    pub(super) fn side_terminal(&self, cx: &Context<Self>) -> Div {
        let session = self
            .view
            .work_dir
            .as_ref()
            .and_then(|dir| self.terminals.get(dir));
        let Some(session) = session else {
            return col()
                .track_focus(&self.terminal.focus)
                .flex_1()
                .justify_center()
                .items_center()
                .child(hint("选择可用的项目目录后打开终端", cx));
        };
        let status = &self.terminal.updates.status;
        let exited = matches!(status, TerminalStatus::Exited(_));
        let background = self.terminal.updates.screen.as_ref().map_or_else(
            || Surfaces::new(cx).terminal,
            |grid| rgb(grid.background).into(),
        );
        let opacity = if self.settings.appearance.frosted_glass {
            0.44
        } else {
            1.
        };
        col()
            .flex_1()
            .min_h_0()
            .px(px(SIDE_PANEL_INSET))
            .pt(px(10.))
            .pb_3()
            .child(
                col()
                    .flex_1()
                    .min_h_0()
                    .rounded_md()
                    .overflow_hidden()
                    .bg(background.opacity(opacity))
                    .child(
                        row()
                            .h(px(34.))
                            .flex_shrink_0()
                            .gap_2()
                            .px_3()
                            .bg(cx.theme().secondary)
                            .border_b_1()
                            .border_color(cx.theme().border)
                            .child(dot(matches!(status, TerminalStatus::Running), cx))
                            .child(hint(
                                if exited {
                                    "终端已退出"
                                } else {
                                    "PowerShell"
                                },
                                cx,
                            ))
                            .when(exited, |d| {
                                d.child(
                                    Button::new("reopen-side-terminal")
                                        .small()
                                        .ghost()
                                        .label("重新打开终端")
                                        .on_click(cx.listener(|s, _, w, cx| {
                                            s.ensure_side_terminal(true, cx);
                                            s.terminal.focus.focus(w, cx);
                                            cx.notify();
                                        })),
                                )
                            }),
                    )
                    .child(self.terminal_grid(session, cx)),
            )
    }

    fn terminal_grid(&self, session: &Session, cx: &Context<Self>) -> Stateful<Div> {
        let pane = &self.terminal;
        let size_tx = session.size.clone();
        let grid = pane.updates.screen.as_deref();
        let (col_idx, row_idx) = grid.and_then(|g| g.cursor).unwrap_or_default();
        let caret = point(
            px(f32::from(col_idx) * CELL_W),
            px(f32::from(row_idx) * CELL_H),
        );
        let message = match &pane.updates.status {
            TerminalStatus::Starting => "正在启动 PowerShell…",
            TerminalStatus::Running => "PowerShell",
            TerminalStatus::Exited(message) => message,
        };
        div()
            .id("side-output")
            .accessibility_id("side-output")
            .role(Role::Log)
            .aria_label(grid.map_or_else(|| message.to_owned(), |g| g.text.clone()))
            .track_focus(&pane.focus)
            .key_context("YiTerminal")
            .on_click(cx.listener(|s, _, w, cx| {
                s.terminal.focus.focus(w, cx);
                cx.notify();
            }))
            .on_key_down(cx.listener(|s, event: &KeyDownEvent, w, cx| {
                if !s.terminal.focus.is_focused(w) {
                    return;
                }
                let Some(channel) = s.terminal.input() else {
                    return;
                };
                let k = &event.keystroke;
                let result = if (k.modifiers.control && k.key == "v")
                    || (k.modifiers.shift && k.key == "insert")
                {
                    cx.read_from_clipboard()
                        .and_then(|c| c.text())
                        .map_or(Ok(()), |text| {
                            TerminalInput::clipboard(&text).and_then(|input| channel.send(input))
                        })
                } else {
                    channel.send(TerminalInput::Key {
                        keystroke: k.clone(),
                        repeat: event.is_held,
                    })
                };
                if let Err(error) = result {
                    s.error = Some(error.to_string());
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_scroll(cx.listener(|s, e: &ScrollEvent, _, cx| {
                let dy: f32 = e.delta.pixel_delta(px(CELL_H)).y.into();
                if dy != 0.
                    && let Some(channel) = s.terminal.input()
                {
                    let _ = channel.send(TerminalInput::Scroll((-dy / CELL_H).round() as i32));
                    cx.stop_propagation();
                }
            }))
            .flex_1()
            .min_h_0()
            .min_w_0()
            .relative()
            .overflow_hidden()
            .border_1()
            .border_color(transparent_black())
            .focus(|d| d.border_color(cx.theme().ring))
            .px(px(SIDE_PANEL_INSET))
            .py_2()
            .child(self.terminal_cells(size_tx, caret, grid, message, cx))
    }

    fn terminal_cells(
        &self,
        size_tx: tokio::sync::watch::Sender<(u16, u16)>,
        caret: Point<Pixels>,
        grid: Option<&crate::terminal::Screen>,
        message: &str,
        cx: &Context<Self>,
    ) -> Div {
        let pane = &self.terminal;
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .on_children_prepainted(move |bounds, _, _| {
                        if let Some(b) = bounds.first() {
                            let w: f32 = b.size.width.into();
                            let h: f32 = b.size.height.into();
                            let next = (
                                (w / CELL_W).floor().clamp(2., 500.) as u16,
                                (h / CELL_H).floor().clamp(2., 250.) as u16,
                            );
                            size_tx.send_if_modified(|s| {
                                if *s == next {
                                    return false;
                                }
                                *s = next;
                                true
                            });
                        }
                    })
                    .child(div().size_full()),
            )
            .child(if let Some(g) = grid {
                col()
                    .font_family(MONO)
                    .text_size(px(14.))
                    .line_height(px(CELL_H))
                    .children(g.lines.iter().map(|line| {
                        row()
                            .h(px(CELL_H))
                            .flex_shrink_0()
                            .children(line.iter().map(|span| {
                                div()
                                    .w(px(f32::from(span.width) * CELL_W))
                                    .flex_shrink_0()
                                    .h(px(CELL_H))
                                    .whitespace_nowrap()
                                    .text_color(rgb(span.fg))
                                    .when_some(span.bg, |d, bg| d.bg(rgb(bg)))
                                    .when(span.bold, |d| d.font_weight(FontWeight::BOLD))
                                    .child(span.text.clone())
                            }))
                    }))
            } else {
                col()
                    .size_full()
                    .justify_center()
                    .items_center()
                    .px_3()
                    .child(if matches!(pane.updates.status, TerminalStatus::Starting) {
                        connection_indicator(message, true, cx).into_any_element()
                    } else {
                        hint(message.to_owned(), cx).into_any_element()
                    })
            })
            .when_some(pane.input().cloned(), |d, channel| {
                let focus = pane.focus.clone();
                let marked = pane.marked.clone();
                let workspace = cx.weak_entity();
                let composition = marked.borrow().clone();
                d.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, w, cx| {
                            w.handle_input(
                                &focus,
                                GridIme {
                                    marked,
                                    caret: Bounds::new(
                                        bounds.origin + caret,
                                        size(px(CELL_W), px(CELL_H)),
                                    ),
                                    channel,
                                    workspace,
                                },
                                cx,
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
                .when(!composition.is_empty(), |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(caret.x)
                            .top(caret.y)
                            .bg(Surfaces::new(cx).terminal)
                            .text_color(cx.theme().foreground)
                            .font_family(MONO)
                            .text_size(px(14.))
                            .line_height(px(CELL_H))
                            .child(composition),
                    )
                })
            })
    }
}
