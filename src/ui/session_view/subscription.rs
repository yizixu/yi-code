use super::*;

const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(8);

pub(super) struct SessionUpdated {
    pub(super) refresh_list: bool,
}

impl EventEmitter<SessionUpdated> for SessionView {}

fn watch(
    dir: PathBuf,
    id: String,
) -> (
    async_channel::Sender<()>,
    async_channel::Receiver<Result<Snapshot, String>>,
) {
    let (tx, rx) = async_channel::bounded(1);
    let (stop, stopped) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let result = cli::watch_connected(&dir, id, stopped, |snapshot| {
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

impl SessionView {
    pub(super) fn stop_watching(&mut self) {
        self.subscription = None;
        self.connected = false;
        self.cancel_config_load();
    }

    pub(super) fn subscribe(&mut self, window: &Window, cx: &mut Context<Self>) {
        let dir = self.dir.clone();
        let mut id = self.session_key().clone();
        // 切换会话、手动重连或关窗时，释放任务会唤醒空闲中的 IPC 读取。
        self.subscription = Some(cx.spawn_in(window, async move |this, cx| {
            let mut delay = RETRY_DELAY;
            loop {
                let (_stop, rx) = watch(dir.clone(), id.clone());
                let error = loop {
                    match rx.recv().await {
                        Ok(Ok(snapshot)) => {
                            if id != snapshot.session_id {
                                id.clone_from(&snapshot.session_id);
                            }
                            if this
                                .update_in(cx, |view, window, cx| {
                                    view.apply_snapshot(snapshot, window, cx);
                                })
                                .is_err()
                            {
                                return;
                            }
                            delay = RETRY_DELAY;
                            cx.background_executor()
                                .timer(Duration::from_millis(40))
                                .await;
                        }
                        Ok(Err(error)) => break error,
                        Err(_) => {
                            break t("Host ended subscription", "宿主已结束订阅").to_owned();
                        }
                    }
                };
                if this
                    .update_in(cx, |view, _, cx| {
                        let changed = view.connected;
                        view.connected = false;
                        view.cancel_config_load();
                        view.watch_error = Some(error);
                        if changed {
                            cx.emit(SessionUpdated { refresh_list: true });
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
                cx.background_executor().timer(delay).await;
                delay = (delay * 2).min(MAX_RETRY_DELAY);
            }
        }));
    }

    fn apply_snapshot(&mut self, snapshot: Snapshot, window: &mut Window, cx: &mut Context<Self>) {
        let reconnected = !self.connected;
        let refresh_list = self.watch_error.is_some() || self.session_key() != &snapshot.session_id;
        let sidebar_changed = reconnected
            || self.snapshot.unread != snapshot.unread
            || self.snapshot.name != snapshot.name;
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
        self.sync_messages(&snapshot);
        #[cfg(feature = "acp-smoke")]
        {
            let prefix = if self.composer.is_some() {
                t("Main Chat · ", "主聊天 · ")
            } else {
                ""
            };
            window.set_window_title(&format!("{prefix}{}", snapshot.title(&self.id)));
        }
        let next = snapshot.questions.first();
        if self.question.as_ref().map(|card| card.token) != next.map(|q| q.id) {
            self.question =
                next.map(|q| QuestionCard::new(q.id, Arc::new(q.question.clone()), window, cx));
        }
        self.snapshot = snapshot;
        if self.composer.is_some() && refresh_config {
            self.load_config(cx);
        }
        if sidebar_changed || refresh_list {
            cx.emit(SessionUpdated { refresh_list });
        }
        cx.notify();
    }

    pub(super) fn can_mark_read(&self, window: &Window) -> bool {
        self.connected
            && self.snapshot.unread
            && !self.busy
            && !self.read_pending
            && window.is_window_active()
            && window.is_visible()
    }

    pub(super) fn mark_read(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.read_requested || !self.can_mark_read(window) {
            return;
        }
        self.read_requested = true;
        self.read_pending = true;
        self.read_error = None;
        let dir = self.dir.clone();
        let id = self.snapshot.session_id.clone();
        let task = cx.background_executor().spawn(async move {
            let action = Session::MarkRead { id: id.clone() };
            let receipt = cli::call_connected(&dir, cli::Command::Session { action })?;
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
                }
                cx.notify();
            });
        })
        .detach();
    }
}
