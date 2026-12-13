use super::*;
use agent_client_protocol::v1::schema::{ToolCallUpdate, ToolKind};
use gpui::{
    base::motion::Easing,
    component::{
        clipboard::Clipboard,
        text::{RangeHighlight, RenderedText, TextView, TextViewState, TextViewStyle},
    },
};
use serde_json::Value;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RoleInChat {
    User,
    Agent,
    Thought,
}

pub(super) enum Entry {
    Message(RoleInChat, Option<String>, String, Option<MessageDetails>),
    Thought {
        id: Option<String>,
        text: String,
        expanded: bool,
    },
    Tools {
        ids: Vec<ToolCallId>,
    },
}

pub(super) struct Transcript {
    pub(super) list: ListState,
    row_starts: Vec<usize>,
    indexed_entries: usize,
}

impl Default for Transcript {
    fn default() -> Self {
        let list = ListState::new(0, ListAlignment::Top, px(320.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            list,
            row_starts: Vec::new(),
            indexed_entries: 0,
        }
    }
}

impl Transcript {
    pub(super) fn sync(&mut self, entries: &[Entry], running: bool) {
        let old_rows = self.row_starts.len();
        for index in self.indexed_entries..entries.len() {
            if index == 0
                || matches!(entries[index], Entry::Message(..))
                || matches!(entries[index - 1], Entry::Message(..))
            {
                self.row_starts.push(index);
            }
        }
        self.indexed_entries = entries.len();
        let previous = self.list.item_count();
        let count = self.row_starts.len() + usize::from(running);
        if count != previous || self.row_starts.len() != old_rows {
            self.list.splice(old_rows..previous, count - old_rows);
        }
    }

    pub(super) fn scroll_to_row(&self, row_index: usize) {
        self.list.pause_following_tail();
        self.list.scroll_to(ListOffset {
            item_ix: row_index,
            offset_in_item: px(0.),
        });
    }

    pub(super) fn search_rows(
        &self,
        entries: &[Entry],
        tools: &HashMap<ToolCallId, Tool>,
        query: &str,
    ) -> Vec<usize> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut matched = Vec::new();
        for (row_index, &first) in self.row_starts.iter().enumerate() {
            let end = self
                .row_starts
                .get(row_index + 1)
                .copied()
                .unwrap_or(entries.len());
            let hit = entries[first..end].iter().any(|entry| match entry {
                Entry::Message(_, _, text, _) => text.to_lowercase().contains(&needle),
                Entry::Thought { text, .. } => text.to_lowercase().contains(&needle),
                Entry::Tools { ids } => ids.iter().any(|id| {
                    tools
                        .get(id)
                        .is_some_and(|tool| tool.title.to_lowercase().contains(&needle))
                }),
            });
            if hit {
                matched.push(row_index);
            }
        }
        matched
    }
}

#[derive(Default)]
pub(super) struct MessageDetails {
    pub(super) ended_at: Option<chrono::DateTime<chrono::Local>>,
    pub(super) elapsed: Option<Duration>,
    pub(super) steer: Option<SteerStatus>,
    pub(super) images: Vec<Arc<RenderImage>>,
}

impl From<ReplyTiming> for MessageDetails {
    fn from(timing: ReplyTiming) -> Self {
        Self {
            ended_at: chrono::DateTime::from_timestamp_millis(timing.completed_at_ms)
                .map(|time| time.with_timezone(&chrono::Local)),
            elapsed: Some(timing.elapsed),
            steer: None,
            images: Vec::new(),
        }
    }
}

#[derive(Default)]
pub(super) enum ReplyKeys {
    #[default]
    MessageId,
    Content {
        prompt: Option<[u8; 32]>,
        occurrences: HashMap<[u8; 32], usize>,
    },
}

impl ReplyKeys {
    pub(super) fn antigravity() -> Self {
        Self::Content {
            prompt: None,
            occurrences: HashMap::new(),
        }
    }

