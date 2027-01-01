use super::*;
use qrcode::QrCode;
use std::time::Instant;
use yi_engine::cli::cloud::{self, Host, Peer, Relay, Role as Access, Share};

struct Invitation {
    link: String,
    issued: Instant,
    qr: Option<Arc<RenderImage>>,
}

impl Invitation {
    fn new(share: &Share, role: Access, workspace: Option<String>) -> Result<Self> {
        let issued = Instant::now();
        let link = share.invite(role, workspace)?;
        let qr = if role == Access::Owner {
            None
        } else {
            let code = QrCode::new(link.as_bytes()).inspect_err(|_| {
                let _ = share.cancel_invite(&link);
            })?;
            let image = code
                .render::<image::Rgba<u8>>()
                .min_dimensions(480, 480)
                .build();
            Some(Arc::new(RenderImage::new([image::Frame::new(image)])))
        };
        Ok(Self { link, issued, qr })
    }
}

pub(super) struct SyncState {
    device: Entity<InputState>,
    share: Option<Share>,
    invite: Option<Invitation>,
    role: Access,
    workspace: Option<String>,
    peers: Result<Vec<Peer>>,
    hosts: Result<Vec<Host>>,
    pairing: bool,
    advanced: bool,
    saved_url: Option<String>,
    url: Entity<InputState>,
    token: Entity<InputState>,
    error: Option<String>,
}

impl SyncState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let device =
            cx.new(|cx| InputState::new(window, cx).placeholder(t("Office PC", "办公室电脑")));
        let url = cx.new(|cx| InputState::new(window, cx).placeholder(cloud::DEFAULT_RELAY));
        let token = cx.new(|cx| InputState::new(window, cx).masked(true));
        for field in [&device, &url, &token] {
            cx.subscribe(field, |s, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    s.settings.sync.error = None;
                    cx.notify();
                }
            })
            .detach();
        }
        Self {
            device,
            share: None,
            invite: None,
            role: Access::Operator,
            workspace: None,
            peers: Ok(Vec::new()),
            hosts: Ok(Vec::new()),
            pairing: false,
            advanced: false,
            saved_url: None,
            url,
            token,
            error: None,
        }
    }

    fn reset_relay(
        &mut self,
        relay: Option<&Relay>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        self.saved_url = relay.map(|r| r.url().to_owned());
        let url = self.saved_url.as_deref().unwrap_or(cloud::DEFAULT_RELAY);
        self.url
            .update(cx, |input, cx| input.set_value(url.to_owned(), window, cx));
        self.token
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.advanced = false;
        self.error = None;
    }

    fn clear_invite(&mut self, window: &mut Window) {
        if let Some(qr) = self.invite.take().and_then(|i| i.qr) {
            let _ = window.drop_image(qr);
        }
    }

    fn cancel_invite(&mut self, window: &mut Window) -> Result<()> {
        if let (Some(share), Some(invite)) = (&self.share, &self.invite) {
            share.cancel_invite(&invite.link)?;
        }
        self.clear_invite(window);
        Ok(())
    }

    fn refresh(&mut self, dir: &Path, window: &mut Window) {
        if let Some(invite) = &self.invite
            && !self
                .share
                .as_ref()
                .is_some_and(|share| share.invite_active(&invite.link))
        {
            self.clear_invite(window);
        }
        self.reload_devices(dir);
    }

    fn reload_devices(&mut self, dir: &Path) {
        self.hosts = cloud::hosts(dir);
        self.peers = cloud::devices(dir);
    }

    fn invite_scope(&self) -> Option<&str> {
        match self.role {
            Access::Owner => None,
            Access::Operator | Access::Viewer => self.workspace.as_deref(),
        }
    }
}

fn access_label(role: Access) -> &'static str {
    match role {
        Access::Owner => t("Computer · Full control", "电脑 · 完全控制"),
        Access::Operator => t("Phone · Operate", "手机 · 操作"),
        Access::Viewer => t("Phone · View only", "手机 · 只读"),
    }
}

fn card(cx: &App) -> Div {
    col()
        .px_4()
        .py_3()
        .gap_2()
        .text_sm()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(Surfaces::new(cx).card)
}

