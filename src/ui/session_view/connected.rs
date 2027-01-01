//! Data binding for a workbench attached to an already running engine.
mod actions;

use super::*;
use yi_engine::cli::desktop::{self, Desktop};

pub(in crate::ui) struct Connection {
    pub(in crate::ui) owner: Option<WeakEntity<Workspace>>,
    pub(in crate::ui) client: Client,
    pub(in crate::ui) chat: Option<Entity<SessionView>>,
    pub(in crate::ui) providers: Vec<cli::ProviderName>,
    subscription: Option<Task<()>>,
    refresh: Option<Task<()>>,
    pub(in crate::ui) refresh_pending: bool,
    watching: bool,
    loaded: bool,
    error: Option<String>,
    selection: desktop::Update,
}

impl Connection {
    pub(in crate::ui) fn new(client: Client, owner: Option<WeakEntity<Workspace>>) -> Self {
        Self {
            owner,
            client,
            chat: None,
            providers: Vec::new(),
            subscription: None,
            refresh: None,
            refresh_pending: false,
            watching: false,
            loaded: false,
            error: None,
            selection: Default::default(),
        }
    }

    pub(in crate::ui) fn can_write(&self) -> bool {
        self.watching && self.loaded
    }

    pub(in crate::ui) fn status(&self) -> Option<&str> {
        if self.can_write() {
            None
        } else if let Some(error) = &self.error {
            Some(error)
        } else {
            Some(t("Connecting to host…", "正在连接主机…"))
        }
    }

    pub(in crate::ui) fn empty_message(&self, view: &View) -> Option<String> {
        if let Some(status) = self.status() {
            Some(status.to_owned())
        } else if view.library.project().is_none() && self.client.cloud_id().is_some() {
            Some(t("No workspaces on this computer", "这台电脑上暂无工作区").to_owned())
        } else {
            None
        }
    }
}

impl Workspace {
    pub(in crate::ui) fn can_write(&self) -> bool {
        self.tx.is_some() || self.connection.as_ref().is_some_and(Connection::can_write)
    }

    pub(in crate::ui) fn connection_busy(&self, cx: &App) -> bool {
        self.connection.as_ref().is_some_and(|c| {
            self.pending_command.is_some()
                || c.chat.as_ref().is_some_and(|chat| chat.read(cx).is_busy())
        })
    }

