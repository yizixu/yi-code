use super::*;
use crate::question::{Answer, Question};
use acp_chat::questions::{QuestionAction, QuestionCard};
use agent_client_protocol::v1::schema::PermissionOption;
use scroll_edges::VerticalScroll;
use serde::Deserialize;
use serde_json::Value;
use yi_code::cli::{self, Session};

pub(super) fn menu_item(workspace: WeakEntity<Workspace>, slug: String) -> PopupMenuItem {
    PopupMenuItem::new("在独立窗口查看")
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
                        format!("打开会话窗口失败：{error}"),
                        cx,
                    ),
                }
            });
        })
}

pub fn run(dir: PathBuf, id: String) {
    gpui::application()
        .with_assets(gpui::assets::AllAssets)
        .run(move |cx| {
            gpui::init(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(size(px(580.), px(720.)), cx)),
                window_min_size: Some(size(px(420.), px(380.))),
                focus: !cfg!(feature = "acp-smoke"),
                ..TitleBar::window_options()
            };
            gpui::open_window(options, cx, |window, cx| {
                window.set_window_title(&format!("yi-code · 会话 · {id}"));
                let mut appearance = settings::session_appearance(&dir);
                appearance.frosted_glass = false;
                appearance.apply(window, cx);
                cx.new(|cx| {
                    let mut view = SessionView {
                        dir,
                        id,
                        snapshot: Snapshot::default(),
                        question: None,
                        scroll: ScrollHandle::new(),
                        connected: false,
                        busy: false,
                        error: None,
                    };
                    view.subscribe(window, cx);
                    view
                })
            })
            .expect("无法打开会话窗口");
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            #[cfg(not(feature = "acp-smoke"))]
            cx.activate(true);
        });
}

#[derive(Deserialize, Default)]
struct Snapshot {
    session_id: String,
    name: String,
    agent: String,
    status: String,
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

#[derive(Deserialize)]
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
    dir: PathBuf,
    id: String,
    snapshot: Snapshot,
    question: Option<QuestionCard>,
    scroll: ScrollHandle,
    connected: bool,
    busy: bool,
    error: Option<String>,
}

