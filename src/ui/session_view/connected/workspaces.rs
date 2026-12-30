use super::*;
use anyhow::{Context as _, Result, ensure};
use yi_engine::cli::Workspace as Work;

#[derive(Clone, Deserialize)]
struct ProjectItem {
    name: String,
    path: PathBuf,
}

#[derive(Clone)]
enum WorkspaceTarget {
    Create { project: ProjectItem, add: bool },
    Rename { id: String, name: String },
}

enum WorkspaceUpdate {
    Created { id: String, warning: Option<String> },
    Renamed,
}

pub(super) struct WorkspaceForm {
    target: WorkspaceTarget,
    projects: Vec<ProjectItem>,
    input: Entity<InputState>,
    previous_focus: Option<FocusHandle>,
    error: Option<String>,
}

impl WorkspaceTarget {
    fn title(&self) -> &'static str {
        match self {
            Self::Create { .. } => t("New Workspace", "新建工作区"),
            Self::Rename { .. } => t("Rename Workspace", "重命名工作区"),
        }
    }

    fn accepts_name(&self, name: &str) -> bool {
        !name.is_empty() && !matches!(self, Self::Rename { name: current, .. } if current == name)
    }

    fn submit(&mut self, client: &Client, name: String) -> Result<WorkspaceUpdate> {
        let workspace_command = |action| client.call_connected(cli::Command::Workspace { action });
        match self {
            Self::Create { project, add } => {
                let just_added = *add;
                if just_added {
                    let action = cli::Project::Add {
                        path: project.path.clone(),
                        name: None,
                    };
                    let receipt = client
                        .call_connected(cli::Command::Project { action })
                        .context(t("Failed to add project", "添加项目失败"))?;
                    // 宿主可能把所选目录归一到 Git 根目录，重试也使用该路径。
                    *project = serde_json::from_value(receipt).context(t(
                        "Host did not return project directory",
                        "宿主未返回项目目录",
                    ))?;
                    *add = false;
                }
                let action = Work::Create {
                    project: project.path.clone(),
                    name,
                    new_worktree: false,
                    worktree: None,
                };
                let id = workspace_command(action)
                    .and_then(|receipt| {
                        receipt["id"]
                            .as_str()
                            .filter(|id| !id.is_empty())
                            .map(str::to_owned)
                            .context(t(
                                "Host did not return new workspace ID",
                                "宿主未返回新工作区 ID",
                            ))
                    })
                    .with_context(|| {
                        if just_added {
                            t(
                                "Project added, but failed to create workspace",
                                "项目已添加，创建工作区失败",
                            )
                        } else {
                            t("Failed to create workspace", "创建工作区失败")
                        }
                    })?;
                let warning = workspace_command(Work::Select { id: id.clone() })
                    .and_then(|receipt| {
                        ensure!(
                            receipt["applied"] == true,
                            "{}",
                            t("Host did not confirm selection", "宿主未确认选择")
                        );
                        Ok(())
                    })
                    .err()
                    .map(|error| {
                        tf!(
                            "Workspace created, but host failed to select it: {error:#}",
                            "工作区已创建，宿主选择失败：{error:#}"
                        )
                    });
                Ok(WorkspaceUpdate::Created { id, warning })
            }
            Self::Rename { id, .. } => {
                let action = Work::Edit {
                    id: id.clone(),
                    name: Some(name),
                    new_worktree: false,
                    worktree: None,
                    project_dir: false,
                };
                let receipt = workspace_command(action)
                    .context(t("Failed to rename workspace", "重命名工作区失败"))?;
                ensure!(
                    receipt["applied"] == true,
                    "{}",
                    t("Host did not confirm rename", "宿主未确认重命名")
                );
                Ok(WorkspaceUpdate::Renamed)
            }
        }
    }
}

