mod sessions;
mod workspaces;

use super::{subscription::SessionUpdated, *};
use gpui::{assets::IconName as Asset, component::scroll::ScrollableElement};
use std::collections::HashMap;

const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

pub(crate) fn run_connected(dir: PathBuf, id: Option<String>) {
    yi_session::i18n::init_from_data_dir(&dir);
    crate::run_workbench(dir, move |dir, window, cx| {
        let (mut appearance, send_key) = settings::session_preferences(&dir);
        appearance.frosted_glass = false;
        appearance.apply(window, cx);
        window.set_window_title(t("yi-code · Main Chat", "yi-code · 主聊天"));
        let mut workspace = ConnectedWorkspace {
            dir,
            send_key,
            catalog: Catalog::default(),
            workspace_id: None,
            workspace_to_select: None,
            workspace_form: None,
            sessions: HashMap::new(),
            show_archived: false,
            scroll: UniformListScrollHandle::default(),
            chat: None,
            drafts: HashMap::new(),
            loading: false,
            refresh_task: None,
            refresh_error: None,
            error: None,
            warning: None,
        };
        if let Some(id) = id {
            workspace.select(Some(id), window, cx);
        }
        workspace.refresh(window, cx);
        cx.observe_window_activation(window, |workspace, window, cx| {
            if window.is_window_active() && window.is_visible() {
                workspace.refresh(window, cx);
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH_INTERVAL).await;
                if this
                    .update_in(cx, |workspace, window, cx| {
                        if window.is_window_active() && window.is_visible() {
                            workspace.refresh(window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        workspace
    });
}

#[derive(Default, Deserialize)]
struct Catalog {
    current: Selection,
    workspaces: Vec<WorkArea>,
    providers: Vec<Provider>,
}

#[derive(Default, Deserialize)]
struct Selection {
    workspace_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkArea {
    id: String,
    name: String,
    project: PathBuf,
    project_name: String,
    scratch: bool,
}

impl WorkArea {
    fn label(&self) -> String {
        if self.scratch {
            self.name.clone()
        } else {
            format!("{} / {}", self.project_name, self.name)
        }
    }
}

#[derive(Deserialize)]
struct Provider {
    agent: cli::ProviderName,
    name: String,
    available: bool,
}

#[derive(Deserialize)]
struct SessionItem {
    workspace_id: String,
    id: String,
    name: String,
    agent: String,
    status: String,
    unread: bool,
    helper_for: Option<String>,
    updated_at: Option<chrono::DateTime<chrono::FixedOffset>>,
}

#[derive(Default)]
struct Draft {
    text: String,
    attachments: Vec<PathBuf>,
}

#[derive(Default)]
struct SessionLists {
    active: Vec<SessionItem>,
    archived: Vec<SessionItem>,
}

struct ConnectedWorkspace {
    dir: PathBuf,
    send_key: SendKey,
    catalog: Catalog,
    workspace_id: Option<String>,
    workspace_to_select: Option<String>,
    workspace_form: Option<workspaces::WorkspaceForm>,
    sessions: HashMap<String, SessionLists>,
    show_archived: bool,
    scroll: UniformListScrollHandle,
    chat: Option<Entity<SessionView>>,
    drafts: HashMap<String, Draft>,
    loading: bool,
    refresh_task: Option<Task<()>>,
    refresh_error: Option<String>,
    error: Option<String>,
    warning: Option<String>,
}

impl ConnectedWorkspace {
    fn set_loading(&mut self, loading: bool, cx: &mut Context<Self>) {
        self.loading = loading;
        if loading {
            self.refresh_task = None;
            self.error = None;
            self.warning = None;
        }
        // 提交期间暂停会话操作，弹窗遮住聊天时也暂停自动已读。
        if let Some(chat) = &self.chat {
            let busy = loading || self.workspace_form.is_some();
            chat.update(cx, |view, cx| {
                view.busy = busy;
                cx.notify();
            });
        }
        cx.notify();
    }

    fn refresh(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.loading || self.refresh_task.is_some() || self.chat_busy(cx) {
            return;
        }
        let archived = self.show_archived;
        let dir = self.dir.clone();
        let task = cx.background_executor().spawn(async move {
            let mut catalog: Catalog = serde_json::from_value(cli::call_connected(
                &dir,
                cli::Command::Catalog { refresh: false },
            )?)?;
            catalog.providers.retain(|provider| provider.available);
            let action = Session::List {
                workspace: None,
                archived,
                side_chat: false,
                parent: None,
                since: None,
            };
            let rows = cli::call_connected(&dir, cli::Command::Session { action })?;
            let mut sessions: Vec<SessionItem> = serde_json::from_value(rows)?;
            sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
            anyhow::Ok((catalog, sessions))
        });
        self.refresh_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.refresh_task = None;
                match result {
                    Ok((catalog, sessions)) if !workspace.chat_busy(cx) => {
                        workspace.refresh_error = None;
                        workspace.catalog = catalog;
                        workspace.update_sessions(sessions, window, cx);
                    }
                    Ok(_) => {}
                    Err(error) => {
                        workspace.refresh_error = Some(tf!(
                            "Failed to load sessions: {error:#}",
                            "读取会话失败：{error:#}"
                        ))
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn create(&mut self, agent: cli::ProviderName, window: &Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace_id.clone() else {
            return;
        };
        if self.loading || self.chat_busy(cx) {
            return;
        }
        self.set_loading(true, cx);
        let dir = self.dir.clone();
        let task = cx.background_executor().spawn(async move {
            let action = Session::New {
                workspace,
                agent,
                name: tf!(
                    "Quick Session {}",
                    "快速会话 {}",
                    chrono::Local::now().format("%m-%d %H:%M:%S")
                ),
                model: None,
                effort: None,
                speed: None,
                permission: None,
                configs: Vec::new(),
                wait: false,
                message: Box::default(),
                activate: false,
                standalone: true,
                notify: false,
                allow_delegation: false,
                batch: None,
            };
            let receipt = cli::call_connected(&dir, cli::Command::Session { action })?;
            receipt["session_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "{}",
                        t("Host did not return a session ID", "宿主未返回会话 ID")
                    )
                })
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.set_loading(false, cx);
                match result {
                    Ok(id) => {
                        workspace.select(Some(id), window, cx);
                        workspace.refresh(window, cx);
                    }
                    Err(error) => {
                        workspace.error = Some(tf!(
                            "Failed to create session: {error:#}",
                            "新建会话失败：{error:#}"
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn chat_busy(&self, cx: &App) -> bool {
        self.workspace_form.is_some() || self.chat.as_ref().is_some_and(|chat| chat.read(cx).busy)
    }

    fn switch_workspace(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading
            || self.workspace_id.as_deref() == Some(id)
            || !self.catalog.workspaces.iter().any(|area| area.id == id)
            || self.chat_busy(cx)
        {
            return;
        }
        self.workspace_id = Some(id.to_owned());
        self.workspace_to_select = None;
        self.error = None;
        self.warning = None;
        self.select_first(window, cx);
        cx.notify();
    }

    fn workspace_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let label = self
            .catalog
            .workspaces
            .iter()
            .find(|w| Some(&w.id) == self.workspace_id.as_ref())
            .map(WorkArea::label)
            .unwrap_or_else(|| t("Workspace", "工作区").into());
        let weak = cx.weak_entity();
        Button::new("workspace-menu")
            .ghost()
            .small()
            .disabled(self.loading || self.workspace_form.is_some())
            .accessibility_label(tf!("Switch workspace · {label}", "切换工作区 · {label}"))
            .tooltip(label.clone())
            .child(div().max_w(px(138.)).truncate().child(label))
            .child(Icon::new(Asset::ChevronDown).with_size(px(13.)))
            .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
                menu = menu.scrollable(true).max_h(px(320.));
                if let Some(workspace) = weak.upgrade() {
                    let workspace = workspace.read(cx);
                    for area in &workspace.catalog.workspaces {
                        let id = area.id.clone();
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(area.label())
                                .checked(Some(&id) == workspace.workspace_id.as_ref())
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |workspace, cx| {
                                        workspace.switch_workspace(&id, window, cx);
                                    });
                                }),
                        );
                    }
                    menu = workspace.workspace_management_items(menu, weak.clone(), cx);
                }
                menu
            })
    }

    fn new_session_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let new = Button::new("new-session")
            .small()
            .w_full()
            .icon(Asset::Plus)
            .label(t("New Session", "新建会话"))
            .disabled(self.loading || self.workspace_id.is_none() || self.chat_busy(cx));
        let button = match self.catalog.providers.as_slice() {
            [] => new
                .disabled(true)
                .tooltip(t("No available agents", "暂无可用智能体"))
                .into_any_element(),
            [provider] => {
                let agent = provider.agent;
                new.tooltip(provider.name.clone())
                    .on_click(cx.listener(move |workspace, _, window, cx| {
                        workspace.create(agent, window, cx);
                    }))
                    .into_any_element()
            }
            providers => {
                let options: Vec<_> = providers
                    .iter()
                    .map(|p| (p.name.clone(), p.agent))
                    .collect();
                let weak = cx.weak_entity();
                new.dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, cx| {
                    for (label, agent) in options.iter().cloned() {
                        let weak = weak.clone();
                        menu = menu.item(
                            PopupMenuItem::new(label)
                                .icon(agent_icon(agent.into(), cx))
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |workspace, cx| {
                                        workspace.create(agent, window, cx)
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element()
            }
        };
        div().min_w_0().flex_1().child(button)
    }

    fn current_sessions(&self, archived: bool) -> &[SessionItem] {
        self.workspace_id
            .as_ref()
            .and_then(|id| self.sessions.get(id))
            .map(|lists| {
                if archived {
                    lists.archived.as_slice()
                } else {
                    lists.active.as_slice()
                }
            })
            .unwrap_or_default()
    }

    fn update_sessions(
        &mut self,
        sessions: Vec<SessionItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let new_selection = self.workspace_to_select.take().and_then(|id| {
            if self.catalog.workspaces.iter().any(|area| area.id == id) {
                Some(id)
            } else {
                self.warning = Some(
                    t(
                        "Workspace created, but it was not found after refresh",
                        "已创建工作区，但刷新后找不到该工作区",
                    )
                    .into(),
                );
                None
            }
        });
        let selected = self.chat.as_ref().map(|chat| chat.read(cx).session_key());
        // 显式指定的 ID 可能是尚未解析的供应商 ID，只有原先在列表中的会话消失才切换。
        let was_listed = self
            .current_sessions(false)
            .iter()
            .any(|s| Some(&s.id) == selected);
        self.workspace_id = new_selection
            .clone()
            .or_else(|| {
                sessions
                    .iter()
                    .find(|s| s.status != "archived" && Some(&s.id) == selected)
                    .map(|s| s.workspace_id.clone())
            })
            .or_else(|| {
                self.workspace_id
                    .take()
                    .filter(|id| self.catalog.workspaces.iter().any(|w| &w.id == id))
            })
            .or_else(|| {
                sessions
                    .iter()
                    .find(|s| s.status != "archived")
                    .map(|s| s.workspace_id.clone())
            })
            .or_else(|| self.catalog.current.workspace_id.clone())
            .or_else(|| self.catalog.workspaces.first().map(|w| w.id.clone()));
        self.sessions.clear();
        for session in sessions {
            let lists = self
                .sessions
                .entry(session.workspace_id.clone())
                .or_default();
            if session.status == "archived" {
                lists.archived.push(session);
            } else {
                lists.active.push(session);
            }
        }
        if new_selection.is_some() {
            self.show_archived = false;
            self.select_first(window, cx);
        } else if let Some(index) = self
            .current_sessions(false)
            .iter()
            .position(|s| Some(&s.id) == selected)
        {
            if !was_listed && !self.show_archived {
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            }
        } else if self.chat.is_none() || was_listed {
            self.select_first(window, cx);
        }
    }

    fn select_first(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll = UniformListScrollHandle::default();
        let id = self
            .current_sessions(false)
            .first()
            .map(|item| item.id.clone());
        self.select(id, window, cx);
    }

    fn select(&mut self, id: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(current) = &self.chat {
            let view = current.read(cx);
            if view.busy || Some(view.session_key()) == id.as_ref() {
                return;
            }
            if let Some(input) = &view.composer {
                let text = input.read(cx).value();
                if !text.is_empty() || !view.attachments.is_empty() {
                    self.drafts.insert(
                        view.session_key().clone(),
                        Draft {
                            text: text.to_string(),
                            attachments: view.attachments.clone(),
                        },
                    );
                }
            }
            current.update(cx, |view, _| view.stop_watching());
        }
        let Some(id) = id else {
            self.chat = None;
            #[cfg(feature = "acp-smoke")]
            window.set_window_title(t("yi-code · Main Chat", "yi-code · 主聊天"));
            cx.notify();
            return;
        };
        self.workspace_to_select = None;
        let send_key = self.send_key;
        let draft = self.drafts.remove(&id).unwrap_or_default();
        let chat = cx.new(|cx| {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(2, 5)
                    .submit_on_enter(send_key == SendKey::Enter)
                    .placeholder(tf!(
                        "Continue conversation ({} to send, {})",
                        "继续对话（{} 发送，{}）",
                        send_key.label(),
                        send_key.newline_hint()
                    ))
            });
            if !draft.text.is_empty() {
                input.update(cx, |input, cx| input.set_value(draft.text, window, cx));
            }
            cx.subscribe_in(
                &input,
                window,
                move |view: &mut SessionView, _, event, window, cx| {
                    if matches!(
                        event,
                        InputEvent::PressEnter {
                            shift: false,
                            secondary: false
                        }
                    ) && send_key == SendKey::Enter
                    {
                        view.send(window, cx);
                    }
                    cx.notify();
                },
            )
            .detach();
            input.focus_handle(cx).focus(window, cx);
            let mut view = SessionView::new(self.dir.clone(), id, Some(input), window, cx);
            view.attachments = draft.attachments;
            view
        });
        cx.subscribe_in(
            &chat,
            window,
            |workspace, chat, event: &SessionUpdated, window, cx| {
                if workspace.chat.as_ref() != Some(chat) {
                    return;
                }
                if event.refresh_list {
                    workspace.refresh(window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        self.chat = Some(chat);
        cx.notify();
    }

    fn feedback(&self, surfaces: &Surfaces, cx: &App) -> Div {
        col()
            .px_3()
            .gap_1()
            .when_some(self.error.as_ref(), |d, error| {
                d.child(error_message("session-operation-error", error, cx))
            })
            .when_some(self.refresh_error.as_ref(), |d, error| {
                d.child(error_message("session-list-error", error, cx))
            })
            .when_some(self.warning.as_ref(), |d, warning| {
                d.child(
                    div()
                        .id("session-operation-warning")
                        .role(Role::Alert)
                        .aria_label(warning.clone())
                        .text_color(surfaces.warning)
                        .child(warning.clone()),
                )
            })
    }
}

impl Render for ConnectedWorkspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surfaces = Surfaces::for_mode(false, cx);
        let title = row()
            .flex_1()
            .gap_2()
            .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |d| {
                d.pl(px(68.))
            })
            .child(brand_logo(cx))
            .child(t("yi-code · Main Chat", "yi-code · 主聊天"));
        let sidebar = col()
            .w(px(LEFT_SIDEBAR_WIDTH))
            .flex_shrink_0()
            .min_h_0()
            .child(
                row()
                    .h(STRIP_HEIGHT)
                    .px_3()
                    .justify_between()
                    .child(self.workspace_menu(cx))
                    .child(
                        Button::new("refresh-sessions")
                            .ghost()
                            .small()
                            .label(t("Refresh", "刷新"))
                            .disabled(
                                self.loading || self.refresh_task.is_some() || self.chat_busy(cx),
                            )
                            .on_click(cx.listener(|workspace, _, window, cx| {
                                workspace.refresh(window, cx)
                            })),
                    ),
            )
            .child(self.session_toolbar(cx))
            .when(
                !self.show_archived
                    && !self.loading
                    && self.refresh_task.is_none()
                    && self.refresh_error.is_none()
                    && self.catalog.providers.is_empty(),
                |d| d.child(hint(t("No available agents", "暂无可用智能体"), cx)),
            )
            .when(self.chat.is_some(), |d| {
                d.child(self.feedback(&surfaces, cx))
            })
            .child(
                div()
                    .relative()
                    .min_h_0()
                    .flex_1()
                    .child(self.session_list(cx))
                    .vertical_scrollbar(&self.scroll),
            );
        let center = center_pane(&surfaces, window, cx)
            .children(self.chat.clone())
            .when(self.chat.is_none(), |d| {
                let empty = d.items_center().justify_center().px_4();
                if self.error.is_some() || self.refresh_error.is_some() || self.warning.is_some() {
                    empty.child(self.feedback(&surfaces, cx))
                } else {
                    empty.child(hint(
                        if self.loading
                            || (self.catalog.workspaces.is_empty() && self.refresh_task.is_some())
                        {
                            t("Connecting to engine…", "正在连接引擎…")
                        } else {
                            t("No sessions yet", "暂无会话")
                        },
                        cx,
                    ))
                }
            })
            .child(effects::pane_glass_rim(cx));
        col()
            .relative()
            .size_full()
            .bg(surfaces.sidebar)
            .text_color(cx.theme().foreground)
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .on_action(cx.listener(|_, _: &QuitWorkbench, _, cx| cx.quit()))
            .child(window_title_bar(AppTitleBar::new().child(title)))
            .child(
                row()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .px(px(PANEL_GAP))
                    .pb(px(PANEL_GAP))
                    .gap(px(PANEL_GAP))
                    .child(sidebar)
                    .child(center),
            )
            .when_some(self.workspace_form.as_ref(), |d, form| {
                d.child(self.workspace_dialog(form, &surfaces, cx))
            })
    }
}
