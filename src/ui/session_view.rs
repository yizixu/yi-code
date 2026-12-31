mod composer;
mod config;
mod connected;
mod history;
mod queue;
mod subscription;

use super::*;
use crate::question::{Answer, Question};
use acp_chat::ChatSurface;
use acp_chat::questions::{QuestionAction, QuestionCard};
use agent_client_protocol::v1::schema::PermissionOption;
pub(crate) use connected::run_connected;
use scroll_edges::VerticalScroll;
use serde::Deserialize;
use serde_json::Value;
use yi_engine::cli::{self, Client, Session};

pub(super) fn menu_item(workspace: WeakEntity<Workspace>, slug: String) -> PopupMenuItem {
    PopupMenuItem::new(t("Open in standalone window", "在独立窗口查看"))
        .icon(gpui::assets::IconName::ExternalLink)
        .on_click(move |_, window, cx| {
            let _ = workspace.update(cx, |s, cx| {
                s.open_chat(&slug, window, cx);
                let opened = std::env::current_exe().and_then(|exe| {
                    crate::command::worker_command(&exe)
                        .arg("--watch-session")
                        .arg(&slug)
                        .env(cli::DATA_DIR, &s.ui_state_dir)
                        .spawn()
                });
                match opened {
                    #[cfg(target_os = "macos")]
                    Ok(child) => crate::command::reap_worker(child),
                    #[cfg(windows)]
                    Ok(_) => {}
                    Err(error) => s.push_notice(
                        notices::NoticeLevel::Error,
                        tf!(
                            "Failed to open session window: {error}",
                            "打开会话窗口失败：{error}"
                        ),
                        cx,
                    ),
                }
            });
        })
}

fn window_title(client: &Client, title: &str) -> String {
    match client.cloud_device() {
        Some(device) => tf!("{title} · Cloud · {device}", "{title} · 云端 · {device}"),
        None => title.to_owned(),
    }
}

pub fn run(dir: PathBuf, client: Client, id: String) {
    yi_session::i18n::init_from_data_dir(&dir);
    gpui::application()
        .with_assets(gpui::assets::AllAssets)
        .run(move |cx| {
            gpui::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(580.), px(720.)), cx)),
                window_min_size: Some(size(px(420.), px(380.))),
                focus: !cfg!(feature = "acp-smoke"),
                ..TitleBar::window_options()
            };
            crate::open_app_window(options, cx, move |window, cx| {
                let title = tf!("yi-code · Session · {id}", "yi-code · 会话 · {id}");
                window.set_window_title(&window_title(&client, &title));
                let (mut appearance, _) = settings::session_preferences(&dir);
                appearance.frosted_glass = false;
                appearance.apply(window, cx);
                cx.new(|cx| SessionView::new(client, id, None, window, cx))
            });
            cx.on_window_closed(|cx, _| cx.quit()).detach();
        });
}

