use super::*;

const RESULT_LIMIT: usize = 20;
const CONTEXT_CHARS: usize = 100;

#[derive(Default)]
pub(super) struct HistorySearch {
    scroll: ScrollHandle,
    status: SearchStatus,
}

#[derive(Default)]
enum SearchStatus {
    #[default]
    Idle,
    Pending {
        _task: Task<()>,
    },
    Results(Vec<HistoryHit>),
    Error(String),
}

struct HistoryHit {
    text: SharedString,
    excerpt: SharedString,
    is_user: bool,
}

impl SessionView {
    pub(in crate::ui) fn search_history(&mut self, keyword: String, cx: &mut Context<Self>) {
        self.history = Default::default();
        let keyword = keyword.trim().to_owned();
        if keyword.is_empty() || !self.connected {
            cx.notify();
            return;
        }
        let id = self.session_key().clone();
        let client = self.client.clone();
        self.history.status = SearchStatus::Pending {
            _task: cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                let result = cx
                    .background_executor()
                    .spawn(async move {
                        let action = Session::Read {
                            id,
                            limit: RESULT_LIMIT,
                            search: Some(keyword.clone()),
                            since: None,
                        };
                        let rows = client.call_connected(cli::Command::Session { action })?;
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
                    })
                    .await;
                let _ = this.update(cx, |view, cx| {
                    view.history.status = match result {
                        Ok(hits) => SearchStatus::Results(hits),
                        Err(error) => SearchStatus::Error(tf!(
                            "Failed to search history: {error:#}",
                            "搜索历史失败：{error:#}"
                        )),
                    };
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }
}

impl HistorySearch {
    pub(super) fn panel(&self, window: &Window, cx: &App) -> Div {
        let panel = acp_chat::chat_column().flex_shrink_0().gap_1();
        let surfaces = Surfaces::new(cx);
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
