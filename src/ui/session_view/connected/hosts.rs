use super::*;
use std::{collections::BTreeMap, path::Path};
use yi_engine::cli::cloud;

pub(super) type HostId = Option<String>;

pub(super) struct ConnectedHost {
    id: HostId,
    name: String,
    client: Client,
    catalog: Arc<Catalog>,
    selection: HostSelection,
}

#[derive(Default)]
struct HostSelection {
    workspace: Option<String>,
    session: Option<String>,
    archived: bool,
    scroll: UniformListScrollHandle,
    sessions: HashMap<String, SessionLists>,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ProjectKey<'a> {
    Git(&'a str),
    HostPath(Option<&'a str>, &'a Path),
    Scratch,
    Workspace(Option<&'a str>, &'a str),
}

impl WorkArea {
    fn group_key<'a>(&'a self, host_id: Option<&'a str>) -> ProjectKey<'a> {
        if self.scratch {
            return ProjectKey::Scratch;
        }
        if let Some(key) = self
            .project_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
        {
            return ProjectKey::Git(key);
        }
        if self.project.as_os_str().is_empty() {
            ProjectKey::Workspace(host_id, &self.id)
        } else {
            ProjectKey::HostPath(host_id, &self.project)
        }
    }
}

type WorkspaceRows<'a> = Vec<(&'a ConnectedHost, &'a WorkArea)>;

impl ConnectedWorkspace {
    pub(super) fn has_current_host(&self) -> bool {
        self.hosts.iter().any(|host| host.id == self.host_id)
    }

    pub(super) fn read_hosts(&mut self) {
        if self.hosts.is_empty() {
            self.hosts.push(ConnectedHost {
                id: None,
                name: t("This computer", "本机").into(),
                client: Client::local(self.dir.clone()),
                catalog: Arc::default(),
                selection: HostSelection::default(),
            });
        }
        let Ok(paired) = cloud::hosts(&self.dir) else {
            return;
        };
        let mut paired: Vec<_> = paired
            .into_iter()
            .filter(|host| matches!(host.role, cloud::Role::Owner))
            .collect();
        paired.sort_by(|left, right| left.name.cmp(&right.name).then(left.id.cmp(&right.id)));
        let mut previous = std::mem::take(&mut self.hosts);
        self.hosts.push(previous.remove(0));
        for host in paired {
            if self
                .hosts
                .iter()
                .any(|entry| entry.id.as_ref() == Some(&host.id))
            {
                continue;
            }
            let old = previous
                .iter()
                .position(|entry| entry.id.as_ref() == Some(&host.id));
            if let Some(index) = old {
                let mut entry = previous.swap_remove(index);
                entry.name = host.name;
                self.hosts.push(entry);
            } else {
                let client = if self.host_id.as_ref() == Some(&host.id) {
                    self.client.clone()
                } else {
                    let Ok(client) = Client::cloud(host.id.clone()) else {
                        continue;
                    };
                    client
                };
                let catalog = if self.host_id.as_ref() == Some(&host.id) {
                    self.catalog.clone()
                } else {
                    Self::cached_catalog(&client).unwrap_or_default()
                };
                self.hosts.push(ConnectedHost {
                    id: Some(host.id),
                    name: host.name,
                    client,
                    catalog,
                    selection: HostSelection::default(),
                });
            }
        }
        self.catalog_tasks
            .retain(|id, _| self.hosts.iter().any(|host| &host.id == id));
    }

    pub(super) fn has_host_navigation(&self) -> bool {
        self.host_id.is_some() || self.hosts.len() > 1
    }

    pub(super) fn load_host_catalogs(&mut self, window: &Window, cx: &Context<Self>) {
        if !self.has_host_navigation() {
            return;
        }
        for host in &self.hosts {
            if host.id == self.host_id || self.catalog_tasks.contains_key(&host.id) {
                continue;
            }
            let id = host.id.clone();
            let client = host.client.clone();
            let query = cx
                .background_executor()
                .spawn(async move { Self::load_catalog(&client) });
            self.catalog_tasks.insert(
                host.id.clone(),
                cx.spawn_in(window, async move |this, cx| {
                    let result = query.await;
                    let _ = this.update(cx, |workspace, cx| {
                        workspace.catalog_tasks.remove(&id);
                        if workspace.host_id != id
                            && let Ok(catalog) = result
                            && let Some(entry) =
                                workspace.hosts.iter_mut().find(|entry| entry.id == id)
                        {
                            entry.catalog = catalog;
                            cx.notify();
                        }
                    });
                }),
            );
        }
    }

