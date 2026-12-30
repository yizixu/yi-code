mod hosts;
mod sessions;
mod workspaces;

use super::{subscription::SessionUpdated, *};
use gpui::{assets::IconName as Asset, component::scroll::ScrollableElement};
use hosts::{ConnectedHost, HostId};
use std::collections::HashMap;

fn main_chat_title(client: &Client) -> String {
    window_title(client, t("yi-code · Main Chat", "yi-code · 主聊天"))
}

pub(crate) fn run_connected(dir: PathBuf, client: Client, id: Option<String>) {
    yi_session::i18n::init_from_data_dir(&dir);
    crate::run_workbench(dir, move |dir, window, cx| {
        let (mut appearance, send_key) = settings::session_preferences(&dir);
        appearance.frosted_glass = false;
        appearance.apply(window, cx);
        window.set_window_title(&main_chat_title(&client));
        let catalog = ConnectedWorkspace::cached_catalog(&client).unwrap_or_default();
        let mut workspace = ConnectedWorkspace {
            host_id: client.cloud_id().map(str::to_owned),
            client,
            dir,
            hosts: Vec::new(),
            catalog_tasks: HashMap::new(),
            host_generation: 0,
            send_key,
            catalog,
            workspace_id: None,
            workspace_to_select: None,
            workspace_form: None,
            sessions: HashMap::new(),
            show_archived: false,
            scroll: UniformListScrollHandle::default(),
            chat: None,
            drafts: HashMap::new(),
            loading: false,
            list_subscription: None,
            list_live: false,
            data_live: false,
            archived_live: false,
            watch_error: None,
            refresh_pending: true,
            refresh_task: None,
            refresh_error: None,
            error: None,
            warning: None,
        };
        workspace.read_hosts();
        if let Some(id) = id {
            workspace.select(Some(id), window, cx);
        }
        workspace.show_cached_sessions(window, cx);
        workspace.watch_list(window, cx);
        workspace.load_host_catalogs(window, cx);
        cx.observe_window_activation(window, |workspace, window, cx| {
            if window.is_window_active() && window.is_visible() {
                workspace.refresh(window, cx);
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
    session_id: Option<String>,
}

#[derive(Deserialize)]
struct WorkArea {
    id: String,
    name: String,
    project: PathBuf,
    project_name: String,
    project_key: Option<String>,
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
    client: Client,
    dir: PathBuf,
    hosts: Vec<ConnectedHost>,
    host_id: HostId,
    host_generation: u64,
    catalog_tasks: HashMap<HostId, Task<()>>,
    send_key: SendKey,
    catalog: Arc<Catalog>,
    workspace_id: Option<String>,
    workspace_to_select: Option<String>,
    workspace_form: Option<workspaces::WorkspaceForm>,
    sessions: HashMap<String, SessionLists>,
    show_archived: bool,
    scroll: UniformListScrollHandle,
    chat: Option<Entity<SessionView>>,
    drafts: HashMap<(HostId, String), Draft>,
    loading: bool,
    list_subscription: Option<Task<()>>,
    list_live: bool,
    data_live: bool,
    archived_live: bool,
    watch_error: Option<String>,
    refresh_pending: bool,
    refresh_task: Option<Task<()>>,
    refresh_error: Option<String>,
    error: Option<String>,
    warning: Option<String>,
}

impl ConnectedWorkspace {
    fn can_write(&self) -> bool {
        self.host_id.is_none() || (self.list_live && self.data_live && self.has_current_host())
    }

    fn sync_chat_access(&self, cx: &mut Context<Self>) {
        if let Some(chat) = &self.chat {
            let writable = self.can_write();
            chat.update(cx, |view, cx| {
                view.host_writable = writable;
                cx.notify();
            });
        }
    }

    fn watch_list(&mut self, window: &Window, cx: &Context<Self>) {
        let generation = self.host_generation;
        self.list_subscription = Some(subscription::subscribe(
            self.client.clone(),
            |_| Session::WatchList {
                workspace: None,
                archived: false,
                all: true,
            },
            move |workspace, event, window, cx| {
                if workspace.host_generation == generation {
                    workspace.list_changed(event, window, cx);
                }
            },
            window,
            cx,
        ));
    }

    fn set_loading(&mut self, loading: bool, window: &Window, cx: &mut Context<Self>) {
        self.loading = loading;
        if loading {
            self.refresh_pending |= self.refresh_task.take().is_some();
            self.error = None;
            self.warning = None;
        } else if self.refresh_pending {
            cx.defer_in(window, Self::refresh_if_ready);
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

    fn list_changed(
        &mut self,
        event: Result<Value, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 宿主只在版本改变时推送。首次订阅和重连的首帧也要读取完整目录。
        self.watch_error = event.err().map(|error| {
            tf!(
                "Session list subscription disconnected: {error}",
                "会话列表订阅已断开：{error}"
            )
        });
        self.list_live = self.watch_error.is_none();
        if self.list_live {
            self.refresh(window, cx);
        } else {
            self.data_live = false;
            self.archived_live = false;
            if self.host_id.is_some() {
                self.refresh_task = None;
                self.refresh_pending = true;
            }
        }
        self.sync_chat_access(cx);
        cx.notify();
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_pending = true;
        self.refresh_if_ready(window, cx);
    }

    fn refresh_if_ready(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.refresh_pending
            || self.loading
            || self.refresh_task.is_some()
            || (self.host_id.is_some() && !self.list_live)
            || self.chat_busy(cx)
        {
            return;
        }
        // 一次只读一份目录，读取期间到达的多次变化合并成下一次读取。
        self.refresh_pending = false;
        let archived = self.show_archived;
        let client = self.client.clone();
        let generation = self.host_generation;
        self.refresh_task = Some(cx.spawn_in(window, async move |this, cx| {
            let mut delay = subscription::RETRY_DELAY;
            let (catalog, sessions) = loop {
                let client = client.clone();
                let query = cx
                    .background_executor()
                    .spawn(async move { Self::load_sessions(&client, archived) });
                let error = match query.await {
                    Ok(result) => break result,
                    Err(error) => error,
                };
                if !this
                    .update(cx, |workspace, cx| {
                        if workspace.host_generation != generation {
                            return false;
                        }
                        workspace.data_live = false;
                        workspace.archived_live = false;
                        workspace.sync_chat_access(cx);
                        workspace.refresh_error = Some(tf!(
                            "Failed to load sessions: {error:#}",
                            "读取会话失败：{error:#}"
                        ));
                        cx.notify();
                        true
                    })
                    .unwrap_or(false)
                {
                    return;
                }
                cx.background_executor().timer(delay).await;
                delay = (delay * 2).min(subscription::MAX_RETRY_DELAY);
            };
            let _ = this.update_in(cx, |workspace, window, cx| {
                if workspace.host_generation != generation {
                    return;
                }
                workspace.refresh_task = None;
                workspace.refresh_error = None;
                if workspace.chat_busy(cx) {
                    workspace.refresh_pending = true;
                } else {
                    workspace.catalog = catalog;
                    workspace.data_live = workspace.list_live;
                    workspace.archived_live = archived && workspace.list_live;
                    workspace.sync_chat_access(cx);
                    workspace.update_sessions(sessions, archived, window, cx);
                    workspace.refresh_if_ready(window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_sessions(
        client: &Client,
        archived: bool,
    ) -> anyhow::Result<(Arc<Catalog>, Vec<SessionItem>)> {
        let catalog = Self::load_catalog(client)?;
        let rows = client.call_connected(Self::list_command(archived))?;
        Ok((catalog, Self::decode_sessions(rows)?))
    }

    fn decode_catalog(value: Value) -> anyhow::Result<Arc<Catalog>> {
        let mut catalog: Catalog = serde_json::from_value(value)?;
        catalog.providers.retain(|provider| provider.available);
        Ok(Arc::new(catalog))
    }

    fn load_catalog(client: &Client) -> anyhow::Result<Arc<Catalog>> {
        Self::decode_catalog(client.call_connected(cli::Command::Catalog { refresh: false })?)
    }

    fn cached_catalog(client: &Client) -> Option<Arc<Catalog>> {
        Self::decode_catalog(client.cached(&cli::Command::Catalog { refresh: false })?).ok()
    }

    fn list_command(archived: bool) -> cli::Command {
        cli::Command::Session {
            action: Session::List {
                workspace: None,
                archived,
                side_chat: false,
                parent: None,
                since: None,
            },
        }
    }

    fn decode_sessions(rows: Value) -> anyhow::Result<Vec<SessionItem>> {
        let mut sessions: Vec<SessionItem> = serde_json::from_value(rows)?;
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
        Ok(sessions)
    }

    fn cached_sessions(&self, archived: bool) -> Option<Vec<SessionItem>> {
        Self::decode_sessions(self.client.cached(&Self::list_command(archived))?).ok()
    }

    fn show_cached_archives(&mut self) {
        let Some(rows) = self.cached_sessions(true) else {
            return;
        };
        for lists in self.sessions.values_mut() {
            lists.archived.clear();
        }
        for session in rows
            .into_iter()
            .filter(|session| session.status == "archived")
        {
            self.sessions
                .entry(session.workspace_id.clone())
                .or_default()
                .archived
                .push(session);
        }
    }

    fn show_cached_sessions(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.host_id.is_none() {
            return;
        }
        if let Some(rows) = self.cached_sessions(false) {
            self.update_sessions(rows, false, window, cx);
            self.show_cached_archives();
        } else if let Some(rows) = self.cached_sessions(true) {
            self.update_sessions(rows, true, window, cx);
        } else {
            self.workspace_id = self
                .chat
                .as_ref()
                .and_then(|chat| chat.read(cx).snapshot.workspace_id.clone())
                .or_else(|| self.workspace_id.take())
                .or_else(|| self.catalog.current.workspace_id.clone())
                .or_else(|| self.catalog.workspaces.first().map(|area| area.id.clone()));
            if self.chat.is_none()
                && self.workspace_id == self.catalog.current.workspace_id
                && let Some(id) = self.catalog.current.session_id.clone()
                && SessionView::cached_snapshot(&self.client, &id).is_some()
            {
                self.select(Some(id), window, cx);
            } else if self.chat.is_none() && !self.current_sessions(false).is_empty() {
                self.select_first(window, cx);
            }
        }
    }

    fn create(&mut self, agent: cli::ProviderName, window: &Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace_id.clone() else {
            return;
        };
        if !self.can_write() || self.loading || self.chat_busy(cx) {
            return;
        }
        self.set_loading(true, window, cx);
        let client = self.client.clone();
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
                extensions: Default::default(),
                activate: false,
                standalone: true,
                notify: false,
                allow_delegation: false,
                batch: None,
            };
            let receipt = client.call_connected(cli::Command::Session { action })?;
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
                workspace.set_loading(false, window, cx);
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
                    if workspace.has_host_navigation() {
                        menu = workspace.host_menu_items(menu, &weak);
                    }
                    if !workspace.has_current_host() || !workspace.has_host_navigation() {
                        let generation = workspace.host_generation;
                        for area in &workspace.catalog.workspaces {
                            let id = area.id.clone();
                            let weak = weak.clone();
                            menu = menu.item(
                                PopupMenuItem::new(area.label())
                                    .checked(Some(&id) == workspace.workspace_id.as_ref())
                                    .on_click(move |_, window, cx| {
                                        let _ = weak.update(cx, |workspace, cx| {
                                            if workspace.host_generation == generation {
                                                workspace.switch_workspace(&id, window, cx);
                                            }
                                        });
                                    }),
                            );
                        }
                    }
                    menu = workspace.workspace_management_items(menu, weak.clone(), cx);
                }
                menu
            })
    }

    fn new_session_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let generation = self.host_generation;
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
                        if workspace.host_generation == generation {
                            workspace.create(agent, window, cx);
                        }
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
                                        if workspace.host_generation == generation {
                                            workspace.create(agent, window, cx);
                                        }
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
        includes_archived: bool,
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
        let selected_workspace = selected.and_then(|id| {
            sessions
                .iter()
                .find(|s| s.status != "archived" && &s.id == id)
                .map(|s| s.workspace_id.clone())
                .or_else(|| {
                    (self.host_id.is_some() && !self.data_live)
                        .then(|| self.chat.as_ref()?.read(cx).snapshot.workspace_id.clone())
                        .flatten()
                })
        });
        self.workspace_id = new_selection
            .clone()
            .or(selected_workspace)
            .or_else(|| {
                self.workspace_id.take().filter(|id| {
                    self.catalog.workspaces.iter().any(|w| &w.id == id)
                        || (self.host_id.is_some() && !self.data_live)
                })
            })
            .or_else(|| {
                sessions
                    .iter()
                    .find(|s| s.status != "archived")
                    .map(|s| s.workspace_id.clone())
            })
            .or_else(|| self.catalog.current.workspace_id.clone())
            .or_else(|| self.catalog.workspaces.first().map(|w| w.id.clone()));
        let clear_archived = includes_archived || self.host_id.is_none();
        self.sessions.retain(|_, lists| {
            lists.active.clear();
            if clear_archived {
                lists.archived.clear();
            }
            !lists.archived.is_empty()
        });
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
                        (self.host_id.clone(), view.session_key().clone()),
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
            window.set_window_title(&main_chat_title(&self.client));
            cx.notify();
            return;
        };
        self.workspace_to_select = None;
        let send_key = self.send_key;
        let draft = self
            .drafts
            .remove(&(self.host_id.clone(), id.clone()))
            .unwrap_or_default();
        let writable = self.can_write();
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
            let mut view = SessionView::new(self.client.clone(), id, Some(input), window, cx);
            view.attachments = draft.attachments;
            view.host_writable = writable;
            if writable && let Some(input) = &view.composer {
                input.focus_handle(cx).focus(window, cx);
            }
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
                } else {
                    workspace.refresh_if_ready(window, cx);
                }
                cx.notify();
            },
        )
        .detach();
        self.chat = Some(chat);
        cx.notify();
    }

    fn list_error(&self) -> Option<&str> {
        self.watch_error
            .as_deref()
            .or(self.refresh_error.as_deref())
    }

    fn feedback(&self, surfaces: &Surfaces, cx: &App) -> Div {
        col()
            .px_3()
            .gap_1()
            .when_some(self.error.as_ref(), |d, error| {
                d.child(error_message("session-operation-error", error, cx))
            })
            .when_some(self.list_error(), |d, error| {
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
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(main_chat_title(&self.client)),
            );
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
                                self.loading
                                    || (self.refresh_task.is_some()
                                        && self.refresh_error.is_none())
                                    || self.chat_busy(cx),
                            )
                            .on_click(cx.listener(|workspace, _, window, cx| {
                                // 手动刷新可以提前结束自动重试的等待。
                                workspace.refresh_task = None;
                                workspace.refresh_error = None;
                                workspace.read_hosts();
                                workspace.sync_chat_access(cx);
                                workspace.load_host_catalogs(window, cx);
                                if workspace.host_id.is_some() && !workspace.list_live {
                                    workspace.watch_list(window, cx);
                                }
                                workspace.refresh(window, cx);
                            })),
                    ),
            )
            .when(self.has_host_navigation(), |d| {
                d.child(self.host_navigation(&surfaces, cx))
            })
            .when(self.host_id.is_some() && !self.can_write(), |d| {
                let status = if self.list_error().is_some() {
                    t("Host offline · Read only", "主机离线 · 只读")
                } else if self.list_live && self.data_live {
                    t("Read only", "只读")
                } else {
                    t("Connecting to host · Read only", "正在连接主机 · 只读")
                };
                d.child(
                    div()
                        .id("connected-host-status")
                        .role(Role::Label)
                        .aria_value(status)
                        .px_3()
                        .pb_2()
                        .text_xs()
                        .text_color(surfaces.sub)
                        .child(status),
                )
            })
            .child(self.session_toolbar(cx))
            .when(
                !self.show_archived
                    && !self.loading
                    && !self.refresh_pending
                    && self.refresh_task.is_none()
                    && self.list_error().is_none()
                    && self.can_write()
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
                if self.error.is_some() || self.list_error().is_some() || self.warning.is_some() {
                    empty.child(self.feedback(&surfaces, cx))
                } else {
                    empty.child(hint(
                        if self.loading
                            || (self.catalog.workspaces.is_empty()
                                && (self.refresh_pending || self.refresh_task.is_some()))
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