#[derive(Deserialize, Default)]
struct Snapshot {
    session_id: String,
    workspace_id: Option<String>,
    name: String,
    agent: String,
    status: String,
    unread: bool,
    config_revision: u64,
    configurable: bool,
    can_steer: bool,
    messages: Vec<Message>,
    queue: Vec<PendingMessage>,
    approvals: Vec<Approval>,
    questions: Vec<PendingQuestion>,
    active_messages: Vec<Uuid>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Approval {
    id: Uuid,
    tool_call: Value,
    options: Vec<PermissionOption>,
}

#[derive(Deserialize)]
struct PendingQuestion {
    id: Uuid,
    #[serde(flatten)]
    question: Question,
}

#[derive(Deserialize, PartialEq)]
struct Message {
    role: String,
    text: SharedString,
    truncated: bool,
}

#[derive(Deserialize)]
struct PendingMessage {
    id: Uuid,
    text: SharedString,
    attachment_count: usize,
    notification: bool,
}

struct SessionView {
    client: Client,
    id: String,
    snapshot: Snapshot,
    question: Option<QuestionCard>,
    transcript: acp_chat::Transcript,
    history: Option<history::HistorySearch>,
    composer: Option<Entity<TextareaState>>,
    config: config::SessionConfig,
    attachments: Vec<PathBuf>,
    subscription: Option<Task<()>>,
    watch_error: Option<String>,
    read_requested: bool,
    read_pending: bool,
    read_error: Option<String>,
    connected: bool,
    host_writable: bool,
    busy: bool,
    error: Option<String>,
}

impl SessionView {
    fn new(
        client: Client,
        id: String,
        composer: Option<Entity<TextareaState>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            client,
            id,
            composer,
            config: config::SessionConfig::default(),
            attachments: Vec::new(),
            snapshot: Snapshot::default(),
            question: None,
            transcript: acp_chat::Transcript::default(),
            history: None,
            subscription: None,
            watch_error: None,
            read_requested: false,
            read_pending: false,
            read_error: None,
            connected: false,
            host_writable: true,
            busy: false,
            error: None,
        };
        cx.observe_window_activation(window, |view, _, cx| {
            if view.snapshot.unread {
                cx.notify();
            }
        })
        .detach();
        cx.observe_window_visibility(window, |view, _, _, cx| {
            if view.snapshot.unread {
                cx.notify();
            }
        })
        .detach();
        if let Some(snapshot) = Self::cached_snapshot(&view.client, &view.id) {
            view.sync_messages(&snapshot);
            view.snapshot = snapshot;
        }
        view.subscribe(window, cx);
        view
    }

    fn cached_snapshot(client: &Client, id: &str) -> Option<Snapshot> {
        let command = cli::Command::Session {
            action: Session::Watch {
                id: id.to_owned(),
                history: false,
            },
        };
        let snapshot: Snapshot = serde_json::from_value(client.cached(&command)?).ok()?;
        (!snapshot.session_id.is_empty()).then_some(snapshot)
    }

    fn can_write(&self) -> bool {
        self.connected && self.host_writable
    }

    fn show_writes(&self) -> bool {
        self.client.cloud_id().is_none() || self.can_write()
    }

    fn session_key(&self) -> &String {
        if self.snapshot.session_id.is_empty() {
            &self.id
        } else {
            &self.snapshot.session_id
        }
    }

    fn sync_messages(&mut self, next: &Snapshot) {
        let list = &self.transcript.list;
        let old = &self.snapshot.messages;
        let new = &next.messages;
        let common = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        if old.len() != new.len() {
            list.splice(common..old.len(), new.len() - common);
        } else if common < new.len() {
            list.remeasure_items(common..new.len());
        } else if self.snapshot.running() != next.running() && !new.is_empty() {
            list.remeasure_items(new.len() - 1..new.len());
        }
    }

    fn action(
        &self,
        key: impl Into<ElementId>,
        label: impl Into<SharedString>,
        command: impl Fn(String) -> Session + 'static,
        cx: &Context<Self>,
    ) -> Button {
        let label = label.into();
        Button::new(key)
            .small()
            .label(label.clone())
            .disabled(!self.can_write() || self.busy)
            .on_click(cx.listener(move |view, _, window, cx| {
                let action = command(view.snapshot.session_id.clone());
                view.execute(label.clone(), action, window, cx);
            }))
    }

