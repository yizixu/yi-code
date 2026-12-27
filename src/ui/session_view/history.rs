use super::*;

const RESULT_LIMIT: usize = 20;
const CONTEXT_CHARS: usize = 100;

pub(super) struct HistorySearch {
    input: Entity<InputState>,
    scroll: ScrollHandle,
    status: SearchStatus,
    _input_subscription: Subscription,
}

enum SearchStatus {
    Idle,
    Pending { _task: Task<()> },
    Results(Vec<HistoryHit>),
    Error(String),
}

struct HistoryHit {
    text: SharedString,
    excerpt: SharedString,
    is_user: bool,
}

impl SessionView {
    pub(super) fn open_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("Enter keyword", "输入关键词"))
        });
        let input_subscription =
            cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
                InputEvent::Change => {
                    if let Some(history) = &mut view.history {
                        history.status = SearchStatus::Idle;
                        cx.notify();
                    }
                }
                InputEvent::PressEnter {
                    shift: false,
                    secondary: false,
                } => view.search_history(window, cx),
                _ => {}
            });
        input.focus_handle(cx).focus(window, cx);
        self.history = Some(HistorySearch {
            input,
            scroll: ScrollHandle::new(),
            status: SearchStatus::Idle,
            _input_subscription: input_subscription,
        });
        cx.notify();
    }

    fn search_history(&mut self, window: &Window, cx: &mut Context<Self>) {
        let id = self.session_key().clone();
        let Some(history) = &mut self.history else {
            return;
        };
        let value = history.input.read(cx).value();
        let keyword = value.trim();
        if keyword.is_empty() || matches!(history.status, SearchStatus::Pending { .. }) {
            return;
        }

        let keyword = keyword.to_owned();
        let dir = self.dir.clone();
        let query = cx.background_executor().spawn(async move {
            let action = Session::Read {
                id,
                limit: RESULT_LIMIT,
                search: Some(keyword.clone()),
                since: None,
            };
            let rows = cli::call_connected(&dir, cli::Command::Session { action })?;
            let messages: Vec<Message> = serde_json::from_value(rows)?;
            let pattern = yi_engine::session_messages::matcher(&keyword);
            let hits = messages
                .into_iter()
                .map(|message| HistoryHit {
                    excerpt: excerpt(message.text.as_str(), pattern.as_ref()),
                    text: message.text,
                    is_user: message.role == "user",
                })
                .collect();
            anyhow::Ok(hits)
        });

        history.scroll.set_offset(point(px(0.), px(0.)));
        // 编辑关键词或释放面板时，旧任务将无法回写到视图。
        history.status = SearchStatus::Pending {
            _task: cx.spawn_in(window, async move |this, cx| {
                let result = query.await;
                let _ = this.update_in(cx, |view, _, cx| {
                    if let Some(history) = &mut view.history {
                        history.status = match result {
                            Ok(hits) => SearchStatus::Results(hits),
                            Err(error) => SearchStatus::Error(tf!(
                                "Failed to search history: {error:#}",
                                "搜索历史失败：{error:#}"
                            )),
                        };
                        cx.notify();
                    }
                });
            }),
        };
        cx.notify();
    }

    fn close_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history = None;
        if let Some(input) = &self.composer {
            input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }
}

impl HistorySearch {
    pub(super) fn panel(
        &self,
        window: &Window,
        surfaces: &Surfaces,
        cx: &Context<SessionView>,
    ) -> Div {
        let panel = col()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(surfaces.line)
            .child(
                row()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.input).aria_label(t(
                                "History search keyword",
                                "历史关键词",
                            ))),
                    )
                    .child(
                        Button::new("submit-history")
                            .small()
                            .label(t("Search", "搜索"))
                            .disabled(
                                matches!(self.status, SearchStatus::Pending { .. })
                                    || self.input.read(cx).value().trim().is_empty(),
                            )
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.search_history(window, cx);
                            })),
                    )
                    .child(
                        Button::new("close-history")
                            .small()
                            .ghost()
                            .label(t("Close", "关闭搜索"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.close_history(window, cx);
                            })),
                    ),
            );

        match &self.status {
            SearchStatus::Idle => panel,
            SearchStatus::Pending { .. } => panel.child(hint(t("Searching…", "搜索中…"), cx)),
            SearchStatus::Error(error) => panel.child(error_message("history-error", error, cx)),
            SearchStatus::Results(hits) if hits.is_empty() => panel.child(hint(
                t("No matching history messages found", "未找到匹配的历史消息"),
                cx,
            )),
            SearchStatus::Results(hits) => {
                let results = col()
                    .id("history-results")
                    .role(Role::Group)
                    .aria_label(t("History search results", "历史搜索结果"))
                    .gap_1()
                    .children(hits.iter().enumerate().map(|(index, hit)| {
                        let role = if hit.is_user {
                            t("Me", "我")
                        } else {
                            t("Assistant", "助手")
                        };
                        col()
                            .id(("history-hit", index))
                            .role(Role::Document)
                            .aria_label(hit.text.clone())
                            .aria_description(role)
                            .rounded_md()
                            .bg(surfaces.card)
                            .px_2()
                            .py_1()
                            .child(div().text_xs().text_color(surfaces.sub).child(role))
                            .child(div().child(hit.excerpt.clone()))
                    }));
                panel.child(
                    VerticalScroll::new(results)
                        .track_scroll(&self.scroll)
                        .scrollbar()
                        .max_h(window.viewport_size().height * 0.3),
                )
            }
        }
    }
}

fn excerpt(text: &str, pattern: Option<&regex::Regex>) -> SharedString {
    let (start, end) = pattern
        .and_then(|pattern| pattern.find(text))
        .map_or((0, 0), |hit| (hit.start(), hit.end()));
    let start = text[..start]
        .char_indices()
        .rev()
        .nth(CONTEXT_CHARS - 1)
        .map_or(0, |(i, _)| i);
    let end = text[end..]
        .char_indices()
        .nth(CONTEXT_CHARS)
        .map_or(text.len(), |(i, _)| end + i);
    let prefix = if start > 0 { "…" } else { "" };
    let suffix = if end < text.len() { "…" } else { "" };
    format!("{prefix}{}{suffix}", &text[start..end]).into()
}
