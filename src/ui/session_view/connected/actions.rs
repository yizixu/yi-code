use super::*;
use yi_engine::cli::{Command as Request, Workspace as Work};

impl Workspace {
    /// Selection, drafts and open tabs belong to this window. Mutations go through the host.
    pub(in crate::ui) fn connected_click(
        &mut self,
        click: &Click,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match click {
            Click::NewSession(project, slot) => {
                if let Some(area) = self
                    .view
                    .library
                    .projects
                    .get(*project)
                    .and_then(|p| p.workspaces.get(*slot))
                {
                    let id = area.id.clone();
                    let providers = &self.connection.as_ref().unwrap().providers;
                    let agent = providers
                        .iter()
                        .copied()
                        .map(Agent::from)
                        .find(|agent| *agent == self.agent)
                        .or_else(|| providers.first().copied().map(Agent::from));
                    if let Some(agent) = agent {
                        self.create_connected_session(&id, agent, window, cx);
                    } else {
                        self.push_notice(
                            notices::NoticeLevel::Warning,
                            t("No available agents", "暂无可用智能体"),
                            cx,
                        );
                    }
                }
            }
            Click::OpenBot(id) | Click::NewBotTopic(id) => {
                if matches!(click, Click::OpenBot(_))
                    && let Some((latest, _, _)) = self.bot_topics(*id).first()
                {
                    self.submit_command(Command::SelectSession(latest.slug.clone()), window, cx);
                } else if let Some(area) = self.view.library.scratch_workspace() {
                    self.connected_bot(*id, area.id.clone(), window, cx);
                }
            }
            Click::StartBotInWorkspace(id, workspace) => {
                self.connected_bot(*id, workspace.clone(), window, cx)
            }
            Click::ToggleTheme => {
                let Some(owner) = self.machine_owner() else {
                    return false;
                };
                let _ = owner.update(cx, |s, cx| {
                    s.click(Click::ToggleTheme, window, cx);
                    self.settings.appearance = s.settings.appearance.clone();
                });
                cx.notify();
            }
            Click::Form(Form::Project) | Click::Browse => {
                return self
                    .connection
                    .as_ref()
                    .is_some_and(|c| c.client.cloud_id().is_some());
            }
            Click::Form(
                Form::WorkArea(_)
                | Form::EditWorkspace(_)
                | Form::DeleteWorkspace(_)
                | Form::Delete(..)
                | Form::AllArchives,
            )
            | Click::ToggleLeftSidebar
            | Click::ToggleProject(_)
            | Click::ToggleWorkspaceStatus(..)
            | Click::ToggleWorkspaceThreadsCollapse(_)
            | Click::ToggleWorkspaceThreadsMore(_)
            | Click::TogglePinSession(_)
            | Click::TogglePinGroup(_)
            | Click::ToggleBotTopics(_)
            | Click::ClearSearch
            | Click::Run(_)
            | Click::Save
            | Click::Chat(_)
            | Click::OpenImagePreview(_)
            | Click::StepImagePreview(_)
            | Click::CloseImagePreview
            | Click::Cancel => return false,
            _ => return true,
        }
        true
    }

    fn connected_bot(
        &mut self,
        id: Uuid,
        workspace: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.submit_request(
            Request::Bot {
                action: cli::Bot::Run {
                    workspace,
                    id,
                    activate: false,
                    notify: false,
                    allow_delegation: false,
                    batch: None,
                },
            },
            window,
            cx,
        );
    }

    pub(in crate::ui) fn create_connected_session(
        &mut self,
        workspace: &str,
        agent: Agent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = &self.connection else {
            return;
        };
        let Some(provider) = connection
            .providers
            .iter()
            .copied()
            .find(|provider| Agent::from(*provider) == agent)
        else {
            return;
        };
        if self.view.library.workspace_by_id(workspace).is_some() {
            self.agent = agent;
            self.submit_request(
                desktop::new_session(workspace.to_owned(), provider),
                window,
                cx,
            );
        }
    }

