use super::{
    Entry, ForkSeed, MessageDetails, ReplyKeys, RoleInChat, Tool, attachments, content,
    parse_fork_context_message, plan, transcript,
};
use crate::{acp, agent::Agent, store::ReplyTimings};
use agent_client_protocol::v1::schema::{ContentBlock, SessionUpdate, ToolCallId, ToolCallStatus};
use std::{collections::HashMap, path::Path, time::Duration};

/// Pure `Send` staging buffer for cold session history replay.
///
/// All expensive replay work (`similar::TextDiff` in `tool_update`, image decoding in
/// `UserMessageChunk`, `ReplyTimings::load` and persisted PNG decoding) runs on a
/// background thread inside `ReplayBuffer` so the GPUI UI thread stays completely free
/// for loading animations and user interaction during recovery.
#[derive(Default)]
pub(super) struct ReplayBuffer {
    pub(super) entries: Vec<Entry>,
    pub(super) tools: HashMap<ToolCallId, Tool>,
    pub(super) turn_timings: HashMap<usize, MessageDetails>,
    pub(super) plan: plan::PlanState,
    pub(super) usage: acp::ContextUsage,
    pub(super) fork_context: Option<ForkSeed>,
    pub(super) last_activity_at: Option<chrono::DateTime<chrono::Local>>,
    pub(super) reply_keys: ReplyKeys,
    pub(super) reply_timings: Option<ReplyTimings>,
    pub(super) timing_error: Option<String>,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<ReplayBuffer>();
};

impl ReplayBuffer {
    pub(super) fn apply_update(&mut self, update: SessionUpdate) {
        if let SessionUpdate::UsageUpdate(update) = update {
            self.usage.merge(acp::ContextUsage {
                context_used: Some(update.used),
                context_size: Some(update.size),
                total: None,
                last: None,
                cost_amount: update.cost.as_ref().map(|cost| cost.amount),
                cost_currency: update.cost.map(|cost| cost.currency),
            });
            return;
        }
        if let SessionUpdate::Plan(plan) = update {
            self.plan.apply_plan_at(plan, Some(self.entries.len()));
            return;
        }
        if let SessionUpdate::PlanUpdate(plan_update) = update {
            self.plan
                .apply_plan_update_at(plan_update, Some(self.entries.len()));
            return;
        }
        if let SessionUpdate::PlanRemoved(removed) = update {
            self.plan.apply_plan_removed(removed);
            return;
        }
        match update {
            SessionUpdate::UserMessageChunk(chunk) => {
                let id = chunk.message_id.map(|id| id.0.to_string());
                match chunk.content {
                    ContentBlock::Image(image) => {
                        if let Some((attachment, render)) =
                            attachments::read_message_image(image.mime_type, image.data)
                        {
                            transcript::apply_user_image(&mut self.entries, id, attachment, render);
                        } else {
                            transcript::apply_message(
                                &mut self.entries,
                                true,
                                RoleInChat::User,
                                id,
                                "［非文本内容］".into(),
                            );
                        }
                    }
                    ContentBlock::ResourceLink(link) => {
                        let is_image_link = link
                            .mime_type
                            .as_deref()
                            .is_some_and(|mime| mime.starts_with("image/"))
                            || image::ImageFormat::from_path(&link.uri).is_ok();
                        if is_image_link
                            && let Ok(url) = url::Url::parse(&link.uri)
                            && let Ok(path) = url.to_file_path()
                            && let Some((attachment, render)) =
                                attachments::load_message_image(&path)
                        {
                            transcript::apply_user_image(&mut self.entries, id, attachment, render);
                        } else {
                            transcript::apply_message(
                                &mut self.entries,
                                true,
                                RoleInChat::User,
                                id,
                                content(ContentBlock::ResourceLink(link)),
                            );
                        }
                    }
                    other => {
                        transcript::apply_message(
                            &mut self.entries,
                            true,
                            RoleInChat::User,
                            id,
                            content(other),
                        );
                    }
                }
            }
            SessionUpdate::AgentMessageChunk(chunk) => {
                let text = content(chunk.content);
                transcript::apply_message(
                    &mut self.entries,
                    true,
                    RoleInChat::Agent,
                    chunk.message_id.map(|id| id.0.to_string()),
                    text,
                );
            }
            SessionUpdate::AgentThoughtChunk(chunk) => {
                transcript::apply_message(
                    &mut self.entries,
                    true,
                    RoleInChat::Thought,
                    chunk.message_id.map(|id| id.0.to_string()),
                    content(chunk.content),
                );
            }
            SessionUpdate::ToolCall(call) => transcript::apply_tool_update(
                &mut self.entries,
                &mut self.tools,
                &mut self.plan,
                call.into(),
            ),
            SessionUpdate::ToolCallUpdate(update) => transcript::apply_tool_update(
                &mut self.entries,
                &mut self.tools,
                &mut self.plan,
                update,
            ),
            _ => {}
        }
    }

    pub(super) fn apply_history_reply(
        &mut self,
        id: String,
        completed_at: Option<chrono::DateTime<chrono::Utc>>,
        elapsed: Option<Duration>,
    ) {
        if let Some(Entry::Message(_, _, _, details)) = self.entries.iter_mut().rev().find(
            |entry| matches!(entry, Entry::Message(RoleInChat::Agent, Some(key), ..) if *key == id),
        ) {
            *details = Some(MessageDetails {
                ended_at: completed_at.map(|time| time.with_timezone(&chrono::Local)),
                elapsed,
                steer: None,
                ..MessageDetails::default()
            });
        }
    }

    pub(super) fn strip_fork_context(&mut self) {
        for entry in &mut self.entries {
            if let Entry::Message(RoleInChat::User, _, text, _) = entry {
                if let Some((fork, clean_prompt)) = parse_fork_context_message(text) {
                    self.fork_context = Some(fork);
                    *text = clean_prompt;
                }
                break;
            }
        }
    }

    /// Runs post-replay timing & image restoration off the UI thread when `Event::Ready` arrives.
    pub(super) fn finalize_ready(
        &mut self,
        slug: &str,
        session: &acp::SavedSession,
        restore: acp::Restore,
        agent: Agent,
        reply_timing_dir: Option<&Path>,
    ) {
        self.strip_fork_context();
        for tool in self.tools.values_mut() {
            if matches!(
                tool.status,
                ToolCallStatus::Pending | ToolCallStatus::InProgress
            ) {
                tool.interrupted.get_or_insert("已中断");
            }
        }
        if restore == acp::Restore::Load {
            if agent != Agent::CodexChat {
                transcript::mark_history_replies(&mut self.entries);
                self.reply_keys = ReplyKeys::antigravity();
            }
            if let Some(dir) = reply_timing_dir {
                match ReplyTimings::load(dir, slug, &session.id) {
                    Ok(timings) => {
                        self.turn_timings.clear();
                        transcript::apply_timings_into(
                            &mut self.entries,
                            &mut self.turn_timings,
                            &mut self.reply_keys,
                            &mut self.last_activity_at,
                            &timings,
                        );
                        self.reply_timings = Some(timings);
                    }
                    Err(error) => self.timing_error = Some(format!("{error:#}")),
                }
            }
        } else if restore == acp::Restore::Resume {
            if agent != Agent::CodexChat {
                self.reply_keys = ReplyKeys::antigravity();
            }
            if let Some(dir) = reply_timing_dir {
                match ReplyTimings::load(dir, slug, &session.id) {
                    Ok(timings) => self.reply_timings = Some(timings),
                    Err(error) => self.timing_error = Some(format!("{error:#}")),
                }
            }
        }
    }
}