    pub(in crate::ui) fn pause_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        connection.subscription = None;
        connection.refresh = None;
        connection.refresh_pending = false;
        connection.watching = false;
        connection.loaded = false;
        connection.error = None;
        if let Client::Cloud(device) = &connection.client {
            device.disconnect();
        }
        self.context_menu = None;
        self.select_connected_chat(None, window, cx);
    }

    pub(in crate::ui) fn resume_connection(
        &mut self,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        let client = connection.client.clone();
        if session.is_some() {
            connection.selection.session = session;
        }
        self.focus.focus(window, cx);
        #[cfg(feature = "acp-smoke")]
        window.set_window_title(&window_title(
            &client,
            t("yi-code · Main Chat", "yi-code · 主聊天"),
        ));
        #[cfg(not(feature = "acp-smoke"))]
        window.set_window_title(&client.cloud_device().map_or_else(
            || t("yi-code · Local Dev Workbench", "yi-code · 本地开发工作台").to_owned(),
            |name| format!("yi-code · {name}"),
        ));
        connection.subscription = Some(subscription::subscribe(
            client.clone(),
            |_| Session::WatchList {
                workspace: None,
                archived: false,
                all: true,
            },
            |s, event: Result<Value, String>, window, cx| {
                let Some(connection) = &mut s.connection else {
                    return;
                };
                connection.watching = event.is_ok();
                if let Err(error) = event {
                    connection.error = Some(error);
                    connection.loaded = false;
                    connection.refresh = None;
                    s.sync_connected_selection(false, window, cx);
                    // The engine deletes a revoked pairing only after the host confirms it.
                    if let Some(owner) = s.machine_owner() {
                        window.defer(cx, move |window, cx| {
                            let _ = owner.update(cx, |s, cx| s.refresh_machines(window, cx));
                        });
                    }
                } else {
                    s.refresh_connection(window, cx);
                }
            },
            window,
            cx,
        ));
        if !self.projects_hydrated
            && let Some(cached) = desktop::cached(&client)
        {
            self.apply_desktop(cached, false, window, cx);
        } else {
            self.sync_connected_selection(false, window, cx);
        }
    }

    // Serialize catalog reads. A burst of session events needs at most one follow-up read.
    pub(in crate::ui) fn refresh_connection(&mut self, window: &Window, cx: &mut Context<Self>) {
        let busy = self.connection_busy(cx);
        let Some(connection) = &mut self.connection else {
            return;
        };
        if connection.refresh.is_some() || !connection.watching || busy {
            connection.refresh_pending = true;
            return;
        }
        connection.refresh_pending = false;
        let client = connection.client.clone();
        connection.refresh = Some(cx.spawn_in(window, async move |this, cx| {
            let mut delay = subscription::RETRY_DELAY;
            loop {
                let target = client.clone();
                let result = cx
                    .background_executor()
                    .spawn(async move { desktop::load(&target) })
                    .await;
                let retry = this.update_in(cx, |s, window, cx| {
                    let busy = s.connection_busy(cx);
                    let Some(connection) = &mut s.connection else {
                        return false;
                    };
                    if busy {
                        connection.refresh = None;
                        connection.refresh_pending = true;
                        return false;
                    }
                    match result {
                        Ok(desktop) => {
                            connection.refresh = None;
                            connection.loaded = true;
                            connection.error = None;
                            let pending = connection.refresh_pending;
                            s.apply_desktop(desktop, true, window, cx);
                            if pending {
                                s.refresh_connection(window, cx);
                            }
                            false
                        }
                        Err(error) => {
                            connection.error = Some(format!("{error:#}"));
                            connection.loaded = false;
                            s.sync_connected_selection(false, window, cx);
                            true
                        }
                    }
                });
                if !retry.unwrap_or(false) {
                    break;
                }
                cx.background_executor().timer(delay).await;
                delay = (delay * 2).min(subscription::MAX_RETRY_DELAY);
            }
        }));
    }

    fn apply_desktop(
        &mut self,
        mut desktop: Desktop,
        live: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = &mut self.connection else {
            return;
        };
        let first = !self.projects_hydrated;
        let mut reveal = first;
        let mut error = None;
        desktop.retain_selection(&self.view.library);
        if let Some(target) = &connection.selection.session {
            match desktop.resolve_session(target) {
                Ok(id) if desktop::select(&mut desktop.view.library, None, Some(&id)) => {
                    reveal = true;
                }
                _ if !live => return,
                _ => {
                    error = Some(tf!("Session unavailable: {target}", "会话不可用：{target}"));
                    desktop.view.library.selected = None;
                }
            }
        } else if let Some(area) = &connection.selection.workspace {
            reveal = desktop::select(&mut desktop.view.library, Some(area), None);
        } else if let Some(path) = &connection.selection.project {
            let library = &mut desktop.view.library;
            library.selected = library
                .projects
                .iter()
                .position(|p| !p.scratch && p.dir == *path);
            reveal = true;
        } else if first {
            if connection.owner.is_none() || desktop.view.library.session().is_none() {
                desktop.select_latest();
            }
            if desktop.view.library.workspace().is_none() {
                desktop::select(&mut desktop.view.library, Some("scratch"), None);
            }
        }
        if live {
            connection.selection = Default::default();
        }
        if let Some(Form::WorkArea(index)) = self.form.as_ref()
            && self.view.library.projects.get(*index).map(|p| &p.dir)
                != desktop.view.library.projects.get(*index).map(|p| &p.dir)
        {
            self.form = None;
            self.context_menu = None;
            error = Some(
                t(
                    "The list of projects changed. Select a project again.",
                    "项目列表已变更，请重新选择项目。",
                )
                .to_owned(),
            );
        }
        self.expanded_projects = desktop
            .view
            .library
            .projects
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.scratch && self.ui_state.expanded_projects.contains(&p.dir))
            .map(|(index, _)| index)
            .collect();
        self.view = desktop.view;
        self.chats.connected_states = Some(desktop.states);
        connection.providers = desktop.providers;
        self.projects_hydrated = true;
        if let Some(error) = error {
            self.push_notice(notices::NoticeLevel::Error, error, cx);
        }
        self.sync_connected_selection(reveal, window, cx);
    }

    fn sync_connected_selection(
        &mut self,
        reveal: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let library = &self.view.library;
        let slug = library.session().map(|s| s.slug.clone());
        if reveal {
            let active_ws_id = library.workspace().map(|ws| ws.id.clone());
            if library.project().is_some_and(|p| p.scratch) {
                self.ui_state.active_nav = if let Some(bot) =
                    library.session().and_then(|s| s.bot_id)
                    && library.global_bot(bot).is_some()
                {
                    self.expanded_bots.insert(bot);
                    NavSection::BotsAndGroups
                } else {
                    NavSection::Conversations
                };
            } else if let Some(index) = library.selected {
                self.ui_state.active_nav = NavSection::Projects;
                self.expanded_projects.insert(index);
                self.sync_expanded_projects_state();
            }
            if let Some(ws_id) = active_ws_id {
                self.collapsed_workspaces.remove(&ws_id);
            }
        }
        self.select_connected_chat(slug, window, cx);
        cx.notify();
    }
}