impl Workspace {
    pub(in crate::ui) fn load_machines(&mut self) {
        self.settings.sync.hosts = cloud::hosts(&self.ui_state_dir);
    }

    pub(in crate::ui) fn machine_hosts(&self) -> Result<&[Host], &anyhow::Error> {
        self.settings.sync.hosts.as_deref()
    }

    pub(super) fn reload_sync_relay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sync = &mut self.settings.sync;
        sync.refresh(&self.ui_state_dir, window);
        if sync.share.is_none() {
            if sync.device.read(cx).text().len() == 0
                && let Ok(Some(name)) = cloud::local_name(&self.ui_state_dir)
            {
                sync.device
                    .update(cx, |field, cx| field.set_value(name, window, cx));
            }
            let relay = Relay::load(&self.ui_state_dir);
            sync.reset_relay(relay.as_ref().ok().and_then(Option::as_ref), window, cx);
            if let Err(error) = relay {
                sync.advanced = true;
                sync.error = Some(error.to_string());
            }
        }
        cx.notify();
    }

    fn save_sync_relay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sync = &mut self.settings.sync;
        if sync.share.is_some() {
            return;
        }
        let url = sync.url.read(cx).value();
        let token = sync.token.read(cx).value();
        match Relay::save(&self.ui_state_dir, url.trim(), token.trim()) {
            Ok(relay) => {
                sync.reset_relay(Some(&relay), window, cx);
                self.push_notice(
                    notices::NoticeLevel::Success,
                    t("Relay saved", "中继已保存"),
                    cx,
                );
            }
            Err(error) => sync.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn share_workbench(&mut self, cx: &mut Context<Self>) {
        let sync = &mut self.settings.sync;
        if sync.share.is_some() {
            return;
        }
        let start = || {
            let dir = self
                .cli_dir
                .clone()
                .context(t("Local engine is not ready", "本机引擎尚未就绪"))?;
            let relay = Relay::load(&dir)?.context(t(
                "Set the relay admin token before sharing for the first time.",
                "首次共享本机前，请填写中继管理令牌。",
            ))?;
            anyhow::ensure!(
                Some(relay.url()) == sync.saved_url.as_deref()
                    && sync.url.read(cx).value().as_str() == relay.url()
                    && sync.token.read(cx).text().len() == 0,
                t(
                    "Check and save the relay settings first.",
                    "请先核对并保存中继设置。"
                )
            );
            Share::start(dir, sync.device.read(cx).value().trim().to_owned())
        };
        match start() {
            Ok(share) => {
                sync.share = Some(share);
                sync.advanced = false;
                sync.error = None;
            }
            Err(error) => {
                sync.advanced |= sync.saved_url.is_none();
                sync.error = Some(format!("{error:#}"));
            }
        }
        cx.notify();
    }

    fn invite_device(&mut self, cx: &mut Context<Self>) {
        let sync = &mut self.settings.sync;
        let Some(share) = &sync.share else { return };
        let scope = sync.invite_scope().map(str::to_owned);
        if sync.invite.is_some() || !share.online() {
            return;
        }
        match Invitation::new(share, sync.role, scope) {
            Ok(invite) => {
                sync.invite = Some(invite);
                sync.error = None;
            }
            Err(error) => sync.error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn copy_invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sync = &mut self.settings.sync;
        sync.refresh(&self.ui_state_dir, window);
        if let Some(invite) = &sync.invite {
            cx.write_to_clipboard(ClipboardItem::new_string(invite.link.clone()));
            self.push_notice(
                notices::NoticeLevel::Success,
                t("Pairing link copied", "配对链接已复制"),
                cx,
            );
        } else {
            self.push_notice(
                notices::NoticeLevel::Warning,
                t("Invitation expired or used", "邀请已过期或已使用"),
                cx,
            );
        }
        cx.notify();
    }

    fn pair_host(&mut self, window: &Window, cx: &mut Context<Self>) {
        let sync = &mut self.settings.sync;
        if sync.pairing {
            return;
        }
        let Some(link) = cx.read_from_clipboard().and_then(|c| c.text()) else {
            self.push_notice(
                notices::NoticeLevel::Warning,
                t("Copy a pairing link first", "请先复制配对链接"),
                cx,
            );
            return;
        };
        let dir = self.ui_state_dir.clone();
        let name = sync.device.read(cx).value().trim().to_owned();
        sync.pairing = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { cloud::pair(&dir, link.trim(), &name) })
                .await;
            let _ = this.update_in(cx, |s, window, cx| {
                s.settings.sync.pairing = false;
                match result {
                    Ok(host) => {
                        s.sync_device_result(Ok(()), cx);
                        if s.settings.open && s.settings.page == Page::Sync {
                            s.switch_machine(Some(host.id), window, cx);
                        }
                    }
                    Err(error) => s.sync_device_result(Err(error), cx),
                }
            });
        })
        .detach();
    }

    fn sync_device_result(&mut self, result: Result<()>, cx: &mut Context<Self>) {
        self.settings.sync.reload_devices(&self.ui_state_dir);
        if let Err(error) = result {
            self.push_notice(notices::NoticeLevel::Error, format!("{error:#}"), cx);
        }
        cx.notify();
    }

    fn confirm_remove_device(
        &self,
        id: String,
        name: &str,
        host: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = format!("{name} · {}", short(&id, 8));
        let (title, action) = if host {
            (
                tf!(
                    "Remove saved host “{name}”?",
                    "移除已保存的主机「{name}」？"
                ),
                t("Remove", "移除"),
            )
        } else {
            (
                tf!("Revoke access for “{name}”?", "撤销「{name}」的访问权限？"),
                t("Revoke access", "撤销授权"),
            )
        };
        let answer = window.prompt(
            PromptLevel::Warning,
            &title,
            Some(t("Pair again to reconnect.", "再次连接需要重新配对。")),
            &[action, t("Cancel", "取消")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                let _ = this.update_in(cx, |s, window, cx| {
                    let result = if host {
                        cloud::forget(&s.ui_state_dir, &id)
                    } else {
                        cloud::revoke(&s.ui_state_dir, &id)
                    };
                    s.sync_device_result(result, cx);
                    if host {
                        s.refresh_machines(window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn sync_scope_label(&self, scope: Option<&str>) -> String {
        let Some(id) = scope else {
            return t("All workspaces", "全部工作区").into();
        };
        match self
            .view
            .library
            .workspaces()
            .find(|(_, area)| area.id == id)
        {
            Some((project, area)) => {
                format!("{} / {} · {}", project.name(), area.name, short(id, 8))
            }
            None => tf!("Unavailable workspace · {id}", "工作区已不可用 · {id}"),
        }
    }

    fn workspace_menu(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let owner = cx.weak_entity();
        let selected = self.settings.sync.workspace.clone();
        let label = self.sync_scope_label(selected.as_deref());
        Button::new("sync-workspace")
            .outline()
            .dropdown_caret(true)
            .label(short(&label, 30))
            .tooltip(label.clone())
            .accessibility_label(tf!("Workspace · {label}", "工作区 · {label}"))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |mut menu, _, cx| {
                let entries = owner
                    .read_with(cx, |s, _| {
                        let mut entries = vec![(None, s.sync_scope_label(None))];
                        for (project, area) in s.view.library.workspaces() {
                            entries.push((
                                Some(area.id.clone()),
                                format!(
                                    "{} / {} · {}",
                                    project.name(),
                                    area.name,
                                    short(&area.id, 8)
                                ),
                            ));
                        }
                        entries
                    })
                    .unwrap_or_default();
                menu = menu.scrollable(true).max_h(px(320.));
                for (id, title) in entries {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::new(title).checked(id == selected).on_click(
                        move |_, _, cx| {
                            let _ = owner.update(cx, |s, cx| {
                                if s.settings.sync.invite.is_none() {
                                    s.settings.sync.workspace = id.clone();
                                    cx.notify();
                                }
                            });
                        },
                    ));
                }
                menu
            })
    }

    fn active_invitation(&self, invite: &Invitation, cx: &Context<Self>) -> Div {
        let sync = &self.settings.sync;
        let remaining = cloud::INVITE_TTL
            .as_secs()
            .saturating_sub(invite.issued.elapsed().as_secs());
        let scope = self.sync_scope_label(sync.invite_scope());
        let instruction = if invite.qr.is_some() {
            t("Scan with your phone’s camera.", "用手机相机扫码配对。")
        } else {
            t(
                "Paste this link in Multi-device sync on the other computer.",
                "在另一台电脑的「多机同步」中粘贴配对链接。",
            )
        };
        let expiry = tf!(
            "Single use · Expires in {remaining}s",
            "仅可使用一次 · {remaining} 秒后失效"
        );
        let copy = Button::new("sync-copy-invite")
            .primary()
            .label(t("Copy pairing link", "复制配对链接"))
            .on_click(cx.listener(|s, _, w, cx| s.copy_invite(w, cx)));
        let cancel = Button::new("sync-cancel-invite")
            .outline()
            .label(t("Cancel invitation", "取消邀请"))
            .on_click(cx.listener(|s, _, w, cx| {
                let sync = &mut s.settings.sync;
                sync.error = sync.cancel_invite(w).err().map(|e| e.to_string());
                cx.notify();
            }));
        row()
            .gap_4()
            .flex_wrap()
            .when_some(invite.qr.clone(), |row, qr| {
                row.child(img(qr).size(px(240.)).flex_shrink_0())
            })
            .child(
                col()
                    .min_w(px(190.))
                    .flex_1()
                    .gap_2()
                    .child(format!("{} · {}", access_label(sync.role), scope))
                    .child(hint(instruction, cx))
                    .child(hint(expiry, cx))
                    .child(row().gap_2().flex_wrap().child(copy).child(cancel)),
            )
    }

    fn sync_invitation(&self, share: &Share, cx: &Context<Self>) -> Div {
        let sync = &self.settings.sync;
        let section = col()
            .pt_3()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(option_label(t("Invite a device", "邀请设备")));
        if let Some(invite) = &sync.invite {
            return section.child(self.active_invitation(invite, cx));
        }
        let surfaces = Surfaces::new(cx);
        let roles = [Access::Operator, Access::Viewer, Access::Owner];
        let tabs = segmented_tabs("sync-invite-roles", &surfaces)
            .aria_label(t("Invite a device", "邀请设备"))
            .children(roles.into_iter().enumerate().map(|(index, role)| {
                segmented_tab(
                    ("sync-role", index),
                    access_label(role),
                    sync.role == role,
                    &surfaces,
                    cx,
                )
                .set_position(index + 1, roles.len())
                .on_click(cx.listener(move |s, _, _, cx| {
                    s.settings.sync.role = role;
                    s.settings.sync.error = None;
                    cx.notify();
                }))
            }));
        let computer = sync.role == Access::Owner;
        let valid = sync
            .invite_scope()
            .is_none_or(|id| self.view.library.workspace_by_id(id).is_some());
        section
            .child(tabs)
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .justify_between()
                    .map(|row| {
                        if computer {
                            let text = t(
                                "Only invite a trusted computer. It will have full control of all workspaces.",
                                "仅邀请你信任的电脑。配对后可完全控制所有工作区。",
                            );
                            row.child(hint(text, cx).flex_1().min_w_0())
                        } else {
                            row.child(self.workspace_menu(cx))
                        }
                    })
                    .child(
                        Button::new("sync-invite")
                            .primary()
                            .disabled(!share.online() || !valid)
                            .label(if computer {
                                t("Create pairing link", "生成配对链接")
                            } else {
                                t("Create pairing QR code", "生成配对二维码")
                            })
                            .on_click(cx.listener(|s, _, _, cx| s.invite_device(cx))),
                    ),
            )
    }

    fn relay_editor(&self, cx: &Context<Self>) -> Div {
        let sync = &self.settings.sync;
        let address = t("Relay URL", "中继地址");
        let token = t("Relay admin token", "中继管理令牌");
        let can_save =
            !sync.url.read(cx).value().trim().is_empty() && sync.token.read(cx).text().len() > 0;
        let help = if sync.saved_url.is_some() {
            t(
                "Enter the admin token for this relay to replace the saved settings.",
                "输入此中继的管理令牌以替换已保存的配置。",
            )
        } else {
            t(
                "Only the sharing computer needs this token. Other devices use the pairing link.",
                "仅共享本机需要管理令牌。其他设备使用配对链接即可连接。",
            )
        };
        col()
            .gap_2()
            .pt_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(option_label(address))
            .child(Input::new(&sync.url).aria_label(address).h(px(34.)))
            .child(option_label(token))
            .child(Input::new(&sync.token).aria_label(token).h(px(34.)))
            .child(hint(help, cx))
            .child(
                row()
                    .gap_2()
                    .child(
                        Button::new("sync-save-relay")
                            .primary()
                            .label(t("Save relay", "保存中继"))
                            .disabled(!can_save)
                            .on_click(cx.listener(|s, _, w, cx| s.save_sync_relay(w, cx))),
                    )
                    .child(
                        Button::new("sync-cancel-relay")
                            .ghost()
                            .label(t("Cancel", "取消"))
                            .on_click(cx.listener(|s, _, w, cx| s.reload_sync_relay(w, cx))),
                    ),
            )
    }

    fn sync_local_device(&self, cx: &Context<Self>) -> Div {
        let sync = &self.settings.sync;
        let name = t("This computer’s name", "本机名称");
        let local = if let Some(share) = &sync.share {
            card(cx)
                .child(settings_row(
                    col()
                        .gap_1()
                        .child(
                            row()
                                .gap_2()
                                .child(dot(share.online(), cx))
                                .child(share.device().to_owned()),
                        )
                        .child(hint(share.status(), cx)),
                    Button::new("sync-stop")
                        .outline()
                        .label(t("Stop sharing", "停止共享"))
                        .on_click(cx.listener(|s, _, w, cx| {
                            let sync = &mut s.settings.sync;
                            let result = sync.cancel_invite(w);
                            sync.share = None;
                            s.reload_sync_relay(w, cx);
                            if let Err(error) = result {
                                s.push_notice(notices::NoticeLevel::Error, error.to_string(), cx);
                            }
                        })),
                ))
                .child(self.sync_invitation(share, cx))
        } else {
            card(cx)
                .child(option_label(name))
                .child(
                    row()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&sync.device).aria_label(name).h(px(34.))),
                        )
                        .child(
                            Button::new("sync-share")
                                .primary()
                                .label(t("Share this computer", "共享本机"))
                                .disabled(sync.device.read(cx).value().trim().is_empty())
                                .on_click(cx.listener(|s, _, _, cx| s.share_workbench(cx))),
                        ),
                )
                .child(
                    row()
                        .gap_2()
                        .flex_wrap()
                        .justify_between()
                        .child(hint(
                            t(
                                "Keep this workbench online while sharing.",
                                "共享期间请保持本机在线并运行工作台。",
                            ),
                            cx,
                        ))
                        .when(!sync.advanced, |row| {
                            row.child(
                                Button::new("sync-advanced")
                                    .small()
                                    .ghost()
                                    .label(t("Advanced relay settings", "高级中继设置"))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.settings.sync.advanced = true;
                                        cx.notify();
                                    })),
                            )
                        }),
                )
                .when(sync.advanced, |card| card.child(self.relay_editor(cx)))
        };
        local.when_some(sync.error.as_ref(), |card, message| {
            card.child(error_message("sync-error", message, cx))
        })
    }

    fn saved_host(&self, i: usize, host: &Host, cx: &Context<Self>) -> Stateful<Div> {
        let id = host.id.clone();
        let remove_id = id.clone();
        let delegate_id = id.clone();
        let name = host.name.clone();
        let delegate = t("Allow agent delegation", "允许智能体派单");
        col()
            .id(("sync-saved-host", i))
            .border_t_1()
            .border_color(cx.theme().border)
            .gap_1()
            .child(settings_row(
                col()
                    .gap_1()
                    .child(div().truncate().child(host.name.clone()))
                    .child(hint(format!("{} · {}", host.url, short(&host.id, 8)), cx).truncate()),
                row()
                    .gap_2()
                    .child(
                        Button::new(("sync-connect", i))
                            .outline()
                            .label(t("Connect", "连接"))
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.switch_machine(Some(id.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new(("sync-forget", i))
                            .ghost()
                            .label(t("Remove", "移除"))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.confirm_remove_device(remove_id.clone(), &name, true, w, cx)
                            })),
                    ),
            ))
            .child(
                row()
                    .justify_between()
                    .gap_2()
                    .child(hint(delegate, cx))
                    .child(
                        Switch::new(("sync-delegate", i))
                            .accessibility_label(format!("{delegate} · {}", host.name))
                            .checked(host.delegate)
                            .color(cx.theme().ring)
                            .on_change(cx.listener(move |s, enabled: &bool, _, cx| {
                                let result =
                                    cloud::set_delegation(&s.ui_state_dir, &delegate_id, *enabled);
                                s.sync_device_result(result, cx);
                            })),
                    ),
            )
    }

    fn sync_hosts(&self, cx: &Context<Self>) -> Div {
        let sync = &self.settings.sync;
        let section = card(cx).child(option_row_with_hint(
            t("Connect to another computer", "连接其他电脑"),
            t(
                "Copy the full-control pairing link from the host.",
                "在主机上选择「电脑 · 完全控制」并复制配对链接。",
            ),
            Button::new("sync-pair")
                .outline()
                .label(t("Paste pairing link", "粘贴配对链接"))
                .loading(sync.pairing)
                .disabled(sync.pairing)
                .on_click(cx.listener(|s, _, window, cx| s.pair_host(window, cx))),
            cx,
        ));
        match &sync.hosts {
            Ok(hosts) => section.children(
                hosts
                    .iter()
                    .filter(|h| h.role == Access::Owner)
                    .enumerate()
                    .map(|(i, host)| self.saved_host(i, host, cx)),
            ),
            Err(error) => section.child(error_message("sync-hosts-error", &error.to_string(), cx)),
        }
    }

    fn sync_peers(&self, cx: &Context<Self>) -> Option<Div> {
        let peers = match &self.settings.sync.peers {
            Ok(peers) if peers.is_empty() => return None,
            Ok(peers) => peers,
            Err(error) => {
                return Some(card(cx).child(error_message(
                    "sync-devices-error",
                    &error.to_string(),
                    cx,
                )));
            }
        };
        Some(
            card(cx)
                .child(option_label(t("Authorized devices", "已授权设备")))
                .children(peers.iter().enumerate().map(|(i, peer)| {
                    let id = peer.id.clone();
                    let name = peer.name.clone();
                    let scope = self.sync_scope_label(peer.workspace.as_deref());
                    settings_row(
                        col()
                            .gap_1()
                            .child(
                                div()
                                    .truncate()
                                    .child(format!("{name} · {}", short(&id, 8))),
                            )
                            .child(hint(format!("{} · {}", access_label(peer.role), scope), cx)),
                        Button::new(("sync-revoke", i))
                            .outline()
                            .label(t("Revoke access", "撤销授权"))
                            .on_click(cx.listener(move |s, _, w, cx| {
                                s.confirm_remove_device(id.clone(), &name, false, w, cx)
                            })),
                    )
                    .id(("sync-peer", i))
                    .border_t_1()
                    .border_color(cx.theme().border)
                })),
        )
    }

    pub(super) fn sync_page(&self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        // 分享由工作台持有，只有状态刷新任务随设置页面卸载。
        let owner = cx.weak_entity();
        window.use_keyed_state("sync-status", cx, |window, cx: &mut Context<Task<()>>| {
            cx.spawn_in(window, async move |_, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    if owner
                        .update_in(cx, |s, w, cx| {
                            s.settings.sync.refresh(&s.ui_state_dir, w);
                            cx.notify();
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
        });
        col()
            .w_full()
            .max_w(px(720.))
            .mx_auto()
            .gap_4()
            .child(heading(t("Multi-device sync", "多机同步")))
            .child(self.sync_local_device(cx))
            .child(self.sync_hosts(cx))
            .children(self.sync_peers(cx))
    }
}