    fn switch_host(
        &mut self,
        host_id: &HostId,
        workspace_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.loading || self.chat_busy(cx) {
            return;
        }
        if &self.host_id == host_id {
            if let Some(id) = workspace_id {
                self.switch_workspace(id, window, cx);
            }
            return;
        }
        let Some(index) = self.hosts.iter().position(|host| &host.id == host_id) else {
            return;
        };
        if let Some(id) = workspace_id
            && !self.hosts[index]
                .catalog
                .workspaces
                .iter()
                .any(|area| area.id == id)
        {
            return;
        }
        let session = self
            .chat
            .as_ref()
            .map(|chat| chat.read(cx).session_key().clone());
        self.select(None, window, cx);
        self.list_subscription = None;
        self.refresh_task = None;
        self.catalog_tasks.remove(host_id);
        self.host_generation += 1;

        if let Some(previous) = self.hosts.iter_mut().find(|host| host.id == self.host_id) {
            previous.catalog = self.catalog.clone();
            previous.selection = HostSelection {
                workspace: self.workspace_id.take(),
                session,
                archived: self.show_archived,
                scroll: self.scroll.clone(),
                sessions: std::mem::take(&mut self.sessions),
            };
        }
        let next = &mut self.hosts[index];
        self.host_id.clone_from(&next.id);
        self.client = next.client.clone();
        self.catalog = next.catalog.clone();
        let saved = std::mem::take(&mut next.selection);
        let same_workspace = workspace_id.is_none() || saved.workspace.as_deref() == workspace_id;
        self.workspace_id = workspace_id.map(str::to_owned).or(saved.workspace);
        self.show_archived = same_workspace && saved.archived;
        self.scroll = if same_workspace {
            saved.scroll
        } else {
            UniformListScrollHandle::default()
        };
        self.sessions = saved.sessions;
        self.workspace_to_select = None;
        self.list_live = false;
        self.data_live = false;
        self.archived_live = false;
        self.watch_error = None;
        self.refresh_error = None;
        self.error = None;
        self.warning = None;
        self.refresh_pending = true;
        window.set_window_title(&main_chat_title(&self.client));

        if let Some(id) = saved.session.filter(|_| same_workspace) {
            self.select(Some(id), window, cx);
        }
        self.show_cached_sessions(window, cx);
        if self.chat.is_none() && !self.current_sessions(false).is_empty() {
            self.select_first(window, cx);
        }
        self.watch_list(window, cx);
        self.refresh_if_ready(window, cx);
        cx.notify();
    }

    fn host_label(&self, host: &ConnectedHost) -> String {
        if self
            .hosts
            .iter()
            .any(|other| other.id != host.id && other.name == host.name)
            && let Some(id) = &host.id
        {
            format!("{} · {}", host.name, id.chars().take(8).collect::<String>())
        } else {
            host.name.clone()
        }
    }

    fn workspace_groups(&self) -> Vec<(&str, WorkspaceRows<'_>)> {
        let mut groups: BTreeMap<_, WorkspaceRows<'_>> = BTreeMap::new();
        for host in &self.hosts {
            let catalog = if host.id == self.host_id {
                &self.catalog
            } else {
                &host.catalog
            };
            for area in &catalog.workspaces {
                groups
                    .entry(area.group_key(host.id.as_deref()))
                    .or_default()
                    .push((host, area));
            }
        }
        let mut groups: Vec<_> = groups
            .into_values()
            .map(|rows| {
                let area = rows[0].1;
                let label = if area.scratch {
                    t("Chat", "对话")
                } else {
                    area.project_name.as_str()
                };
                (label, rows)
            })
            .collect();
        groups.sort_by_key(|(label, _)| *label);
        groups
    }