impl ConnectedWorkspace {
    pub(super) fn workspace_management_items(
        &self,
        mut menu: PopupMenu,
        weak: WeakEntity<Self>,
        cx: &App,
    ) -> PopupMenu {
        if !self.can_write() {
            return menu;
        }
        if self.has_host_navigation() || !self.catalog.workspaces.is_empty() {
            menu = menu.separator();
        }
        let generation = self.host_generation;
        let busy = self.loading || self.chat_busy(cx);
        if self.client.cloud_device().is_none() {
            let add = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(t(
                    "Add Project & Create Workspace…",
                    "添加项目并新建工作区…",
                ))
                .icon(Asset::FolderPlus)
                .disabled(busy)
                .on_click(move |_, window, cx| {
                    let _ = add.update(cx, |workspace, cx| {
                        if workspace.host_generation == generation {
                            workspace.choose_project_folder(window, cx);
                        }
                    });
                }),
            );
        }
        let create = weak.clone();
        menu.item(
            PopupMenuItem::new(t(
                "New Workspace in Existing Project…",
                "在已有项目新建工作区…",
            ))
            .icon(Asset::Plus)
            .disabled(busy)
            .on_click(move |_, window, cx| {
                let _ = create.update(cx, |workspace, cx| {
                    if workspace.host_generation == generation {
                        workspace.load_projects(window, cx);
                    }
                });
            }),
        )
        .when(self.workspace_for_rename().is_some(), |menu| {
            menu.item(
                PopupMenuItem::new(t("Rename Current Workspace…", "重命名当前工作区…"))
                    .icon(Asset::Pencil)
                    .disabled(busy)
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |_, cx| {
                            cx.defer_in(window, move |workspace, window, cx| {
                                if workspace.host_generation == generation {
                                    workspace.rename_workspace(window, cx);
                                }
                            });
                        });
                    }),
            )
        })
    }

    fn workspace_for_rename(&self) -> Option<&WorkArea> {
        self.catalog
            .workspaces
            .iter()
            .find(|area| !area.scratch && self.workspace_id.as_ref() == Some(&area.id))
    }

    fn can_open_workspace_form(&self, cx: &App) -> bool {
        self.can_write() && !self.loading && !self.chat_busy(cx)
    }

    fn choose_project_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_open_workspace_form(cx) {
            return;
        }
        self.set_loading(true, window, cx);
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("Choose project folder", "选择项目目录").into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.set_loading(false, window, cx);
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            let name = path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                                .into_owned();
                            let project = ProjectItem { name, path };
                            workspace.open_workspace_form(
                                WorkspaceTarget::Create { project, add: true },
                                Vec::new(),
                                window,
                                cx,
                            );
                        }
                    }
                    Ok(Err(error)) => {
                        workspace.error = Some(tf!(
                            "Failed to choose project folder: {error:#}",
                            "选择项目目录失败：{error:#}"
                        ))
                    }
                    Ok(Ok(None)) | Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn load_projects(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_open_workspace_form(cx) {
            return;
        }
        self.set_loading(true, window, cx);
        let client = self.client.clone();
        let task = cx.background_executor().spawn(async move {
            let action = cli::Project::List;
            let value = client.call_connected(cli::Command::Project { action })?;
            Ok::<Vec<ProjectItem>, anyhow::Error>(serde_json::from_value(value)?)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.set_loading(false, window, cx);
                match result {
                    Ok(projects) => {
                        let current = workspace
                            .catalog
                            .workspaces
                            .iter()
                            .find(|area| workspace.workspace_id.as_ref() == Some(&area.id));
                        if let Some(project) = projects
                            .iter()
                            .find(|project| {
                                current.is_some_and(|area| area.project == project.path)
                            })
                            .or(projects.first())
                            .cloned()
                        {
                            workspace.open_workspace_form(
                                WorkspaceTarget::Create {
                                    project,
                                    add: false,
                                },
                                projects,
                                window,
                                cx,
                            );
                        } else {
                            let message = if let Some(device) = workspace.client.cloud_device() {
                                tf!(
                                    "Add a project on {device} first.",
                                    "请先在设备「{device}」上添加项目",
                                )
                            } else {
                                t(
                                    "No projects yet. Choose a folder to add a project first.",
                                    "暂无项目，请先选择目录添加项目",
                                )
                                .to_owned()
                            };
                            workspace.error = Some(message);
                        }
                    }
                    Err(error) => {
                        workspace.error = Some(tf!(
                            "Failed to load projects: {error:#}",
                            "读取项目失败：{error:#}"
                        ))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn rename_workspace(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_open_workspace_form(cx) {
            return;
        }
        if let Some(area) = self.workspace_for_rename() {
            self.open_workspace_form(
                WorkspaceTarget::Rename {
                    id: area.id.clone(),
                    name: area.name.clone(),
                },
                Vec::new(),
                window,
                cx,
            );
        }
    }

    fn open_workspace_form(
        &mut self,
        target: WorkspaceTarget,
        projects: Vec<ProjectItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_write() {
            return;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("Enter workspace name", "输入工作区名称"))
        });
        if let WorkspaceTarget::Rename { name, .. } = &target {
            input.update(cx, |input, cx| {
                input.set_value(name.as_str(), window, cx);
                input.select_all(window, cx);
            });
        }
        cx.subscribe_in(&input, window, |workspace, input, event, window, cx| {
            if workspace
                .workspace_form
                .as_ref()
                .is_none_or(|form| &form.input != input)
            {
                return;
            }
            match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter {
                    shift: false,
                    secondary: false,
                } => workspace.submit_workspace_form(window, cx),
                _ => {}
            }
        })
        .detach();
        let previous_focus = window.focused(cx);
        input.focus_handle(cx).focus(window, cx);
        self.workspace_form = Some(WorkspaceForm {
            target,
            projects,
            input,
            previous_focus,
            error: None,
        });
        self.set_loading(false, window, cx);
    }

    fn close_workspace_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        if let Some(form) = self.workspace_form.take() {
            self.set_loading(false, window, cx);
            if let Some(focus) = form.previous_focus {
                focus.focus(window, cx);
            }
        }
    }

    fn submit_workspace_form(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.can_write() || self.loading {
            return;
        }
        let Some(form) = &mut self.workspace_form else {
            return;
        };
        let name = form.input.read(cx).value();
        let name = name.trim();
        if !form.target.accepts_name(name) {
            return;
        }
        let name = name.to_owned();
        let mut target = form.target.clone();
        form.error = None;
        self.set_loading(true, window, cx);
        let client = self.client.clone();
        let task = cx.background_executor().spawn(async move {
            let result = target.submit(&client, name);
            (target, result)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (target, result) = task.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.set_loading(false, window, cx);
                match result {
                    Ok(update) => {
                        workspace.close_workspace_form(window, cx);
                        if let WorkspaceUpdate::Created { id, warning } = update {
                            workspace.workspace_to_select = Some(id);
                            workspace.warning = warning;
                        }
                        workspace.refresh(window, cx);
                    }
                    Err(error) => {
                        if let Some(form) = &mut workspace.workspace_form {
                            form.error = Some(format!("{error:#}"));
                            form.target = target;
                            form.input.focus_handle(cx).focus(window, cx);
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn workspace_dialog(
        &self,
        form: &WorkspaceForm,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let title = form.target.title();
        let label = match &form.target {
            WorkspaceTarget::Create { .. } => t("Create Workspace", "创建工作区"),
            WorkspaceTarget::Rename { .. } => t("Save Changes", "保存修改"),
        };
        let name = form.input.read(cx).value();
        let can_submit = self.can_write() && !self.loading && form.target.accepts_name(name.trim());
        div()
            .id("connected-workspace-backdrop")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(if cx.theme().is_dark() {
                0x050712c8
            } else {
                0x10182b72
            }))
            .occlude()
            .child(
                col()
                    .id("connected-workspace-dialog")
                    .role(Role::Dialog)
                    .aria_label(title)
                    .w_full()
                    .max_w(px(440.))
                    .p_5()
                    .gap_4()
                    .rounded(px(16.))
                    .bg(cx.theme().popover)
                    .border_1()
                    .border_color(surfaces.edge)
                    .shadow(Surfaces::pane_shadow(cx))
                    .on_key_down(cx.listener(|workspace, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            workspace.close_workspace_form(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .child(heading(title))
                    .when_some(form.error.as_ref(), |d, error| {
                        d.child(error_message("workspace-form-error", error, cx))
                    })
                    .when_some(self.project_field(form, surfaces, cx), |d, field| {
                        d.child(field)
                    })
                    .child(
                        col()
                            .gap_1p5()
                            .child(hint(t("Workspace name", "工作区名称"), cx))
                            .child(
                                Input::new(&form.input)
                                    .h(px(ACTION_HEIGHT))
                                    .aria_label(t("Workspace name", "工作区名称"))
                                    .disabled(self.loading || !self.can_write()),
                            ),
                    )
                    .child(
                        row()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("cancel-workspace-form")
                                    .label(t("Cancel", "取消"))
                                    .disabled(self.loading)
                                    .on_click(cx.listener(|workspace, _, window, cx| {
                                        workspace.close_workspace_form(window, cx);
                                    })),
                            )
                            .when(self.can_write(), |d| {
                                d.child(
                                    Button::new("submit-workspace-form")
                                        .primary()
                                        .label(label)
                                        .loading(self.loading)
                                        .disabled(!can_submit)
                                        .on_click(cx.listener(|workspace, _, window, cx| {
                                            workspace.submit_workspace_form(window, cx)
                                        })),
                                )
                            }),
                    ),
            )
    }

    fn project_field(
        &self,
        form: &WorkspaceForm,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let WorkspaceTarget::Create { project, .. } = &form.target else {
            return None;
        };
        let path = project.path.display().to_string();
        let Some(projects) = (form.projects.len() > 1).then(|| form.projects.clone()) else {
            return Some(
                readonly_form_field(
                    "workspace-project",
                    t("Project directory", "项目目录"),
                    path,
                    Asset::Folder,
                    surfaces,
                    cx,
                )
                .into_any_element(),
            );
        };
        let selected = project.path.clone();
        let form_id = form.input.entity_id();
        let weak = cx.weak_entity();
        Some(
            col()
                .gap_1p5()
                .child(hint(t("Project", "所属项目"), cx))
                .child(
                    Button::new("workspace-project")
                        .outline()
                        .h(px(ACTION_HEIGHT))
                        .dropdown_caret(true)
                        .child(div().min_w_0().truncate().child(project.name.clone()))
                        .tooltip(path)
                        .accessibility_label(tf!(
                            "Choose project · {}",
                            "选择项目 · {}",
                            project.name
                        ))
                        .disabled(self.loading || !self.can_write())
                        .dropdown_menu_with_anchor(Anchor::TopLeft, move |mut menu, _, _| {
                            menu = menu.scrollable(true).max_h(px(280.)).max_w(px(440.));
                            for project in projects.iter().cloned() {
                                let weak = weak.clone();
                                let label =
                                    format!("{} · {}", project.name, project.path.display());
                                menu = menu.item(
                                    PopupMenuItem::new(label)
                                        .checked(project.path == selected)
                                        .on_click(move |_, _, cx| {
                                            let _ = weak.update(cx, |workspace, cx| {
                                                if !workspace.loading
                                                    && let Some(form) =
                                                        &mut workspace.workspace_form
                                                    && form.input.entity_id() == form_id
                                                    && let WorkspaceTarget::Create {
                                                        project: selected,
                                                        ..
                                                    } = &mut form.target
                                                {
                                                    selected.clone_from(&project);
                                                    form.error = None;
                                                    cx.notify();
                                                }
                                            });
                                        }),
                                );
                            }
                            menu
                        }),
                )
                .into_any_element(),
        )
    }
}
