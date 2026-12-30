use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ManagementAction {
    Archive,
    Restore,
    Delete,
}

impl ManagementAction {
    fn label(self) -> &'static str {
        match self {
            Self::Archive => t("Archive session", "归档会话"),
            Self::Restore => t("Restore session", "恢复会话"),
            Self::Delete => t("Delete session", "删除会话"),
        }
    }

    fn submit(self, client: &Client, id: &str) -> anyhow::Result<Option<String>> {
        let action = match self {
            Self::Archive => Session::Archive {
                ids: vec![id.to_owned()],
            },
            Self::Restore => Session::Restore { id: id.to_owned() },
            Self::Delete => Session::Delete {
                id: id.to_owned(),
                confirm: true,
            },
        };
        let receipt = client.call_connected(cli::Command::Session { action })?;
        let applied = if self == Self::Archive {
            if let Some(reason) = receipt["skipped"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| item["id"] == id)
                .and_then(|item| item["reason"].as_str())
            {
                anyhow::bail!("{reason}");
            }
            receipt["archived"] == serde_json::json!([id])
        } else {
            receipt["applied"] == true
        };
        anyhow::ensure!(
            applied,
            "{}",
            tf!("Host did not confirm {}", "宿主未确认{}", self.label())
        );
        Ok(receipt["warning"].as_str().map(str::to_owned))
    }
}

impl ConnectedWorkspace {
    fn can_manage_sessions(&self) -> bool {
        self.can_write() && (!self.show_archived || self.host_id.is_none() || self.archived_live)
    }