    pub(super) fn host_menu_items(
        &self,
        mut menu: PopupMenu,
        weak: &WeakEntity<Self>,
    ) -> PopupMenu {
        menu = menu.label(t("Hosts", "主机"));
        for host in &self.hosts {
            let id = host.id.clone();
            let weak = weak.clone();
            menu = menu.item(
                PopupMenuItem::new(self.host_label(host))
                    .checked(id == self.host_id)
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |view, cx| view.switch_host(&id, None, window, cx));
                    }),
            );
        }
        for (label, areas) in self.workspace_groups() {
            menu = menu.separator().label(label.to_owned());
            for (host, area) in areas {
                let id = host.id.clone();
                let workspace = area.id.clone();
                let weak = weak.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("{} · {}", area.name, self.host_label(host)))
                        .checked(
                            id == self.host_id && Some(&workspace) == self.workspace_id.as_ref(),
                        )
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| {
                                view.switch_host(&id, Some(&workspace), window, cx);
                            });
                        }),
                );
            }
        }
        menu
    }

    pub(super) fn host_navigation(
        &self,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let busy = self.loading || self.chat_busy(cx);
        let mut content = col()
            .id("connected-host-navigation")
            .px_3()
            .pb_2()
            .gap_1()
            .child(
                div()
                    .flex_shrink_0()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .child(t("Hosts", "主机")),
            );
        for host in &self.hosts {
            let id = host.id.clone();
            let selected = id == self.host_id;
            let label = self.host_label(host);
            content = content.child(
                Button::new(SharedString::from(format!("connected-host-{id:?}")))
                    .small()
                    .ghost()
                    .w_full()
                    .selected(selected)
                    .disabled(busy)
                    .accessibility_label(label.clone())
                    .tooltip(label.clone())
                    .icon(Asset::Monitor)
                    .child(div().flex_1().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.switch_host(&id, None, window, cx);
                    })),
            );
        }
        for (label, areas) in self.workspace_groups() {
            content = content.child(
                div()
                    .mt_1()
                    .flex_shrink_0()
                    .text_xs()
                    .truncate()
                    .text_color(surfaces.sub)
                    .child(label.to_owned()),
            );
            for (host, area) in areas {
                let id = host.id.clone();
                let workspace = area.id.clone();
                let selected = id == self.host_id && Some(&workspace) == self.workspace_id.as_ref();
                let host_label = self.host_label(host);
                let label = format!("{} · {host_label}", area.name);
                content = content.child(
                    Button::new(SharedString::from(format!(
                        "connected-workspace-{id:?}-{workspace:?}"
                    )))
                    .small()
                    .ghost()
                    .w_full()
                    .selected(selected)
                    .disabled(busy)
                    .accessibility_label(label.clone())
                    .tooltip(if area.project.as_os_str().is_empty() || area.scratch {
                        label.clone()
                    } else {
                        format!("{label}\n{}", area.project.display())
                    })
                    .child(div().flex_1().min_w_0().truncate().child(area.name.clone()))
                    .child(
                        div()
                            .max_w(px(104.))
                            .text_xs()
                            .text_color(surfaces.sub)
                            .truncate()
                            .child(host_label),
                    )
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.switch_host(&id, Some(&workspace), window, cx);
                    })),
                );
            }
        }
        VerticalScroll::new(content)
            .scrollbar()
            .max_h(px(324.))
            .mb_2()
    }
}

#[cfg(test)]
mod tests {
    use super::WorkArea;
    use std::path::PathBuf;

    fn workspace(path: &str, key: Option<&str>) -> WorkArea {
        WorkArea {
            id: "main".into(),
            name: "main".into(),
            project: PathBuf::from(path),
            project_name: "same-name".into(),
            project_key: key.map(str::to_owned),
            scratch: false,
        }
    }

    #[test]
    fn only_a_shared_host_project_key_merges_across_hosts() {
        let first = workspace("/dev/one", Some("example.org/team/repo"));
        let second = workspace("/data/two", Some("example.org/team/repo"));
        let unrelated = workspace("/dev/one", Some("example.org/other/repo"));
        assert_eq!(first.group_key(Some("a")), second.group_key(Some("b")));
        assert_ne!(first.group_key(Some("a")), unrelated.group_key(Some("a")));

        let path_only = workspace("/dev/one", None);
        let same_path = workspace("/dev/one", Some(" "));
        let other_path = workspace("/dev/other", None);
        assert_eq!(
            path_only.group_key(Some("a")),
            same_path.group_key(Some("a"))
        );
        assert_ne!(
            path_only.group_key(Some("a")),
            same_path.group_key(Some("b"))
        );
        assert_ne!(
            path_only.group_key(Some("a")),
            other_path.group_key(Some("a"))
        );
    }
}