    fn execute(
        &mut self,
        label: SharedString,
        action: Session,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_write() || self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let client = self.client.clone();
        let submitted = match &action {
            Session::Send { message, .. } => Some((
                message.text.clone().unwrap_or_default(),
                message.attach.clone(),
            )),
            _ => None,
        };
        let task = cx.background_executor().spawn(async move {
            let send_id = match &action {
                Session::Send { id, .. } => Some(id.clone()),
                _ => None,
            };
            let receipt = client.call_connected(cli::Command::Session { action })?;
            if let Some(id) = send_id {
                anyhow::ensure!(
                    receipt["session_id"] == id
                        && receipt["message_id"]
                            .as_str()
                            .is_some_and(|id| Uuid::parse_str(id).is_ok()),
                    "{}",
                    t(
                        "Host did not return a valid message receipt",
                        "宿主未返回有效的消息回执"
                    )
                );
            }
            Ok::<(), anyhow::Error>(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, window, cx| {
                view.busy = false;
                if result.is_ok()
                    && let (Some((sent, paths)), Some(input)) = (submitted, &view.composer)
                {
                    if view.attachments == paths {
                        view.attachments.clear();
                    }
                    if input.read(cx).value().as_str() == sent {
                        input.update(cx, |input, cx| input.set_value("", window, cx));
                    }
                    if window.is_window_active() && window.is_visible() {
                        input.focus_handle(cx).focus(window, cx);
                    }
                }
                if let Err(error) = result {
                    view.error = Some(tf!("{label} failed: {error:#}", "{label}失败：{error:#}"));
                }
                cx.emit(subscription::SessionUpdated {
                    refresh_list: false,
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn header(&self, window: &Window, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let snapshot = &self.snapshot;
        let (status, color) = match snapshot.status.as_str() {
            _ if !self.show_writes() && !snapshot.session_id.is_empty() => {
                (t("Read only", "只读"), surfaces.sub)
            }
            _ if self.watch_error.is_some() => (
                t("Subscription disconnected", "订阅已断开"),
                surfaces.negative,
            ),
            _ if !self.connected => (t("Subscribing", "正在订阅"), surfaces.sub),
            "running" => (t("Running", "运行中"), cx.theme().ring),
            "awaiting_approval" => (t("Pending Approval", "待审批"), surfaces.warning),
            "awaiting_answer" => (t("Needs Input", "待回答"), surfaces.warning),
            "connecting" => (t("Connecting", "连接中"), surfaces.sub),
            "queued" => (t("Queued", "排队中"), cx.theme().ring),
            "ready" | "unread" => (t("Idle", "空闲"), surfaces.sub),
            "offline" => (t("Disconnected", "未连接"), surfaces.sub),
            "failed" => (t("Failed", "出错"), surfaces.negative),
            status => (status, surfaces.sub),
        };
        let name = if snapshot.name.is_empty() {
            &self.id
        } else {
            &snapshot.name
        };
        let title = row()
            .flex_1()
            .min_w_0()
            .gap_2()
            .pr_2()
            .when(
                self.composer.is_none() && cfg!(target_os = "macos") && !window.is_fullscreen(),
                |d| d.pl(px(68.)),
            )
            .when(self.composer.is_none(), |d| d.child(brand_logo(cx)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(
                        match (self.composer.is_none(), self.client.cloud_device()) {
                            (true, Some(device)) => {
                                tf!("Cloud · {device} · {name}", "云端 · {device} · {name}")
                            }
                            _ => name.clone(),
                        },
                    ),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .text_xs()
                    .text_color(color)
                    .child(div().size(px(6.)).rounded_full().bg(color))
                    .child(status.to_owned()),
            )
            .when(snapshot.unread, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(surfaces.positive)
                        .child(t("Unread", "未读")),
                )
            });
        let actions = row()
            .id("session-actions")
            .occlude()
            .pr_2()
            .when(
                self.show_writes() && self.composer.is_some() && self.history.is_none(),
                |d| {
                    d.child(
                        Button::new("open-history")
                            .small()
                            .label(t("Search History", "搜索历史"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_history(window, cx);
                            })),
                    )
                },
            )
            .when(self.watch_error.is_some(), |d| {
                d.child(
                    Button::new("retry")
                        .small()
                        .label(t("Reconnect", "重新连接"))
                        .on_click(cx.listener(|view, _, window, cx| {
                            if view.watch_error.is_some() {
                                view.subscribe(window, cx);
                            }
                        })),
                )
            })
            .when(
                self.read_error.is_some() && self.can_mark_read(window),
                |d| {
                    d.child(
                        Button::new("retry-mark-read")
                            .small()
                            .label(t("Retry mark read", "重试标记已读"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                if view.read_error.is_some() {
                                    view.read_requested = false;
                                    view.mark_read(window, cx);
                                }
                            })),
                    )
                },
            )
            .when_some(
                snapshot
                    .active_messages
                    .first()
                    .copied()
                    .filter(|_| self.can_write()),
                |d, message| {
                    d.child(self.action(
                        "cancel",
                        t("Cancel turn", "取消当前轮"),
                        move |id| Session::Cancel {
                            id,
                            message: Some(message),
                        },
                        cx,
                    ))
                },
            );
        if self.composer.is_some() {
            return row()
                .h(STRIP_HEIGHT)
                .px_3()
                .flex_shrink_0()
                .child(title)
                .child(actions);
        }
        window_title_bar(
            AppTitleBar::new()
                .controls_divider(true)
                .child(title)
                .child(actions),
        )
    }
}

impl Snapshot {
    fn running(&self) -> bool {
        !self.active_messages.is_empty()
            || matches!(
                self.status.as_str(),
                "running" | "awaiting_approval" | "awaiting_answer"
            )
    }

    #[cfg(feature = "acp-smoke")]
    fn title(&self, id: &str) -> String {
        let text = self
            .messages
            .last()
            .map_or("", |message| message.text.as_str());
        let start = text.char_indices().rev().nth(15).map_or(0, |(i, _)| i);
        tf!(
            "yi-code · Session · {id} · {} · {} · {} · {}",
            "yi-code · 会话 · {id} · {} · {} · {} · {}",
            self.status,
            self.queue.len(),
            self.approvals.len(),
            &text[start..]
        )
    }
}

impl SessionView {
    fn handle_question(
        &mut self,
        request: Uuid,
        action: QuestionAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_write() || self.busy {
            return;
        }
        let Some(card) = self.question.as_mut().filter(|card| card.token == request) else {
            return;
        };
        let Some(answer) = card.handle(action, window, cx) else {
            return;
        };
        let values = match &answer {
            Answer::Submit(fields) => Some(Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.clone(), value.to_json()))
                    .collect(),
            )),
            _ => None,
        };
        let command = Session::Answer {
            id: self.snapshot.session_id.clone(),
            request,
            file: None,
            decline: matches!(answer, Answer::Decline),
            cancel: matches!(answer, Answer::Cancel),
            values,
        };
        self.execute(t("Answer question", "回答问题").into(), command, window, cx);
    }

    fn approvals(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let items = self.snapshot.approvals.iter().map(|approval| {
            let tool = &approval.tool_call;
            let title = tool["title"]
                .as_str()
                .unwrap_or_else(|| t("Tool call", "工具调用"));
            let mut details = acp_chat::scope(tool.get("rawInput"));
            details.retain(|detail| detail != title);
            for location in tool["locations"].as_array().into_iter().flatten() {
                if let Some(path) = location["path"].as_str() {
                    let line = tf!("Path  {path}", "路径　{path}");
                    if !details.contains(&line) {
                        details.push(line);
                    }
                }
            }
            let details = details.join("\n");
            let request = approval.id;
            let choices = approval.options.iter().enumerate().map(|(index, choice)| {
                let option = choice.option_id.0.to_string();
                self.action(
                    (SharedString::from(format!("approval-{request}")), index),
                    acp_chat::permission_caption(&approval.options, index, &self.snapshot.agent)
                        .to_owned(),
                    move |id| Session::Approve {
                        id,
                        request,
                        option: option.clone(),
                        confirm: true,
                    },
                    cx,
                )
            });
            col()
                .gap_1()
                .flex_shrink_0()
                .child(
                    div()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title.to_owned()),
                )
                .when(!details.is_empty(), |d| {
                    d.child(div().text_xs().font_family(mono_font(cx)).child(details))
                })
                .when(self.show_writes(), |d| {
                    d.child(row().flex_wrap().gap_1().children(choices))
                })
        });
        col()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1()
            .bg(surfaces.warning.opacity(0.08))
            .child(
                div()
                    .text_color(surfaces.warning)
                    .font_weight(FontWeight::MEDIUM)
                    .child(tf!(
                        "Pending Approval · {}",
                        "待审批 · {} 项",
                        self.snapshot.approvals.len()
                    )),
            )
            .children(items)
    }
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.read_requested && self.can_mark_read(window) {
            cx.defer_in(window, |view, window, cx| view.mark_read(window, cx));
        }
        let surfaces = Surfaces::for_mode(false, cx);
        let snapshot = &self.snapshot;
        let errors = [
            ("session-error", self.error.as_ref()),
            ("session-watch-error", self.watch_error.as_ref()),
            ("session-read-error", self.read_error.as_ref()),
            ("session-host-error", snapshot.error.as_ref()),
        ];
        let mut messages = acp_chat::transcript_area(ChatSurface::Main);
        if snapshot.messages.is_empty() {
            if self.connected || !snapshot.session_id.is_empty() {
                messages = messages
                    .justify_center()
                    .child(hint(t("No messages yet", "暂无消息"), cx));
                if snapshot.status == "offline" && self.show_writes() {
                    messages = messages.child(self.action(
                        "load",
                        t("Load session history", "加载会话历史"),
                        |id| Session::Connect { id },
                        cx,
                    ));
                }
            }
        } else {
            let sidebar = if self.composer.is_some() {
                LEFT_SIDEBAR_WIDTH + 3. * PANEL_GAP + 2.
            } else {
                0.
            };
            let width =
                transcript_width_for_center(f32::from(window.viewport_size().width) - sidebar);
            let render_row = cx.processor(move |view, index: usize, window, cx| {
                let snapshot = &view.snapshot;
                let message = &snapshot.messages[index];
                let user = message.role == "user";
                let last = index + 1 == snapshot.messages.len();
                let content = acp_chat::chat_column()
                    .pt_2()
                    .when(last, |d| d.pb_3())
                    .when(message.truncated, |d| {
                        d.child(hint(t("Showing end of message only", "仅显示消息末尾"), cx))
                    })
                    .child(view.transcript.subscribed_message(
                        index,
                        &message.text,
                        user,
                        !user && last && snapshot.running() && view.show_writes(),
                        width,
                        window,
                        cx,
                    ));
                div().w_full().child(content).into_any_element()
            });
            messages = acp_chat::transcript_list(
                messages,
                &self.transcript.list,
                width,
                render_row,
                |_| {},
                cx,
            );
        }
        let notices = col()
            .id("session-notices")
            .when(!snapshot.approvals.is_empty(), |d| {
                d.child(self.approvals(&surfaces, cx))
            })
            .when_some(
                self.question
                    .as_ref()
                    .filter(|_| self.show_writes() && snapshot.approvals.is_empty()),
                |d, card| {
                    let request = card.token;
                    d.child(card.panel(
                        snapshot.questions.len(),
                        !self.can_write() || self.busy,
                        &surfaces,
                        cx,
                        move |view, action, window, cx| {
                            view.handle_question(request, action, window, cx)
                        },
                    ))
                },
            )
            .when(!snapshot.queue.is_empty(), |d| {
                d.child(self.queue(&surfaces, cx))
            });
        acp_chat::chat_surface()
            .size_full()
            .when(self.composer.is_none(), |d| d.bg(surfaces.sidebar))
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .text_color(cx.theme().foreground)
            .child(self.header(window, &surfaces, cx))
            .when_some(
                self.history.as_ref().filter(|_| self.show_writes()),
                |d, history| d.child(history.panel(window, &surfaces, cx)),
            )
            .when(errors.iter().any(|(_, error)| error.is_some()), |d| {
                let banner = div().id("session-error-scroll").px_4().py_2().children(
                    errors
                        .into_iter()
                        .filter_map(|(id, error)| error.map(|error| error_message(id, error, cx))),
                );
                d.child(VerticalScroll::new(banner).scrollbar().max_h(px(75.)))
            })
            .child(
                messages
                    .overflow_hidden()
                    .when(self.composer.is_none(), |d| d.bg(surfaces.content)),
            )
            .child(
                VerticalScroll::new(notices)
                    .scrollbar()
                    .max_h(window.viewport_size().height * 0.45),
            )
            .when_some(
                self.composer.as_ref().filter(|_| self.show_writes()),
                |d, input| d.child(self.composer_panel(input, &surfaces, window, cx)),
            )
    }
}