    fn manage_session(
        &mut self,
        id: String,
        action: ManagementAction,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_sessions()
            || self.loading
            || self.chat_busy(cx)
            || !self
                .current_sessions(self.show_archived)
                .iter()
                .any(|item| item.id == id)
        {
            return;
        }
        if action == ManagementAction::Archive {
            let Some(view) = self.chat.as_ref().map(|chat| chat.read(cx)) else {
                return;
            };
            if view.session_key() != &id {
                return;
            }
            if !view.attachments.is_empty()
                || view
                    .composer
                    .as_ref()
                    .is_some_and(|input| !input.read(cx).value().trim().is_empty())
            {
                self.error = Some(
                    t(
                        "Cannot archive while there is an unsent draft or attachment",
                        "无法归档，有未发送的草稿或附件",
                    )
                    .into(),
                );
                cx.notify();
                return;
            }
        }
        self.set_loading(true, window, cx);
        let client = self.client.clone();
        let task = cx
            .background_executor()
            .spawn(async move { (action.submit(&client, &id), id) });
        cx.spawn_in(window, async move |this, cx| {
            let (result, id) = task.await;
            let _ = this.update_in(cx, |workspace, window, cx| {
                workspace.set_loading(false, window, cx);
                match result {
                    Ok(warning) => {
                        if let Some(lists) = workspace
                            .workspace_id
                            .as_ref()
                            .and_then(|key| workspace.sessions.get_mut(key))
                        {
                            lists.active.retain(|item| item.id != id);
                            lists.archived.retain(|item| item.id != id);
                        }
                        if action == ManagementAction::Restore {
                            workspace.show_archived = false;
                            workspace.scroll = UniformListScrollHandle::default();
                            workspace.select(Some(id.clone()), window, cx);
                        } else if workspace
                            .chat
                            .as_ref()
                            .is_some_and(|chat| chat.read(cx).session_key() == &id)
                        {
                            workspace.select_first(window, cx);
                        }
                        if action == ManagementAction::Delete {
                            workspace.drafts.remove(&(workspace.host_id.clone(), id));
                        }
                        workspace.warning = warning;
                    }
                    Err(error) => {
                        workspace.error = Some(tf!(
                            "{} failed: {error:#}",
                            "{}失败：{error:#}",
                            action.label()
                        ));
                    }
                }
                workspace.refresh(window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm_delete(
        &mut self,
        id: String,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_manage_sessions() || self.loading || self.chat_busy(cx) {
            return;
        }
        let generation = self.host_generation;
        let answer = window.prompt(
            PromptLevel::Warning,
            &tf!("Delete session \"{name}\"?", "删除会话「{name}」？"),
            Some(t(
                "This will delete the session history and draft, and terminate any associated process.",
                "将删除会话记录和该会话的草稿，并结束关联进程。",
            )),
            &[t("Cancel", "取消"), t("Delete", "确认删除")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(1) {
                let _ = this.update_in(cx, |workspace, window, cx| {
                    if workspace.host_generation == generation {
                        workspace.manage_session(id, ManagementAction::Delete, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub(super) fn session_toolbar(&self, cx: &Context<Self>) -> Div {
        let toggle = Button::new("toggle-archives")
            .small()
            .ghost()
            .disabled(self.loading || self.workspace_id.is_none())
            .on_click(cx.listener(|workspace, _, window, cx| {
                if workspace.loading || workspace.chat_busy(cx) {
                    return;
                }
                workspace.show_archived = !workspace.show_archived;
                workspace.archived_live = false;
                workspace.refresh_task = None;
                workspace.scroll = UniformListScrollHandle::default();
                if workspace.show_archived
                    && !workspace.can_write()
                    && workspace.current_sessions(true).is_empty()
                {
                    workspace.show_cached_archives();
                }
                workspace.refresh(window, cx);
            }));
        let toolbar = row().px_3().pb_2().gap_1();
        if self.show_archived {
            toolbar
                .child(
                    toggle
                        .icon(Asset::ArrowLeft)
                        .label(t("Back to Sessions", "返回会话")),
                )
                .child(div().text_sm().child(t("Archived", "已归档")))
        } else {
            toolbar
                .when(self.can_write(), |toolbar| {
                    toolbar.child(self.new_session_button(cx))
                })
                .child(toggle.icon(Asset::Archive).label(t("Archived", "已归档")))
        }
    }

    pub(super) fn session_list(&self, cx: &Context<Self>) -> impl IntoElement {
        let archived = self.show_archived;
        let count = self.current_sessions(archived).len();
        if archived && count == 0 {
            return div()
                .px_3()
                .child(hint(
                    if self.refresh_task.is_some() && self.refresh_error.is_none() {
                        t("Loading archived sessions…", "正在读取归档…")
                    } else if !self.can_manage_sessions() {
                        t("No cached archived sessions", "暂无缓存的归档会话")
                    } else {
                        t("No archived sessions", "暂无已归档会话")
                    },
                    cx,
                ))
                .into_any_element();
        }
        uniform_list(
            "engine-sessions",
            count,
            cx.processor(move |workspace, range: std::ops::Range<usize>, _, cx| {
                let surfaces = Surfaces::for_mode(false, cx);
                let sessions = workspace.current_sessions(archived);
                range
                    .map(|index| workspace.session_row(&sessions[index], &surfaces, cx))
                    .collect()
            }),
        )
        .track_scroll(&self.scroll)
        .size_full()
        .into_any_element()
    }

    fn session_row(&self, item: &SessionItem, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let archived = self.show_archived;
        let generation = self.host_generation;
        let id = item.id.clone();
        let active = self
            .chat
            .as_ref()
            .map(|chat| chat.read(cx))
            .filter(|view| !archived && view.session_key() == &id);
        let selected = active.is_some();
        let snapshot = active
            .filter(|view| {
                view.connected || (self.host_id.is_some() && !view.snapshot.session_id.is_empty())
            })
            .map(|view| &view.snapshot);
        let unread = snapshot.map_or(item.unread, |snapshot| snapshot.unread);
        let name = snapshot.map_or(&item.name, |snapshot| &snapshot.name);
        let details = if archived && item.helper_for.is_some() {
            t(
                "Will become a regular session when restored",
                "恢复后转为普通会话",
            )
            .to_owned()
        } else {
            item.agent.clone()
        };
        let entry = col()
            .h_full()
            .flex_1()
            .min_w_0()
            .justify_center()
            .gap_1()
            .child(div().truncate().child(name.clone()))
            .child(
                div()
                    .text_xs()
                    .text_color(surfaces.sub)
                    .truncate()
                    .child(details),
            );
        let mut line = row()
            .w_full()
            .h(px(58.))
            .px_3()
            .py_2()
            .gap_1()
            .rounded_lg()
            .when(selected, |d| {
                d.bg(surfaces.tint).text_color(cx.theme().ring)
            });
        if archived {
            line = line.child(entry);
        } else {
            let target = id.clone();
            line = line
                .when(!selected, |d| d.hover(|s| s.bg(cx.theme().secondary_hover)))
                .child(
                    entry
                        .id(SharedString::from(id.clone()))
                        .role(Role::Button)
                        .aria_label(name.clone())
                        .when(unread, |entry| entry.aria_description(t("Unread", "未读")))
                        .cursor_pointer()
                        .on_click(cx.listener(move |workspace, _, window, cx| {
                            if workspace.host_generation == generation
                                && !workspace.loading
                                && !workspace.chat_busy(cx)
                                && workspace
                                    .current_sessions(false)
                                    .iter()
                                    .any(|item| item.id == target)
                            {
                                workspace.error = None;
                                workspace.warning = None;
                                workspace.select(Some(target.clone()), window, cx);
                                cx.notify();
                            }
                        })),
                );
        }
        if unread {
            line = line.child(
                div()
                    .flex_shrink_0()
                    .size(px(7.))
                    .rounded_full()
                    .bg(surfaces.positive),
            );
        }
        line = line.child(self.session_menu(item, cx));
        if self.can_manage_sessions() && (archived || selected) {
            let action = if archived {
                ManagementAction::Restore
            } else {
                ManagementAction::Archive
            };
            let button = Button::new(SharedString::from(format!("archive-{id}")))
                .small()
                .ghost()
                .disabled(self.loading || self.chat_busy(cx))
                .on_click(cx.listener(move |workspace, _, window, cx| {
                    if workspace.host_generation == generation {
                        workspace.manage_session(id.clone(), action, window, cx);
                    }
                }));
            line = line.child(if archived {
                button.label(t("Restore", "恢复")).accessibility_label(tf!(
                    "Restore session · {}",
                    "恢复会话 · {}",
                    item.name
                ))
            } else {
                button
                    .icon(Asset::Archive)
                    .accessibility_label(t("Archive session", "归档会话"))
                    .tooltip(t("Archive session", "归档会话"))
            });
        }
        line
    }

    fn session_menu(&self, item: &SessionItem, cx: &Context<Self>) -> impl IntoElement {
        let id = item.id.clone();
        let name = item.name.clone();
        let weak = cx.weak_entity();
        let generation = self.host_generation;
        let can_write = self.can_manage_sessions();
        Button::new(SharedString::from(format!("manage-{id}")))
            .small()
            .ghost()
            .icon(Asset::Ellipsis)
            .accessibility_label(tf!("Manage session · {name}", "会话管理 · {name}"))
            .tooltip(t("Manage session", "会话管理"))
            .disabled(self.loading || self.chat_busy(cx))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                let copy = id.clone();
                let delete = id.clone();
                let name = name.clone();
                let weak = weak.clone();
                menu.item(
                    PopupMenuItem::new(t("Copy Session ID", "复制会话 ID"))
                        .icon(Asset::Copy)
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        }),
                )
                .when(can_write, |menu| {
                    menu.separator().item(
                        PopupMenuItem::new(t("Delete Session", "删除会话"))
                            .icon(Asset::Trash)
                            .on_click(move |_, window, cx| {
                                let _ = weak.update(cx, |workspace, cx| {
                                    if workspace.host_generation == generation {
                                        workspace.confirm_delete(delete.clone(), &name, window, cx);
                                    }
                                });
                            }),
                    )
                })
            })
    }
}