    pub(super) fn key(&mut self, entry: &Entry) -> Option<String> {
        match (self, entry) {
            (Self::MessageId, Entry::Message(RoleInChat::Agent, id, _, _)) => id.clone(),
            (Self::Content { prompt, .. }, Entry::Message(RoleInChat::User, _, text, details))
                if details
                    .as_ref()
                    .is_none_or(|details| details.steer.is_none()) =>
            {
                *prompt = Some(Sha256::digest(text.trim().as_bytes()).into());
                None
            }
            (
                Self::Content {
                    prompt: Some(prompt),
                    occurrences,
                },
                Entry::Message(RoleInChat::Agent, _, text, _),
            ) if !text.trim().is_empty() => {
                // ACP can replay messages without IDs. Distinguish repeated prompt/reply pairs by occurrence.
                let mut hash = Sha256::new();
                hash.update(prompt);
                hash.update(text.trim().as_bytes());
                let digest = hash.finalize();
                let occurrence = occurrences.entry(digest.into()).or_default();
                *occurrence += 1;
                Some(format!("{digest:x}:{occurrence}"))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SteerStatus {
    Pending,
    Unconfirmed,
}

#[derive(Default)]
pub(super) struct Tool {
    pub title: String,
    pub kind: ToolKind,
    pub status: ToolCallStatus,
    pub interrupted: Option<&'static str>,
    pub expanded: bool,
    pub input: Option<Value>,
    locations: Vec<String>,
    content: Vec<ToolResult>,
    output: Option<Value>,
}

impl Tool {
    pub(super) fn paths(&self) -> Vec<String> {
        let mut paths = self.locations.clone();
        for result in &self.content {
            if let ToolResult::Diff(path, _) = result
                && !paths.contains(path)
            {
                paths.push(path.clone());
            }
        }
        paths
    }
    fn has_details(&self) -> bool {
        self.input.is_some()
            || self.output.is_some()
            || !self.locations.is_empty()
            || !self.content.is_empty()
    }
}

impl Chat {
    pub(super) fn restore_reply_timings(&mut self, timings: ReplyTimings) {
        let mut latest = self.last_activity_at;
        for entry in &mut self.entries {
            if let Some(key) = self.reply_keys.key(entry)
                && let Entry::Message(RoleInChat::Agent, _, _, Some(details)) = entry
                && let Some(timing) = timings.get(&key)
            {
                let converted = MessageDetails::from(timing);
                if let Some(ended) = converted.ended_at
                    && latest.is_none_or(|prev| ended > prev)
                {
                    latest = Some(ended);
                }
                *details = converted;
            }
        }
        self.last_activity_at = latest;
        self.reply_timings = Some(timings);
    }

    pub(super) fn mark_acp_history_replies(&mut self) {
        let mut last_in_turn = true;
        for entry in self.entries.iter_mut().rev() {
            match entry {
                Entry::Message(RoleInChat::User, ..) => last_in_turn = true,
                Entry::Message(RoleInChat::Agent, _, text, details)
                    if last_in_turn && !text.trim().is_empty() =>
                {
                    *details = Some(MessageDetails::default());
                    last_in_turn = false;
                }
                _ => {}
            }
        }
    }

    pub(super) fn message(&mut self, role: RoleInChat, id: Option<String>, text: String) {
        if text.is_empty() {
            return;
        }
        if role == RoleInChat::Thought {
            let previous = if id.is_some() {
                self.entries
                    .iter_mut()
                    .rev()
                    .take_while(|e| !matches!(e, Entry::Message(RoleInChat::User, ..)))
                    .find(|e| matches!(e, Entry::Thought { id: key, .. } if *key == id))
            } else {
                self.entries.last_mut()
            };
            if let Some(Entry::Thought {
                id: key,
                text: body,
                ..
            }) = previous
                && id == *key
            {
                body.push_str(&text);
            } else {
                self.entries.push(Entry::Thought {
                    id,
                    text,
                    expanded: false,
                });
            }
            return;
        }
        // Explicit message IDs can span intervening tool notifications in one turn.
        let previous = if id.is_some() && role != RoleInChat::User {
            self.entries
                .iter_mut()
                .rev()
                .take_while(|e| !matches!(e, Entry::Message(RoleInChat::User, ..)))
                .find(|e| matches!(e, Entry::Message(r, key, ..) if role == *r && *key == id))
        } else {
            self.entries.last_mut()
        };
        if let Some(Entry::Message(r, key, body, _)) = previous
            && role == *r
            && id == *key
        {
            body.push_str(&text);
        } else {
            self.entries.push(Entry::Message(role, id, text, None));
        }
    }

    pub(super) fn tool_update(&mut self, update: ToolCallUpdate) {
        let tool = self
            .tools
            .entry(update.tool_call_id.clone())
            .or_insert_with(|| {
                if let Some(Entry::Tools { ids, .. }) = self.entries.last_mut() {
                    ids.push(update.tool_call_id);
                } else {
                    self.entries.push(Entry::Tools {
                        ids: vec![update.tool_call_id],
                    });
                }
                Tool::default()
            });
        let f = update.fields;
        if let Some(title) = f.title {
            tool.title = title;
        }
        if let Some(status) = f.status {
            tool.status = status;
            tool.interrupted = None;
        }
        if let Some(kind) = f.kind {
            tool.kind = kind;
        }
        if let Some(locations) = f.locations {
            tool.locations = file_locations(&locations);
        }
        if let Some(content) = f.content {
            tool.content = content
                .into_iter()
                .filter_map(ToolResult::from_content)
                .collect();
        }
        if f.raw_input.is_some() {
            tool.input = f.raw_input;
        }
        if f.raw_output.is_some() {
            tool.output = f.raw_output;
        }
    }
}

impl Workspace {
    pub(super) fn transcript_row(
        &self,
        slug: &str,
        chat: &Chat,
        row_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let starts = &chat.transcript.row_starts;
        let search_match = self.chats.search_match_state(row_index);
        let content = chat_column().when(row_index > 0, |d| d.pt_2());
        let content = if let Some(&first) = starts.get(row_index) {
            if let Entry::Message(role, _, text, timing) = &chat.entries[first] {
                content.child(self.chat_message(
                    slug,
                    first,
                    *role,
                    text,
                    timing.as_ref(),
                    chat,
                    search_match,
                    window,
                    cx,
                ))
            } else {
                let end = starts
                    .get(row_index + 1)
                    .copied()
                    .unwrap_or(chat.entries.len());
                content.child(self.chat_activity(
                    first,
                    &chat.entries[first..end],
                    chat,
                    search_match,
                    window,
                    cx,
                ))
            }
        } else {
            content.when_some(chat.active_turn.as_ref(), |d, turn| {
                d.child(
                    row()
                        .id("chat-thinking")
                        .py_2()
                        .gap_2()
                        .child(loading_bars(cx.theme().ring, 0.5))
                        .child(
                            label("chat-thinking-label", chat.turn_status(turn))
                                .text_sm()
                                .text_color(cx.theme().muted_foreground),
                        )
                        .child(hint(elapsed_label(turn.started_at.elapsed()), cx)),
                )
            })
        };
        div()
            .id(("transcript-row", row_index))
            .w_full()
            .child(content.when(search_match == Some(true), |d| {
                d.rounded(px(12.))
                    .border_1()
                    .border_color(cx.theme().ring.opacity(0.45))
                    .bg(cx.theme().ring.opacity(0.04))
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn chat_message(
        &self,
        slug: &str,
        index: usize,
        role: RoleInChat,
        text: &str,
        timing: Option<&MessageDetails>,
        chat: &Chat,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = SharedString::from(text.to_owned());
        let key = SharedString::from(format!("{}-{index}", chat.generation));
        let is_user = role == RoleInChat::User;
        let streaming = !is_user
            && chat
                .active_turn
                .as_ref()
                .is_some_and(|turn| index >= turn.first_entry);
        let images = timing
            .map(|details| details.images.as_slice())
            .unwrap_or(&[]);
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let base = col().min_w_0().py_2().gap_1p5();
        let message = if is_user {
            base.self_end()
                .max_w_full()
                .px_4()
                .py_2p5()
                .rounded_t(px(16.))
                .rounded_bl(px(16.))
                .rounded_br(px(5.))
                .border_1()
                .border_color(surfaces.accent_edge)
                .bg(surfaces.bubble)
        } else {
            base.w_full()
        };
        let message = message
            .when(!images.is_empty(), |d| {
                d.child(
                    row()
                        .flex_wrap()
                        .gap_1p5()
                        .children(images.iter().enumerate().map(|(img_idx, preview)| {
                            div()
                                .id(("user-msg-image", index * 16 + img_idx))
                                .size(px(88.))
                                .rounded_md()
                                .overflow_hidden()
                                .border_1()
                                .border_color(cx.theme().border)
                                .bg(cx.theme().secondary)
                                .child(
                                    img(preview.clone())
                                        .size_full()
                                        .object_fit(gpui::ObjectFit::Cover),
                                )
                        })),
                )
            })
            .when(!text.is_empty() || images.is_empty(), |d| {
                let md_state = self.markdown_state_with_search(
                    (ElementId::from(key.clone()), "message-md"),
                    &text,
                    search_match,
                    true,
                    window,
                    cx,
                );
                d.child(
                    div()
                        .id(("acp-message", index))
                        .role(Role::Document)
                        .aria_label(text.clone())
                        .aria_description(if is_user {
                            "用户消息"
                        } else {
                            "助手回复"
                        })
                        .min_w_0()
                        .child(
                            TextView::new(&md_state)
                                .markdown_extensions(crate::ui::math::extensions())
                                .style(
                                    TextViewStyle::default()
                                        .code_block(
                                            StyleRefinement::default()
                                                .pl_3()
                                                .pr_10()
                                                .py_2p5()
                                                .rounded(px(12.))
                                                .bg(surfaces.inset)
                                                .border_1()
                                                .border_color(surfaces.line)
                                                .line_height(rems(1.55)),
                                        )
                                        .table(StyleRefinement::default().bg(surfaces.over)),
                                )
                                .scrollable(false)
                                .selectable(true)
                                .stream_fade(streaming)
                                .code_block_actions(|block, _, _| {
                                    Clipboard::new("copy-code")
                                        .value(block.code())
                                        .small()
                                        .tooltip("复制代码")
                                        .accessibility_label("复制代码")
                                })
                                .on_link_click(Self::chat_link_handler(cx))
                                .min_w_0()
                                .max_w_full(),
                        ),
                )
            });
        col()
            .min_w_0()
            .gap_0p5()
            .when(is_user, |d| d.self_end().max_w(relative(0.88)))
            .group(key.clone())
            .child(message)
            .when(is_user || !streaming, |d| {
                let footer_focus = window.use_keyed_state(
                    (ElementId::from(key.clone()), "footer-focus"),
                    cx,
                    |_, cx| cx.focus_handle().tab_stop(false),
                );
                let busy = self.is_processing();
                let regen_slug = slug.to_owned();
                let fork_slug = slug.to_owned();
                let generation = chat.generation;
                let can_regenerate = !is_user && find_turn_prompt(&chat.entries, index).is_some();
                let is_latest_reply = !is_user && is_latest_agent_message(&chat.entries, index);
                d.child(
                    row()
                        .id(("message-footer", index))
                        .role(Role::Group)
                        .aria_label("消息操作")
                        .track_focus(footer_focus.read(cx))
                        .opacity(0.)
                        .group_hover(key, |style| style.opacity(1.))
                        .hover(|style| style.opacity(1.))
                        .when(window.last_input_was_keyboard(), |d| {
                            d.in_focus(|style| style.opacity(1.))
                        })
                        .gap_1p5()
                        .map(|row| if is_user { row.self_end() } else { row })
                        .child(
                            Clipboard::new(("copy-message", index))
                                .value(text)
                                .tooltip("复制消息")
                                .accessibility_label("复制消息"),
                        )
                        .when(can_regenerate, |r| {
                            r.child(
                                Button::new(("regenerate-message", index))
                                    .ghost()
                                    .xsmall()
                                    .size(px(22.))
                                    .rounded(px(6.))
                                    .icon(
                                        Icon::new(gpui::assets::IconName::RotateCcw)
                                            .with_size(px(13.)),
                                    )
                                    .disabled(busy)
                                    .tooltip(if is_latest_reply {
                                        "重新生成回复"
                                    } else {
                                        "从此条消息分叉并重新生成"
                                    })
                                    .accessibility_label("重新生成回复")
                                    .on_click(cx.listener(move |s, _, w, cx| {
                                        s.click(
                                            Click::Chat(ChatAction::Regenerate(
                                                regen_slug.clone(),
                                                generation,
                                                index,
                                            )),
                                            w,
                                            cx,
                                        );
                                    })),
                            )
                        })
                        .child(
                            Button::new(("fork-message", index))
                                .ghost()
                                .xsmall()
                                .size(px(22.))
                                .rounded(px(6.))
                                .icon(
                                    Icon::new(gpui::assets::IconName::GitBranch).with_size(px(13.)),
                                )
                                .disabled(busy)
                                .tooltip(if is_user {
                                    "从此条提问分叉出新会话（可修改提问后对比方案）"
                                } else {
                                    "从这里分叉出新会话（携带此前上下文对比方案）"
                                })
                                .accessibility_label("从这里分叉出新会话")
                                .on_click(cx.listener(move |s, _, w, cx| {
                                    s.click(
                                        Click::Chat(ChatAction::ForkFrom(
                                            fork_slug.clone(),
                                            generation,
                                            index,
                                        )),
                                        w,
                                        cx,
                                    );
                                })),
                        )
                        .when(
                            timing.is_some_and(|t| t.elapsed.is_some() || t.ended_at.is_some()),
                            |d| {
                                d.child(div().w(px(1.)).h(px(12.)).mx_0p5().bg(surfaces.line))
                                    .child(
                                        Icon::new(gpui::assets::IconName::Clock)
                                            .with_size(px(13.))
                                            .text_color(surfaces.sub),
                                    )
                            },
                        )
                        .when_some(timing.and_then(|t| t.elapsed), |d, elapsed| {
                            d.child(hint(elapsed_label(elapsed), cx))
                        })
                        .when_some(
                            timing.and_then(|timing| match timing.steer {
                                Some(SteerStatus::Pending) => Some("插话待确认".into()),
                                Some(SteerStatus::Unconfirmed) => Some("插话未确认".into()),
                                None => timing.ended_at.map(|ended_at| {
                                    format!(
                                        "{} {}",
                                        if is_user { "发送于" } else { "完成于" },
                                        ended_at.format("%H:%M:%S")
                                    )
                                }),
                            }),
                            |d, label| d.child(hint(label, cx)),
                        ),
                )
            })
    }

    fn chat_activity(
        &self,
        first: usize,
        entries: &[Entry],
        chat: &Chat,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mut thoughts = 0;
        let mut tools = 0;
        let mut failed = 0;
        let mut interrupted = 0;
        let mut active_tools = 0;
        for entry in entries {
            match entry {
                Entry::Thought { .. } => thoughts += 1,
                Entry::Tools { ids } => {
                    tools += ids.len();
                    for id in ids {
                        let tool = &chat.tools[id];
                        interrupted += usize::from(tool.interrupted.is_some());
                        failed += usize::from(tool.status == ToolCallStatus::Failed);
                        active_tools += usize::from(
                            tool.interrupted.is_none()
                                && matches!(
                                    tool.status,
                                    ToolCallStatus::Pending | ToolCallStatus::InProgress
                                ),
                        );
                    }
                }
                Entry::Message(..) => {
                    unreachable!("activity groups only contain thinking and tools")
                }
            }
        }
        let title = match (thoughts, tools) {
            (0, tools) if active_tools == 0 && failed == 0 && interrupted == 0 => {
                format!("已完成 {tools} 项操作")
            }
            (0, tools) => format!("调用 {tools} 个工具"),
            (thoughts, 0) => format!("思考 {thoughts} 次"),
            (thoughts, tools) => format!("思考 {thoughts} 次 · 调用 {tools} 个工具"),
        };
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let status_badge: AnyElement = if failed > 0 {
            Icon::new(gpui::assets::IconName::CircleAlert)
                .with_size(px(15.))
                .text_color(surfaces.negative)
                .into_any_element()
        } else if active_tools > 0 {
            gpui::component::spinner::Spinner::new()
                .icon(Icon::new(gpui::assets::IconName::LoaderCircle))
                .with_size(px(15.))
                .color(cx.theme().ring)
                .into_any_element()
        } else {
            Icon::new(gpui::assets::IconName::CircleCheck)
                .with_size(px(15.))
                .text_color(surfaces.positive)
                .into_any_element()
        };
        let open = chat
            .activity_expanded
            .get(&first)
            .copied()
            .unwrap_or(!self.settings.general.compact_mode);
        let reveal_id = SharedString::from(format!("{}-activity-{first}", chat.generation));
        let progress = activity_progress(reveal_id.clone().into(), open, window, cx);
        let toggle = Click::Chat(ChatAction::ToggleActivity(chat.generation, first, !open));
        let hover_outset = px(6.);
        let heading = activity_button(("activity-summary", first))
            .w_auto()
            .mx(-hover_outset)
            .accessibility_label(title.clone())
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .pl(hover_outset)
                    .pr(hover_outset)
                    .gap_2()
                    .text_sm()
                    .text_color(surfaces.soft)
                    .child(status_badge)
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .truncate()
                            .child(title),
                    )
                    .child(activity_chevron(progress, cx))
                    .when(failed > 0, |d| {
                        d.child(
                            hint(format!("{failed} 项失败"), cx)
                                .text_color(surfaces.negative)
                                .flex_shrink_0(),
                        )
                    })
                    .when(interrupted > 0, |d| {
                        d.child(hint(format!("{interrupted} 项中断"), cx).flex_shrink_0())
                    }),
            )
            .on_click(cx.listener(move |s, _, w, cx| s.click(toggle.clone(), w, cx)));
        let group = col().id(("activity", first)).min_w_0().child(heading);
        if !open && progress == 0. {
            return group;
        }
        let mut entries_view = col().min_w_0().pb_1();
        for (offset, entry) in entries.iter().enumerate() {
            match entry {
                Entry::Thought { text, expanded, .. } => {
                    entries_view = entries_view.child(activity_branch(
                        self.activity_thought(
                            first + offset,
                            text,
                            *expanded,
                            chat.generation,
                            search_match,
                            window,
                            cx,
                        ),
                        offset + 1 == entries.len(),
                        cx,
                    ));
                }
                Entry::Tools { ids, .. } => {
                    for (tool_index, id) in ids.iter().enumerate() {
                        entries_view = entries_view.child(activity_branch(
                            self.activity_tool(id, chat, search_match, window, cx),
                            offset + 1 == entries.len() && tool_index + 1 == ids.len(),
                            cx,
                        ));
                    }
                }
                Entry::Message(..) => {
                    unreachable!("activity groups only contain thinking and tools")
                }
            }
        }
        group.child(activity_panel(
            reveal_id.into(),
            progress,
            entries_view,
            window,
            cx,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn activity_thought(
        &self,
        index: usize,
        text: &str,
        expanded: bool,
        generation: Uuid,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = SharedString::from(text.to_owned());
        let key = ElementId::from(SharedString::from(format!("{generation}-thought-{index}")));
        let measured = window.use_keyed_state((key.clone(), "height"), cx, |_, _| px(0.));
        let full_height = *measured.read(cx);
        let line_height = window.rem_size() * 1.25;
        let fade_height = line_height * 1.7;
        let preview_height = line_height * 4. + fade_height;
        let clipped = full_height > preview_height + px(1.);
        let show_toggle = clipped || expanded;
        let progress = activity_progress(key.clone(), expanded, window, cx);
        let fading = clipped && progress < 1.;
        let visible_height = preview_height + (full_height - preview_height).max(px(0.)) * progress;
        let fade_height = fade_height * (1. - progress);
        let fade_start = visible_height - fade_height;
        const FADE_BANDS: usize = 12;
        let fade_opacities: [f32; FADE_BANDS] = std::array::from_fn(|i| {
            1. - crate::ui::scroll_edges::ease_scrim((i as f32 + 0.5) / FADE_BANDS as f32)
        });
        let band_height = fade_height / fade_opacities.len() as f32;
        // Use the same device-pixel edge for each strip's position and clip.
        let band_edge =
            |window: &Window, index| window.pixel_snap(fade_start + band_height * index as f32);
        let thought_md = self.markdown_state_with_search(
            (key.clone(), "thought-md"),
            &text,
            search_match,
            false,
            window,
            cx,
        );
        let thought = col()
            .id(("acp-thought", index))
            .role(Role::Document)
            .aria_label(text.clone())
            .min_w_0()
            .text_sm()
            .line_height(rems(1.25))
            .text_color(cx.theme().muted_foreground)
            .child(activity_content(
                div().child(
                    TextView::new(&thought_md)
                        .markdown_extensions(crate::ui::math::extensions())
                        .scrollable(false)
                        .selectable(true)
                        .on_link_click(Self::chat_link_handler(cx))
                        .min_w_0()
                        .max_w_full(),
                ),
                (progress < 1.).then_some(if fading {
                    band_edge(window, 0)
                } else {
                    visible_height
                }),
                measured,
            ))
            // Clip progressively fainter slices of the text, leaving the glass surface untouched.
            .when(fading, |d| {
                let fade_text = self.markdown_state_with_search(
                    (key, "fade-text"),
                    &text,
                    search_match,
                    false,
                    window,
                    cx,
                );
                d.children(
                    fade_opacities
                        .into_iter()
                        .enumerate()
                        .filter_map(|(i, opacity)| {
                            let top = band_edge(window, i);
                            let height = band_edge(window, i + 1) - top;
                            (height > px(0.)).then(|| {
                                div()
                                    .id(("thought-fade-band", i))
                                    .relative()
                                    .h(height)
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .absolute()
                                            .left_0()
                                            .right_0()
                                            .top(-top)
                                            .opacity(opacity)
                                            .child(
                                                TextView::new(&fade_text)
                                                    .markdown_extensions(
                                                        crate::ui::math::extensions(),
                                                    )
                                                    .scrollable(false)
                                                    .selectable(false)
                                                    .on_link_click(Self::chat_link_handler(cx))
                                                    .min_w_0()
                                                    .max_w_full(),
                                            ),
                                    )
                            })
                        }),
                )
            });
        let action = Click::Chat(ChatAction::ToggleThought(generation, index));
        col()
            .min_w_0()
            .child(
                activity_row()
                    .child(activity_icon(gpui::assets::IconName::Brain, cx))
                    .child(hint("思考过程", cx).text_sm()),
            )
            .child(
                col()
                    .ml(px(31.))
                    .mr_2()
                    .pb_1()
                    .gap_1()
                    .min_w_0()
                    .child(thought)
                    .when(show_toggle, |d| {
                        let title = if expanded {
                            "收起思考"
                        } else {
                            "显示全部思考"
                        };
                        d.child(
                            Button::new(("thought-preview-toggle", index))
                                .xsmall()
                                .ghost()
                                .bg(cx.theme().secondary)
                                .self_start()
                                .icon(activity_chevron(progress, cx))
                                .label(title)
                                .on_click(
                                    cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx)),
                                ),
                        )
                    }),
            )
    }

    fn activity_tool(
        &self,
        id: &ToolCallId,
        chat: &Chat,
        search_match: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use gpui::assets::IconName;
        let tool = &chat.tools[id];
        let title = if tool.title.is_empty() {
            tool_kind(tool.kind)
        } else {
            tool.title.clone()
        };
        let status = tool.interrupted.unwrap_or_else(|| tool_status(tool.status));
        let color = match (tool.interrupted, tool.status) {
            (Some(_), _) => cx.theme().muted_foreground,
            (_, ToolCallStatus::Failed) => Surfaces::new(cx).negative,
            (_, ToolCallStatus::Completed) => cx.theme().muted_foreground,
            _ => cx.theme().ring,
        };
        let icon = match tool.kind {
            ToolKind::Read => IconName::FileCode,
            ToolKind::Edit => IconName::FilePenLine,
            ToolKind::Search => IconName::Search,
            ToolKind::Fetch => IconName::Globe,
            ToolKind::Execute => IconName::SquareTerminal,
            _ => IconName::Wrench,
        };
        let key = SharedString::from(format!("tool-{}", id.0));
        let details = tool.has_details();
        let expanded = tool.expanded;
        let title_el: AnyElement = if let Some(query) = self.chats.search_query(cx) {
            let ranges = find_match_ranges(&title, &query);
            if ranges.is_empty() {
                title.clone().into_any_element()
            } else {
                let bg = search_highlight_bg(search_match == Some(true), cx);
                let style = HighlightStyle {
                    background_color: Some(bg),
                    ..Default::default()
                };
                StyledText::new(title.clone())
                    .with_highlights(ranges.into_iter().map(|r| (r, style)))
                    .into_any_element()
            }
        } else {
            title.clone().into_any_element()
        };
        let header = activity_row()
            .child(activity_icon(icon, cx))
            .child(div().flex_1().min_w_0().truncate().child(title_el))
            .child(hint(status, cx).text_color(color).flex_shrink_0());
        let accessible = format!("{title} · {status}");
        let mut node = col().min_w_0();
        if details {
            let reveal_id = SharedString::from(format!("{}-tool-{}", chat.generation, id.0));
            let progress = activity_progress(reveal_id.clone().into(), expanded, window, cx);
            let action = Click::Chat(ChatAction::ToggleTool(chat.generation, id.clone()));
            node = node.child(
                activity_button(key)
                    .accessibility_label(accessible)
                    .child(header.child(activity_chevron(progress, cx)))
                    .on_click(cx.listener(move |s, _, w, cx| s.click(action.clone(), w, cx))),
            );
            if expanded || progress > 0. {
                node = node.child(activity_panel(
                    reveal_id.into(),
                    progress,
                    col().child(tool_details(id, tool, cx)),
                    window,
                    cx,
                ));
            }
        } else {
            node = node.child(
                header
                    .id(key)
                    .role(Role::Label)
                    .aria_value(accessible.clone())
                    .aria_label(accessible),
            );
        }
        node
    }

    fn markdown_state_with_search(
        &self,
        key: impl Into<ElementId>,
        text: &str,
        search_match: Option<bool>,
        reveal_active: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextViewState> {
        let key = key.into();
        let state =
            window.use_keyed_state(key.clone(), cx, |_, cx| TextViewState::markdown(text, cx));
        state.update(cx, |s, cx| s.set_text(text, cx));
        let applied = window.use_keyed_state((key, "search-highlight-applied"), cx, |_, _| {
            Option::<AppliedSearchHighlight>::None
        });
        let query = self.chats.search_query(cx);
        let is_active = search_match == Some(true);
        let bg = query.as_ref().map(|_| search_highlight_bg(is_active, cx));
        let reveal_seq = if reveal_active && is_active {
            Some(self.chats.search_jump_seq())
        } else {
            None
        };
        let rendered = state.read(cx).rendered_text();
        let desired = AppliedSearchHighlight {
            rendered: rendered.clone(),
            query: query.clone().unwrap_or_default(),
            background: bg,
            reveal_seq,
        };
        let needs_update = applied.read(cx).as_ref() != Some(&desired);
        if needs_update {
            let prev_reveal = applied.read(cx).as_ref().and_then(|a| a.reveal_seq);
            applied.update(cx, |slot, _| *slot = Some(desired));
            state.update(cx, |s, cx| {
                if let (Some(q), Some(background)) = (query.as_deref(), bg) {
                    let ranges = find_match_ranges(rendered.as_str(), q);
                    let first = ranges.first().cloned();
                    if ranges.is_empty() {
                        s.clear_range_highlights(cx);
                    } else {
                        let _ = s.set_range_highlights(
                            ranges
                                .into_iter()
                                .map(|r| RangeHighlight::new(r, background)),
                            cx,
                        );
                    }
                    if reveal_seq.is_some()
                        && reveal_seq != prev_reveal
                        && let Some(first_range) = first
                    {
                        let _ = s.reveal_range(first_range, cx);
                    }
                } else {
                    s.clear_range_highlights(cx);
                }
            });
        }
        state
    }
}

#[derive(Clone, PartialEq)]
struct AppliedSearchHighlight {
    rendered: RenderedText,
    query: String,
    background: Option<Hsla>,
    reveal_seq: Option<u64>,
}

fn search_highlight_bg(is_active_row: bool, cx: &App) -> Hsla {
    let dark = cx.theme().is_dark();
    let alpha = match (is_active_row, dark) {
        (true, true) => 0.48,
        (true, false) => 0.36,
        (false, true) => 0.24,
        (false, false) => 0.18,
    };
    cx.theme().ring.opacity(alpha)
}

fn find_match_ranges(haystack: &str, query: &str) -> Vec<std::ops::Range<usize>> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() || haystack.is_empty() {
        return Vec::new();
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let lower = haystack.to_ascii_lowercase();
        let mut ranges = Vec::new();
        let mut offset = 0;
        while let Some(pos) = lower[offset..].find(&needle) {
            let start = offset + pos;
            let end = start + needle.len();
            ranges.push(start..end);
            offset = end;
        }
        return ranges;
    }
    let mut lower = String::with_capacity(haystack.len());
    let mut byte_map: Vec<(usize, usize)> = Vec::with_capacity(haystack.len());
    for (orig_start, ch) in haystack.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            let before = lower.len();
            lower.push(lc);
            for _ in before..lower.len() {
                byte_map.push((orig_start, orig_end));
            }
        }
    }
    let mut ranges = Vec::new();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(&needle) {
        let start_in_lower = offset + pos;
        let end_in_lower = start_in_lower + needle.len();
        if let (Some(&(orig_start, _)), Some(&(_, orig_end))) = (
            byte_map.get(start_in_lower),
            byte_map.get(end_in_lower.saturating_sub(1)),
        ) && orig_start < orig_end
            && haystack.is_char_boundary(orig_start)
            && haystack.is_char_boundary(orig_end)
        {
            ranges.push(orig_start..orig_end);
        }
        offset = end_in_lower;
    }
    ranges
}

const ACTIVITY_CHEVRON_SIZE: Pixels = px(13.);

fn activity_progress(id: ElementId, open: bool, window: &mut Window, cx: &mut App) -> f32 {
    transition(
        (id, "reveal-progress"),
        if open { 1. } else { 0. },
        Transition::new(Duration::from_millis(240)).easing(Easing::EaseInOut),
        window,
        cx,
    )
}

fn activity_panel(
    id: ElementId,
    progress: f32,
    content: Div,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let measured = window.use_keyed_state((id, "height"), cx, |_, _| px(0.));
    let cap = (progress < 1.).then(|| *measured.read(cx) * progress);
    activity_content(content.opacity(0.65 + 0.35 * progress), cap, measured)
}

fn activity_content(content: Div, cap: Option<Pixels>, measured: Entity<Pixels>) -> Div {
    col()
        .min_w_0()
        .when_some(cap, |d, cap| d.max_h(cap).overflow_hidden())
        .on_children_prepainted(move |bounds, window, cx| {
            let height = bounds.first().map_or(px(0.), |b| b.size.height);
            if height != *measured.read(cx) {
                let measured = measured.clone();
                window.on_next_frame(move |_, cx| {
                    measured.update(cx, |value, cx| {
                        *value = height;
                        cx.notify();
                    });
                });
            }
        })
        .child(content.flex_shrink_0())
}

fn activity_branch(content: impl IntoElement, last: bool, cx: &App) -> Div {
    let line = cx.theme().border;
    let spine_left = px(7.);
    let branch_width = px(13.);
    col()
        .relative()
        .min_w_0()
        .pl(spine_left + branch_width)
        .pb_0p5()
        .child(
            div()
                .absolute()
                .left(spine_left)
                .top_0()
                .w(px(1.))
                .bg(line)
                .map(|d| if last { d.h(px(15.)) } else { d.bottom_0() }),
        )
        .child(
            div()
                .absolute()
                .left(spine_left)
                .top(px(14.))
                .w(branch_width)
                .h(px(1.))
                .bg(line),
        )
        .child(content)
}

fn activity_row() -> Div {
    row().w_full().min_w_0().h(px(28.)).gap_2().px_2().text_sm()
}

fn activity_button(id: impl Into<ElementId>) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .h(px(28.))
        .px_0()
        .rounded_md()
}

fn activity_icon(icon: impl Into<Icon>, cx: &App) -> Icon {
    icon.into()
        .with_size(px(15.))
        .text_color(cx.theme().muted_foreground)
}

fn activity_chevron(progress: f32, cx: &App) -> Icon {
    Icon::new(IconName::ChevronRight)
        .rotate(percentage(progress * 0.25))
        .with_size(ACTIVITY_CHEVRON_SIZE)
        .text_color(cx.theme().muted_foreground)
}

pub(super) fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    if seconds < 60 {
        format!("用时 {seconds} 秒")
    } else if seconds < 3600 {
        format!("用时 {} 分 {:02} 秒", seconds / 60, seconds % 60)
    } else {
        format!(
            "用时 {} 小时 {:02} 分 {:02} 秒",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    }
}

fn patch_line(line: &str, cx: &App) -> Div {
    let (fg, bg) = if line.starts_with("+++")
        || line.starts_with("---")
        || line.starts_with("diff --git")
        || line.starts_with("index ")
    {
        (cx.theme().muted_foreground, cx.theme().secondary)
    } else if line.starts_with('+') {
        (
            Surfaces::new(cx).positive,
            Surfaces::new(cx).positive.opacity(0.12),
        )
    } else if line.starts_with('-') {
        (
            Surfaces::new(cx).negative,
            Surfaces::new(cx).negative.opacity(0.12),
        )
    } else if line.starts_with("@@") {
        (cx.theme().ring, cx.theme().ring.opacity(0.12))
    } else {
        (cx.theme().foreground, transparent_black())
    };
    div()
        .h(px(20.))
        .px_3()
        .whitespace_nowrap()
        .overflow_hidden()
        .text_color(fg)
        .bg(bg)
        .child(line.to_owned())
}

fn formatted(value: &Value) -> String {
    value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{value:#}"))
}

enum ToolResult {
    Text(&'static str, String),
    Diff(String, String),
}
impl ToolResult {
    fn from_content(item: ToolCallContent) -> Option<Self> {
        Some(match item {
            ToolCallContent::Content(block) => Self::Text("输出", content(block.content)),
            ToolCallContent::Diff(diff) => {
                let patch = similar::TextDiff::configure()
                    .timeout(std::time::Duration::from_millis(100))
                    .diff_lines(diff.old_text.as_deref().unwrap_or(""), &diff.new_text)
                    .unified_diff()
                    .to_string();
                Self::Diff(diff.path.display().to_string(), patch)
            }
            ToolCallContent::Terminal(t) => Self::Text("终端", t.terminal_id.0.to_string()),
            ToolCallContent::Session(s) => Self::Text("关联会话", s.session_id.0.to_string()),
            _ => return None,
        })
    }
}

fn tool_details(id: &ToolCallId, tool: &Tool, cx: &App) -> impl IntoElement + use<> {
    let mut body = col().min_w_0().gap_1p5().px_2().py_1();
    let section = |key: (&'static str, usize), title: &str, text: String| {
        col()
            .min_w_0()
            .gap_1()
            .child(hint(title.to_owned(), cx).font_weight(FontWeight::SEMIBOLD))
            .child(label(key, text).text_sm())
    };
    if let Some(input) = &tool.input {
        body = body.child(section(("input", 0), "参数", formatted(input)));
    }
    if !tool.locations.is_empty() {
        body = body.child(section(
            ("locations", 0),
            "文件位置",
            tool.locations.join("\n"),
        ));
    }
    for (i, item) in tool.content.iter().enumerate() {
        body = body.child(match item {
            ToolResult::Text(title, text) => section(("content", i), title, text.clone()),
            ToolResult::Diff(path, patch) => col()
                .min_w_0()
                .gap_1()
                .child(hint(format!("文件差异 · {path}"), cx))
                .child(
                    col()
                        .id((SharedString::from(format!("patch-{}", id.0)), i))
                        .role(Role::Document)
                        .aria_label(patch.clone())
                        .font_family(MONO)
                        .text_sm()
                        .children(patch.lines().map(|line| patch_line(line, cx))),
                ),
        });
    }
    if tool.content.is_empty()
        && let Some(output) = &tool.output
    {
        body = body.child(section(("output", 0), "输出", formatted(output)));
    }
    let surfaces = Surfaces::new(cx);
    div()
        .my_1p5()
        .ml(px(31.))
        .mr_2()
        // The inner scroller handles the wheel first, then this wrapper keeps
        // the same event from scrolling the transcript, including at the edges.
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(
            scroll_edges::VerticalScroll::new(
                body.id(SharedString::from(format!("tool-details-{}", id.0))),
            )
            .max_h(px(280.))
            .rounded_md()
            .bg(surfaces.card),
        )
}

#[cfg(test)]
mod tests {
    use super::{Chat, Entry, ReplyKeys, ReplyTiming, ReplyTimings, RoleInChat, ToolResult};
    use agent_client_protocol::v1::schema::{
        Content, SessionId, ToolCall, ToolCallContent, ToolCallId, ToolCallStatus, ToolCallUpdate,
        ToolCallUpdateFields,
    };
    use std::time::Duration;

    #[test]
    fn repeated_acp_replies_restore_their_own_timing() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let session = SessionId::new("original");
        let mut stored = ReplyTimings::load(dir.path(), "task", &session)?;
        let mut keys = ReplyKeys::antigravity();
        let mut chat = Chat {
            reply_keys: ReplyKeys::antigravity(),
            ..Chat::default()
        };
        for elapsed in [2, 5] {
            let prompt = Entry::Message(RoleInChat::User, None, "继续".into(), None);
            let reply = Entry::Message(RoleInChat::Agent, None, "完成".into(), None);
            keys.key(&prompt);
            stored.record(
                keys.key(&reply).unwrap(),
                ReplyTiming {
                    completed_at_ms: 1_700_000_000_000 + elapsed * 1000,
                    elapsed: Duration::from_secs(elapsed as u64),
                },
            )?;
            chat.entries.extend([prompt, reply]);
        }
        chat.mark_acp_history_replies();
        chat.restore_reply_timings(ReplyTimings::load(dir.path(), "task", &session)?);
        for (index, elapsed) in [(1, 2), (3, 5)] {
            let Entry::Message(RoleInChat::Agent, _, _, Some(details)) = &chat.entries[index]
            else {
                panic!("历史回复缺少计时");
            };
            assert_eq!(details.elapsed, Some(Duration::from_secs(elapsed)));
            assert_eq!(
                details.ended_at.unwrap().timestamp(),
                1_700_000_000 + elapsed as i64
            );
        }
        chat.reply_keys = ReplyKeys::antigravity();
        chat.mark_acp_history_replies();
        chat.restore_reply_timings(ReplyTimings::load(
            dir.path(),
            "task",
            &SessionId::new("different"),
        )?);
        assert!(
            matches!(&chat.entries[1], Entry::Message(_, _, _, Some(details)) if details.elapsed.is_none())
        );
        Ok(())
    }

    #[test]
    fn markdown_chunks_with_an_id_span_tools_but_stop_at_the_next_turn() {
        let mut chat = Chat::default();
        let id = Some("answer".to_owned());
        chat.message(RoleInChat::Agent, id.clone(), "**开".into());
        chat.tool_update(ToolCall::new("read", "读取").into());
        chat.message(RoleInChat::Agent, id.clone(), "始**".into());
        chat.message(RoleInChat::User, None, "继续".into());
        chat.message(RoleInChat::Agent, id, "第二轮".into());
        assert!(
            matches!(&chat.entries[..], [Entry::Message(_, _, first, _), Entry::Tools { .. }, Entry::Message(RoleInChat::User, ..), Entry::Message(_, _, second, _)] if first == "**开始**" && second == "第二轮")
        );
    }

    #[test]
    fn partial_tool_updates_replace_content_without_losing_sibling_calls_or_ui_state() {
        let mut chat = Chat::default();
        let id = ToolCallId::new("first");
        chat.tool_update(ToolCallUpdate::new(
            id.clone(),
            ToolCallUpdateFields::new()
                .title("读取")
                .raw_input(serde_json::json!({"n": 2})),
        ));
        chat.tool_update(ToolCall::new("second", "读取").into());
        chat.tools.get_mut(&id).unwrap().expanded = true;
        for text in ["正在读取", "读完"] {
            chat.tool_update(ToolCallUpdate::new(
                id.clone(),
                ToolCallUpdateFields::new()
                    .content(vec![ToolCallContent::Content(Content::new(text))]),
            ));
        }
        chat.tool_update(ToolCallUpdate::new(
            id.clone(),
            ToolCallUpdateFields::new().status(ToolCallStatus::Completed),
        ));
        assert!(
            matches!(&chat.entries[..], [Entry::Tools { ids, .. }] if ids == &[id.clone(), ToolCallId::new("second")])
        );
        let tool = &chat.tools[&id];
        assert_eq!(tool.status, ToolCallStatus::Completed);
        assert!(tool.expanded);
        assert_eq!(tool.input, Some(serde_json::json!({"n": 2})));
        assert!(matches!(&tool.content[..], [ToolResult::Text(_, text)] if text == "读完"));
    }

    #[test]
    fn thought_chunks_keep_their_expansion_and_order_across_tool_calls() {
        let mut chat = Chat::default();
        let id = Some("thought".into());
        chat.message(RoleInChat::Thought, id.clone(), "第一段".into());
        chat.tool_update(ToolCall::new("read", "读取").into());
        if let Entry::Thought { expanded, .. } = &mut chat.entries[0] {
            *expanded = true;
        }
        chat.message(RoleInChat::Thought, id, "第二段".into());
        chat.message(RoleInChat::Thought, None, "另一段思考".into());
        assert!(matches!(&chat.entries[..], [
            Entry::Thought { text, expanded: true, .. }, Entry::Tools { .. },
            Entry::Thought { expanded: false, .. },
        ] if text == "第一段第二段"));
    }

    #[test]
    fn searches_transcript_rows_across_messages_thoughts_and_tools() {
        let mut chat = Chat::default();
        chat.message(RoleInChat::User, None, "Hello World".into());
        chat.message(RoleInChat::Thought, None, "checking cargo".into());
        chat.tool_update(ToolCall::new("t1", "Run cargo test").into());
        chat.message(RoleInChat::Agent, None, "All done!".into());
        chat.transcript.sync(&chat.entries, false);

        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "hello"),
            vec![0]
        );
        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "CARGO"),
            vec![1]
        );
        assert_eq!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "done"),
            vec![2]
        );
        assert!(
            chat.transcript
                .search_rows(&chat.entries, &chat.tools, "   ")
                .is_empty()
        );

        assert!(chat.transcript.list.is_following_tail());
        chat.transcript.scroll_to_row(0);
        assert!(!chat.transcript.list.is_following_tail());
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 0);
        chat.transcript.scroll_to_row(2);
        assert!(!chat.transcript.list.is_following_tail());
        assert_eq!(chat.transcript.list.logical_scroll_top().item_ix, 2);
    }

    #[test]
    fn finds_case_insensitive_unicode_match_ranges() {
        let ranges = super::find_match_ranges("PNG 解码与 base64 解码测试", "解码");
        assert_eq!(ranges.len(), 2);
        assert_eq!(&"PNG 解码与 base64 解码测试"[ranges[0].clone()], "解码");
        assert_eq!(&"PNG 解码与 base64 解码测试"[ranges[1].clone()], "解码");

        let ascii = super::find_match_ranges("Cargo clippy and CARGO test", "cargo");
        assert_eq!(ascii, vec![0..5, 17..22]);

        // Multi-byte lowercase expansion (Turkish İ -> i + combining dot) must stay on UTF-8 char boundaries.
        let turkish = "İstanbul test";
        let t_ranges = super::find_match_ranges(turkish, "test");
        assert_eq!(t_ranges.len(), 1);
        assert_eq!(&turkish[t_ranges[0].clone()], "test");
    }
}
