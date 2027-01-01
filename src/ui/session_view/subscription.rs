use super::*;
use serde::de::DeserializeOwned;

pub(super) const RETRY_DELAY: Duration = Duration::from_secs(1);
pub(super) const MAX_RETRY_DELAY: Duration = Duration::from_secs(8);

pub(in crate::ui) struct SessionUpdated {
    pub refresh_list: bool,
}

impl EventEmitter<SessionUpdated> for SessionView {}

fn watch<T: DeserializeOwned + Send + 'static>(
    client: Client,
    action: Session,
) -> (
    async_channel::Sender<()>,
    async_channel::Receiver<Result<T, String>>,
) {
    let (tx, rx) = async_channel::bounded(1);
    let (stop, stopped) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let result = client.watch_connected(action, stopped, |snapshot| {
            let snapshot = serde_json::from_value(snapshot)?;
            // 慢帧只需保留最新一份完整快照。
            tx.force_send(Ok(snapshot))
                .map_err(|_| anyhow::anyhow!("{}", t("Window closed", "窗口已关闭")))?;
            Ok(())
        });
        let error = match result {
            Ok(()) => t("Host ended subscription", "宿主已结束订阅").to_owned(),
            Err(error) => format!("{error:#}"),
        };
        // 断开通知排在最后一份有效快照之后。
        let _ = tx.send_blocking(Err(error));
    });
    (stop, rx)
}

// 视图持有任务。切换会话、手动重连或关窗时，释放任务会唤醒空闲中的订阅读取。
pub(super) fn subscribe<V: 'static, T: DeserializeOwned + Send + 'static>(
    client: Client,
    action: impl Fn(&V) -> Session + 'static,
    apply: impl Fn(&mut V, Result<T, String>, &mut Window, &mut Context<V>) + 'static,
    window: &Window,
    cx: &Context<V>,
) -> Task<()> {
    cx.spawn_in(window, async move |this, cx| {
        let mut delay = RETRY_DELAY;
        loop {
            let Ok(next) = this.read_with(cx, |view, _| action(view)) else {
                return;
            };
            let (_stop, rx) = watch(client.clone(), next);
            loop {
                let event = rx
                    .recv()
                    .await
                    .unwrap_or_else(|_| Err(t("Host ended subscription", "宿主已结束订阅").into()));
                let disconnected = event.is_err();
                if this
                    .update_in(cx, |view, window, cx| apply(view, event, window, cx))
                    .is_err()
                {
                    return;
                }
                if disconnected {
                    cx.background_executor().timer(delay).await;
                    delay = (delay * 2).min(MAX_RETRY_DELAY);
                    break;
                }
                delay = RETRY_DELAY;
                cx.background_executor()
                    .timer(Duration::from_millis(40))
                    .await;
            }
        }
    })
}

impl SessionView {
    pub(in crate::ui) fn stop_watching(&mut self) {
        self.subscription = None;
        self.connected = false;
        self.history = Default::default();
        self.cancel_config_load();
    }

    pub(super) fn subscribe(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.subscription = Some(subscribe(
            self.client.clone(),
            |view| Session::Watch {
                id: view.session_key().clone(),
                history: false,
            },
            |view, event, window, cx| match event {
                Ok(snapshot) => view.apply_snapshot(snapshot, window, cx),
                Err(error) => {
                    let changed = view.connected;
                    view.connected = false;
                    view.cancel_config_load();
                    view.watch_error = Some(error);
                    cx.emit(SessionUpdated {
                        refresh_list: changed,
                    });
                    cx.notify();
                }
            },
            window,
            cx,
        ));
    }

    fn apply_snapshot(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let reconnected = !self.connected;
        let refresh_list = self.watch_error.is_some() || self.session_key() != &snapshot.session_id;
        let refresh_config =
            reconnected || self.snapshot.config_revision != snapshot.config_revision;
        self.connected = true;
        self.watch_error = None;
        // 连续回复可能合并掉中间的已读快照。新一轮的结果允许重新标记。
        let new_result = self
            .snapshot
            .active_messages
            .iter()
            .any(|id| !snapshot.active_messages.contains(id))
            || (!snapshot.running() && self.snapshot.messages != snapshot.messages);
        if reconnected || !snapshot.unread || new_result {
            self.read_requested = false;
            self.read_error = None;
        }
        if !self.workbench {
            self.sync_messages(&snapshot);
        }
        #[cfg(feature = "acp-smoke")]
        {
            let prefix = if self.workbench {
                t("Main Chat · ", "主聊天 · ")
            } else {
                ""
            };
            let title = format!("{prefix}{}", snapshot.title(&self.id));
            window.set_window_title(&window_title(&self.client, &title));
        }
        let next = snapshot.questions.first();
        if !self.workbench && self.question.as_ref().map(|card| card.token) != next.map(|q| q.id) {
            self.question =
                next.map(|q| QuestionCard::new(q.id, Arc::new(q.question.clone()), window, cx));
        }
        self.snapshot = snapshot;
        self.restore_history(window, cx);
        if self.workbench && refresh_config {
            self.load_config(cx);
        }
        cx.emit(SessionUpdated { refresh_list });
        cx.notify();
    }

    pub(in crate::ui) fn can_mark_read(&self, window: &Window) -> bool {
        self.can_write()
            && self.snapshot.unread
            && !self.busy
            && !self.read_pending
            && window.is_window_active()
            && window.is_visible()
    }

    pub(in crate::ui) fn mark_read(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.read_requested || !self.can_mark_read(window) {
            return;
        }
        self.read_requested = true;
        self.read_pending = true;
        self.read_error = None;
        let client = self.client.clone();
        let id = self.snapshot.session_id.clone();
        let task = cx.background_executor().spawn(async move {
            let action = Session::MarkRead { id: id.clone() };
            let receipt = client.call_connected(cli::Command::Session { action })?;
            anyhow::ensure!(
                receipt["id"] == id && receipt["cleared"].is_boolean(),
                "{}",
                t("Host did not confirm marking as read", "宿主未确认标记已读")
            );
            Ok::<(), anyhow::Error>(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |view, _, cx| {
                view.read_pending = false;
                if view.read_requested
                    && view.snapshot.unread
                    && let Err(error) = result
                {
                    view.read_error = Some(tf!(
                        "Failed to mark as read: {error:#}",
                        "标记已读失败：{error:#}"
                    ));
                    cx.emit(SessionUpdated {
                        refresh_list: false,
                    });
                }
                cx.notify();
            });
        })
        .detach();
    }
}