impl SessionView {
    fn subscribe(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.error = None;
        let dir = self.dir.clone();
        let id = self.id.clone();
        let (tx, rx) = async_channel::bounded::<Result<Snapshot, String>>(1);
        std::thread::spawn(move || {
            let updates = tx.clone();
            let result = cli::watch(&dir, id, move |snapshot: Value| -> anyhow::Result<()> {
                let snapshot = serde_json::from_value(snapshot)?;
                // 完整快照可替换，慢帧只需保留最新一份。
                updates
                    .force_send(Ok(snapshot))
                    .map_err(|_| anyhow::anyhow!("窗口已关闭"))?;
                Ok(())
            });
            let error = match result {
                Ok(()) => "宿主已结束订阅".to_owned(),
                Err(error) => format!("{error:#}"),
            };
            // 断开通知排在最后一份有效快照之后。
            let _ = tx.send_blocking(Err(error));
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                let updated = this.update_in(cx, |view, window, cx| {
                    view.connected = event.is_ok();
                    match event {
                        Ok(snapshot) => {
                            if view.scroll.max_offset().y + view.scroll.offset().y <= px(8.) {
                                view.scroll.scroll_to_bottom();
                            }
                            #[cfg(feature = "acp-smoke")]
                            window.set_window_title(&snapshot.title(&view.id));
                            let next = snapshot.questions.first();
                            if view.question.as_ref().map(|card| card.token) != next.map(|q| q.id) {
                                view.question = next.map(|q| {
                                    QuestionCard::new(
                                        q.id,
                                        Arc::new(q.question.clone()),
                                        window,
                                        cx,
                                    )
                                });
                            }
                            view.snapshot = snapshot;
                        }
                        Err(error) => view.error = Some(error),
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
            }
        })
        .detach();
        cx.notify();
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
            .disabled(!self.connected || self.busy)
            .on_click(cx.listener(move |view, _, _, cx| {
                let action = command(view.snapshot.session_id.clone());
                view.execute(label.clone(), action, cx);
            }))
    }

    fn execute(&mut self, label: SharedString, action: Session, cx: &mut Context<Self>) {
        if !self.connected || self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.notify();
        let dir = self.dir.clone();
        let task = cx
            .background_executor()
            .spawn(async move { cli::call(Some(&dir), cli::Command::Session { action }) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |view, cx| {
                view.busy = false;
                if view.connected
                    && let Err(error) = result
                {
                    view.error = Some(format!("{label}失败：{error:#}"));
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn header(&self, window: &Window, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let snapshot = &self.snapshot;
        let (status, color) = match snapshot.status.as_str() {
            _ if !self.connected && self.error.is_some() => ("订阅已断开", surfaces.negative),
            _ if !self.connected => ("正在订阅", surfaces.sub),
            "running" => ("运行中", cx.theme().ring),
            "awaiting_approval" => ("待审批", surfaces.warning),
            "awaiting_answer" => ("待回答", surfaces.warning),
            "connecting" => ("连接中", surfaces.sub),
            "queued" => ("排队中", cx.theme().ring),
            "unread" => ("有结果", surfaces.positive),
            "ready" => ("空闲", surfaces.sub),
            "offline" => ("未连接", surfaces.sub),
            "failed" => ("出错", surfaces.negative),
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
            .when(cfg!(target_os = "macos") && !window.is_fullscreen(), |d| {
                d.pl(px(68.))
            })
            .child(brand_logo(cx))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(name.clone()),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .text_xs()
                    .text_color(color)
                    .child(div().size(px(6.)).rounded_full().bg(color))
                    .child(status.to_owned()),
            );
        let actions = row()
            .id("session-actions")
            .occlude()
            .pr_2()
            .when(!self.connected && self.error.is_some(), |d| {
                d.child(
                    Button::new("retry")
                        .small()
                        .label("重新连接")
                        .on_click(cx.listener(|view, _, window, cx| {
                            if !view.connected && view.error.is_some() {
                                view.subscribe(window, cx);
                            }
                        })),
                )
            })
            .when_some(
                snapshot
                    .active_messages
                    .first()
                    .copied()
                    .filter(|_| self.connected),
                |d, message| {
                    d.child(self.action(
                        "cancel",
                        "取消当前轮",
                        move |id| Session::Cancel {
                            id,
                            message: Some(message),
                        },
                        cx,
                    ))
                },
            );
        window_title_bar(
            AppTitleBar::new()
                .controls_divider(true)
                .child(title)
                .child(actions),
        )
    }

    fn queue(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let snapshot = &self.snapshot;
        let header = row()
            .justify_between()
            .child(format!("待发 · {}", snapshot.queue.len()))
            .when(!snapshot.running(), |d| {
                d.child(
                    self.action("resume", "恢复队列", |id| Session::Resume { id }, cx)
                        .ghost(),
                )
            });
        col()
            .flex_shrink_0()
            .px_4()
            .py_2()
            .gap_1()
            .border_t_1()
            .border_color(surfaces.line)
            .child(header)
            .children(snapshot.queue.iter().map(|item| {
                let message = item.id;
                let count = item.attachment_count;
                let remove = self.action(
                    message,
                    "移除",
                    move |id| Session::Dequeue { id, message },
                    cx,
                );
                row()
                    .gap_2()
                    .flex_shrink_0()
                    .items_start()
                    .child(
                        col()
                            .flex_1()
                            .min_w_0()
                            .text_color(surfaces.soft)
                            .when(item.notification, |d| {
                                d.child(div().text_xs().child("协作结果"))
                            })
                            .when(count > 0, |d| {
                                d.child(div().text_xs().child(format!("附件 × {count}")))
                            })
                            .child(item.text.clone()),
                    )
                    .child(remove.ghost())
            }))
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
        format!(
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
        if !self.connected || self.busy {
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
        self.execute("回答问题".into(), command, cx);
    }

    fn approvals(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let items = self.snapshot.approvals.iter().map(|approval| {
            let tool = &approval.tool_call;
            let title = tool["title"].as_str().unwrap_or("工具调用");
            let mut details = acp_chat::scope(tool.get("rawInput"));
            details.retain(|detail| detail != title);
            for location in tool["locations"].as_array().into_iter().flatten() {
                if let Some(path) = location["path"].as_str() {
                    let line = format!("路径　{path}");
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
                .child(row().flex_wrap().gap_1().children(choices))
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
                    .child(format!("待审批 · {} 项", self.snapshot.approvals.len())),
            )
            .children(items)
    }
}

impl Render for SessionView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surfaces = Surfaces::for_mode(false, cx);
        let snapshot = &self.snapshot;
        let error = self.error.as_ref().or(snapshot.error.as_ref());
        let messages = col()
            .id("messages")
            .gap_4()
            .p_4()
            .when(snapshot.messages.is_empty() && self.connected, |d| {
                d.child(hint("暂无消息", cx))
            })
            .children(snapshot.messages.iter().map(|message| {
                let user = message.role == "user";
                let role = if user { "你" } else { "助手" };
                let label = if message.truncated {
                    format!("{role} · 仅显示末尾")
                } else {
                    role.to_owned()
                };
                col()
                    .flex_shrink_0()
                    .gap_1()
                    .min_w_0()
                    .when(user, |d| d.bg(surfaces.bubble).rounded_lg().px_3().py_2())
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if user { cx.theme().ring } else { surfaces.sub })
                            .child(label),
                    )
                    .child(
                        div()
                            .line_height(relative(1.55))
                            .child(message.text.clone()),
                    )
            }));
        let notices = col()
            .id("session-notices")
            .when(!snapshot.approvals.is_empty(), |d| {
                d.child(self.approvals(&surfaces, cx))
            })
            .when_some(
                self.question
                    .as_ref()
                    .filter(|_| snapshot.approvals.is_empty()),
                |d, card| {
                    let request = card.token;
                    d.child(card.panel(
                        snapshot.questions.len(),
                        !self.connected || self.busy,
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
        col()
            .size_full()
            .bg(surfaces.sidebar)
            .font_family(cx.theme().font_family.clone())
            .text_sm()
            .text_color(cx.theme().foreground)
            .child(self.header(window, &surfaces, cx))
            .when_some(error, |d, error| {
                let banner = div()
                    .id("session-error")
                    .px_4()
                    .py_2()
                    .text_color(surfaces.negative)
                    .child(error.clone());
                d.child(VerticalScroll::new(banner).scrollbar().max_h(px(75.)))
            })
            .child(
                VerticalScroll::new(messages)
                    .track_scroll(&self.scroll)
                    .scrollbar()
                    .flex_1()
                    .bg(surfaces.content),
            )
            .child(
                VerticalScroll::new(notices)
                    .scrollbar()
                    .max_h(window.viewport_size().height * 0.45),
            )
    }
}
