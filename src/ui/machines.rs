//! One window owns the local engine and shows one machine's workbench at a time.
use super::*;
use gpui::assets::IconName as Asset;
use session_view::Connection;
use yi_engine::cli::{Client, cloud};

impl Workspace {
    /// --connect always attaches to an existing engine, even for the local computer.
    pub(crate) fn connected(
        dir: PathBuf,
        client: Client,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let local = Connection::new(Client::local(dir.clone()), None);
        let mut root = Self::build(dir, Some(local), window, cx);
        root.activate_machine(client, session, window, cx);
        root
    }

    pub(super) fn machine_owner(&self) -> Option<WeakEntity<Self>> {
        self.connection.as_ref()?.owner.clone()
    }

    fn machine_id(&self) -> Option<&str> {
        self.connection.as_ref()?.client.cloud_id()
    }

    pub(super) fn refresh_machines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.load_machines();
        let Ok(hosts) = self.machine_hosts() else {
            return;
        };
        let saved: HashSet<_> = hosts.iter().map(|host| host.id.clone()).collect();
        self.inactive_machines.retain(|id, _| saved.contains(id));
        if let Some(active) = &self.active_machine {
            if active
                .read(cx)
                .machine_id()
                .is_some_and(|id| !saved.contains(id))
            {
                self.deactivate_machine(window, cx);
                self.show_local_machine(None, window, cx);
                self.push_notice(
                    notices::NoticeLevel::Warning,
                    t(
                        "Pairing removed. Switched to this computer.",
                        "已移除配对，已切回本机。",
                    ),
                    cx,
                );
            } else {
                active.update(cx, |machine, cx| {
                    machine.load_machines();
                    machine.sync_preferences(&self.settings, window, cx);
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    fn sync_preferences(
        &mut self,
        settings: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.settings.appearance = settings.appearance.clone();
        if self.settings.general.send_key != settings.general.send_key {
            self.chats
                .set_send_key(settings.general.send_key, window, cx);
        }
        self.settings.general = settings.general;
        self.settings.chat_defaults = settings.chat_defaults.clone();
    }

    pub(super) fn machine_switcher(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let local = t("This computer", "本机");
        let hosts = self.machine_hosts().ok().unwrap_or_default();
        let current = self.machine_id();
        if current.is_none() && hosts.is_empty() {
            return None;
        }
        let mut options = vec![(None, local.to_string())];
        for host in hosts.iter().filter(|h| h.role == cloud::Role::Owner) {
            let label = if host.name == local
                || hosts
                    .iter()
                    .any(|other| other.id != host.id && other.name == host.name)
            {
                format!("{} · {}", host.name, short(&host.id, 8))
            } else {
                host.name.clone()
            };
            options.push((Some(host.id.clone()), label));
        }
        let name = options
            .iter()
            .find(|(id, _)| id.as_deref() == current)
            .map(|(_, name)| name.as_str())
            .or_else(|| self.connection.as_ref()?.client.cloud_device())?;
        let label = tf!("Switch computer · {name}", "切换机器 · {name}");
        let owner = self.machine_owner().unwrap_or_else(|| cx.weak_entity());
        let selected = current.map(str::to_owned);
        let status = self.connection.as_ref().and_then(Connection::status);
        let trigger = Button::new("switch-machine")
            .ghost()
            .small()
            .icon(Asset::Monitor)
            .accessibility_label(label)
            .child(div().max_w(px(112.)).truncate().child(name.to_owned()))
            .when_some(status, |b, status| {
                b.tooltip(status.to_owned()).child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(Surfaces::new(cx).warning),
                )
            })
            .dropdown_caret(true)
            .disabled(self.connection_busy(cx));
        Some(
            trigger
                .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(360.));
                    for (id, name) in &options {
                        let owner = owner.clone();
                        let target = id.clone();
                        menu = menu.item(
                            PopupMenuItem::new(name.clone())
                                .checked(id == &selected)
                                .on_click(move |_, window, cx| {
                                    let _ = owner.update(cx, |root, cx| {
                                        root.switch_machine(target.clone(), window, cx)
                                    });
                                }),
                        );
                    }
                    let owner = owner.clone();
                    menu.separator().item(
                        PopupMenuItem::new(t("Multi-device sync", "多机同步"))
                            .icon(Asset::Settings)
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |s, cx| s.open_sync_settings(window, cx));
                            }),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn switch_machine(
        &mut self,
        target: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .active_machine
            .as_ref()
            .is_some_and(|machine| machine.read(cx).connection_busy(cx))
            || self.connection_busy(cx)
        {
            return;
        }
        if self.settings.open {
            self.close_settings(window, cx);
        }
        if self
            .active_machine
            .as_ref()
            .and_then(|m| m.read(cx).machine_id())
            == target.as_deref()
        {
            return;
        }
        let client = match target {
            None => Client::local(self.ui_state_dir.clone()),
            Some(id) => match Client::cloud(id) {
                Ok(client) => client,
                Err(error) => {
                    self.push_notice(notices::NoticeLevel::Error, format!("{error:#}"), cx);
                    return;
                }
            },
        };
        self.activate_machine(client, None, window, cx);
    }

    fn deactivate_machine(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<Self>> {
        let active = self.active_machine.take()?;
        active.update(cx, |s, cx| s.pause_connection(window, cx));
        Some(active)
    }

    fn activate_machine(
        &mut self,
        client: Client,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        gpui::base::TextSelection::end(window, cx);
        self.context_menu = None;
        self.browser.hide_all_native();
        if let Some(previous) = self.deactivate_machine(window, cx) {
            if let Some(id) = previous.read(cx).machine_id().map(str::to_owned) {
                self.inactive_machines.insert(id, previous);
            }
        } else if self.connection.is_some() {
            self.pause_connection(window, cx);
        }
        let Some(id) = client.cloud_id().map(str::to_owned) else {
            self.show_local_machine(session, window, cx);
            return;
        };
        let owner = cx.weak_entity();
        let machine = if let Some(saved) = self.inactive_machines.remove(&id) {
            saved.update(cx, |s, _| {
                s.connection.as_mut().unwrap().client = client;
                s.load_machines();
            });
            saved
        } else {
            let connection = Connection::new(client, Some(owner));
            cx.new(|cx| Self::build(self.ui_state_dir.clone(), Some(connection), window, cx))
        };
        machine.update(cx, |s, cx| {
            s.sync_preferences(&self.settings, window, cx);
            s.resume_connection(session, window, cx);
        });
        self.active_machine = Some(machine);
        cx.notify();
    }

    fn show_local_machine(
        &mut self,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.connection.is_some() {
            self.resume_connection(session, window, cx);
        } else {
            window.set_window_title(t(
                "yi-code · Local Dev Workbench",
                "yi-code · 本地开发工作台",
            ));
            self.focus.focus(window, cx);
            self.mark_visible_session_notices_read(window);
        }
        cx.notify();
    }
}