    pub(in crate::ui) fn submit_command(
        &mut self,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(connection) = &mut self.connection else {
            self.run(command, cx);
            return;
        };
        let library = &mut self.view.library;
        let request = match command {
            Command::SelectSession(id) => {
                if !self.connection_busy(cx)
                    && desktop::select(&mut self.view.library, None, Some(&id))
                {
                    self.clear_forms(window, cx);
                    self.sync_connected_selection(true, window, cx);
                }
                return;
            }
            Command::SelectWorkspace(project, slot) => {
                let Some(area) = library
                    .projects
                    .get(project)
                    .and_then(|p| p.workspaces.get(slot))
                else {
                    return;
                };
                let id = area.id.clone();
                if !self.connection_busy(cx)
                    && desktop::select(&mut self.view.library, Some(&id), None)
                {
                    self.clear_forms(window, cx);
                    self.sync_connected_selection(true, window, cx);
                }
                return;
            }
            Command::Add(path, name) if connection.client.cloud_id().is_none() => {
                Request::Project {
                    action: cli::Project::Add { path, name },
                }
            }
            Command::NewWorkspace(project, name, checkout) => {
                let Some(project) = library.projects.get(project).filter(|p| !p.scratch) else {
                    return;
                };
                Request::Workspace {
                    action: Work::Create {
                        project: project.dir.clone(),
                        name,
                        new_worktree: matches!(checkout, Checkout::NewWorktree),
                        worktree: match checkout {
                            Checkout::ExistingWorktree(path) => Some(path),
                            _ => None,
                        },
                    },
                }
            }
            Command::EditWorkspace(id, name, _) => Request::Workspace {
                action: Work::Edit {
                    id,
                    name: Some(name),
                    new_worktree: false,
                    worktree: None,
                    project_dir: false,
                },
            },
            Command::DeleteWorkspace(id) => Request::Workspace {
                action: Work::Delete { id, confirm: true },
            },
            Command::Archive(id, false) => Request::Session {
                action: Session::Restore { id },
            },
            Command::Archive(id, true) => Request::Session {
                action: Session::Archive { ids: vec![id] },
            },
            Command::ArchiveSessions(ids, true) => Request::Session {
                action: Session::Archive { ids },
            },
            Command::Delete(id) => Request::Session {
                action: Session::Delete { id, confirm: true },
            },
            Command::DeleteSessions(ids) => {
                let commands = ids
                    .into_iter()
                    .map(|id| Request::Session {
                        action: Session::Delete { id, confirm: true },
                    })
                    .collect();
                self.submit_requests(commands, window, cx);
                return;
            }
            _ => return,
        };
        self.submit_request(request, window, cx);
    }

    fn submit_request(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        if let Request::Session {
            action: Session::Archive { ids },
        } = &request
            && ids.iter().any(|id| self.connected_draft_pending(id, cx))
        {
            self.push_notice(
                notices::NoticeLevel::Warning,
                t(
                    "Cannot archive while there is an unsent draft or attachment",
                    "无法归档，有未发送的草稿或附件",
                ),
                cx,
            );
            return;
        }
        self.submit_requests(vec![request], window, cx);
    }

    fn submit_requests(
        &mut self,
        commands: Vec<Request>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if commands.is_empty() || !self.can_write() || self.connection_busy(cx) {
            return;
        }
        let Some(connection) = &mut self.connection else {
            return;
        };
        let client = connection.client.clone();
        connection.refresh = None;
        self.pending_command = Some(PendingCommand::Operation);
        self.error = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let mut update = desktop::Update::default();
            for command in commands {
                update = desktop::execute(&client, command)?;
            }
            anyhow::Ok(update)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.pending_command = None;
                let Some(connection) = &mut s.connection else {
                    return;
                };
                match result {
                    Ok(mut update) => {
                        let warning = update.warning.take();
                        connection.selection = update;
                        s.clear_forms(window, cx);
                        if let Some(warning) = warning {
                            s.push_notice(notices::NoticeLevel::Warning, warning, cx);
                        }
                    }
                    Err(error) => {
                        let message = format!("{error:#}");
                        if s.form.as_ref().is_some_and(Form::is_modal) {
                            s.error = Some(message.clone());
                        }
                        s.push_notice(notices::NoticeLevel::Error, message, cx);
                    }
                }
                s.refresh_connection(window, cx);
                cx.notify();
            });
        })
        .detach();
    }
}
