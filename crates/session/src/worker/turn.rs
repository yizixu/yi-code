use super::{Delivery, Record};
use crate::{Event, Phase, ReplyOutcome, Session};
use agent_client_protocol::v1::schema::{ContentBlock, MessageId, SessionUpdate};
use std::mem;

/// Collects worker replies for one session. Live input goes through [Session::submit].
#[derive(Default)]
pub struct Turn {
    pub last_error: Option<String>,
    pub finished: Option<(ReplyOutcome, Vec<String>)>,
    replay_phase: Phase,
    replies: Vec<(Option<MessageId>, String)>,
    continuing_anonymous: bool,
}

impl Turn {
    pub fn replies(&self) -> impl Iterator<Item = &str> {
        self.replies.iter().map(|(_, text)| text.as_str())
    }

    pub fn reply_text(&self) -> String {
        self.replies()
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// Only a live Ready or a successfully finished live turn can advance the queue.
    pub fn apply(&mut self, core: &mut Session, delivery: Delivery) -> bool {
        if !delivery.previous {
            return self.apply_record(core, delivery.record);
        }

        // Rebuild receipts using the same transitions while the host stays Connecting.
        core.phase = mem::take(&mut self.replay_phase);
        self.apply_record(core, delivery.record);
        self.replay_phase = mem::replace(&mut core.phase, Phase::Connecting);
        false
    }

    fn apply_record(&mut self, core: &mut Session, record: Record) -> bool {
        let finished = matches!(record, Record::Finished(..));
        match record {
            Record::Posted(post) => {
                if post.steer.is_none() {
                    self.last_error = None;
                    core.phase = Phase::Prompting;
                }
                self.continuing_anonymous = false;
                if let Some(id) = post.message {
                    core.record_message(id, post.steer);
                }
            }
            Record::Cancelling if core.phase == Phase::Prompting => core.cancelling(),
            Record::Idle => core.phase = Phase::Idle,
            Record::Event(Event::Ready(..)) => {
                core.phase = Phase::Idle;
                return true;
            }
            Record::Event(Event::Update(update)) if core.phase.is_running() => self.update(*update),
            Record::Event(Event::SteerResult(entry, result)) => {
                core.replies.confirm_steer(entry, result.err().as_deref());
            }
            Record::Event(Event::Permission(token, request)) => {
                core.request_permission(token, request);
            }
            Record::Event(Event::PermissionClosed(token)) => core.close_permission(token),
            Record::Event(Event::Question(token, question)) => {
                core.ask(token, question);
            }
            Record::Event(Event::QuestionClosed(token)) => core.close_question(token),
            Record::Finished(event, _) | Record::Event(event) => {
                let outcome = match event {
                    Event::End(reason) if core.phase.is_running() => {
                        let last = self
                            .replies
                            .iter()
                            .rev()
                            .map(|(_, text)| text.as_str())
                            .find(|text| !text.trim().is_empty());
                        ReplyOutcome::from_stop(reason, core.phase == Phase::Cancelling, last)
                    }
                    Event::PromptError(error) => ReplyOutcome::Failed(error),
                    Event::Disconnected(error) => ReplyOutcome::Disconnected(error),
                    _ => return false,
                };
                let advance = finished && outcome == ReplyOutcome::Completed;
                self.last_error = outcome.status().1.map(str::to_owned);
                core.finish(self.replies(), outcome.clone());
                self.finished = Some((
                    outcome,
                    self.replies.drain(..).map(|(_, text)| text).collect(),
                ));
                self.continuing_anonymous = false;
                return advance;
            }
            Record::Cancelling | Record::Detached => {}
        }
        false
    }

    fn update(&mut self, update: SessionUpdate) {
        let chunk = match update {
            SessionUpdate::AgentMessageChunk(chunk) => chunk,
            SessionUpdate::UserMessageChunk(_)
            | SessionUpdate::AgentThoughtChunk(_)
            | SessionUpdate::ToolCall(_)
            | SessionUpdate::ToolCallUpdate(_) => {
                self.continuing_anonymous = false;
                return;
            }
            _ => return,
        };
        let ContentBlock::Text(text) = chunk.content else {
            return;
        };
        if text.text.is_empty() {
            return;
        }
        // Named replies may span tool calls and intervening messages.
        let previous = if chunk.message_id.is_some() {
            self.replies
                .iter_mut()
                .rev()
                .find(|(id, _)| *id == chunk.message_id)
        } else if self.continuing_anonymous {
            self.replies.last_mut()
        } else {
            None
        };
        self.continuing_anonymous = chunk.message_id.is_none();
        if let Some((_, body)) = previous {
            body.push_str(&text.text);
        } else {
            self.replies.push((chunk.message_id, text.text));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Input, Restore, SavedSession,
        worker::{Posted, ReplyTiming},
    };
    use agent_client_protocol::v1::schema::{ContentChunk, SessionId, StopReason};
    use serde_json::json;
    use uuid::Uuid;

    fn ready() -> Record {
        Record::Event(Event::Ready(
            SavedSession {
                id: SessionId::new("session"),
                cwd: Default::default(),
            },
            Restore::Load,
            None,
        ))
    }

    fn posted(id: Uuid, steer: Option<usize>) -> Record {
        Record::Posted(Posted {
            display: "检查".into(),
            notification: false,
            images: vec![],
            message: Some(id),
            group: None,
            steer,
            at: chrono::Utc::now(),
        })
    }

    fn chunk(id: &'static str, text: &'static str) -> Record {
        Record::Event(Event::Update(Box::new(SessionUpdate::AgentMessageChunk(
            ContentChunk::new(text.into()).message_id(id),
        ))))
    }

    fn end() -> Record {
        Record::Finished(
            Event::End(StopReason::EndTurn),
            ReplyTiming {
                completed_at_ms: 1,
                elapsed: Default::default(),
            },
        )
    }

    fn live(record: Record) -> Delivery {
        Delivery {
            record,
            previous: false,
        }
    }

    #[test]
    fn replay_restores_receipts_without_advancing_even_when_parked() {
        let mut turn = Turn::default();
        let mut core = Session::new(Phase::Connecting);
        let id = Uuid::new_v4();
        let steer = Uuid::new_v4();
        for record in [
            ready(),
            posted(id, None),
            chunk("a", "前"),
            posted(steer, Some(2)),
            chunk("b", "另一个回复"),
            chunk("a", "后"),
            end(),
            Record::Event(Event::SteerResult(2, Err("拒绝".into()))),
        ] {
            assert!(!turn.apply(
                &mut core,
                Delivery {
                    record,
                    previous: true
                }
            ));
            assert_eq!(core.phase, Phase::Connecting);
        }
        assert!(!turn.apply(&mut core, live(Record::Idle)));
        assert_eq!(core.phase, Phase::Idle);
        assert_eq!(
            core.reply_status("s", id).unwrap()["replies"],
            json!(["前后", "另一个回复"])
        );
        assert_eq!(core.reply_status("s", steer).unwrap()["error"], "拒绝");
    }

    #[test]
    fn live_turns_clear_text_and_only_advance_on_success() -> anyhow::Result<()> {
        let mut turn = Turn::default();
        let mut core = Session::new(Phase::Connecting);
        assert!(turn.apply(&mut core, live(ready())));
        for (text, advance) in [("网络中断", false), ("已完成", true)] {
            let id = Uuid::new_v4();
            assert!(core.submit(
                Input::Prompt("检查".into(), Default::default()),
                Some(id),
                |_| Ok(())
            )?);
            assert!(!turn.apply(&mut core, live(chunk("a", text))));
            assert_eq!(turn.apply(&mut core, live(end())), advance);
            assert_eq!(
                core.reply_status("s", id).unwrap()["replies"],
                json!([text])
            );
        }
        Ok(())
    }

    #[test]
    fn rejoined_turn_honors_cancellation_and_transport_loss() {
        let mut turn = Turn::default();
        let mut core = Session::new(Phase::Connecting);
        let id = Uuid::new_v4();
        assert!(!turn.apply(&mut core, live(posted(id, None))));
        assert!(!turn.apply(&mut core, live(Record::Cancelling)));
        assert!(!turn.apply(&mut core, live(end())));
        assert_eq!(core.reply_status("s", id).unwrap()["state"], "cancelled");

        let next = Uuid::new_v4();
        assert!(!turn.apply(&mut core, live(posted(next, None))));
        let lost = Record::Event(Event::Disconnected("断线".into()));
        assert!(!turn.apply(&mut core, live(lost)));
        assert_eq!(core.phase, Phase::Offline);
        assert_eq!(core.reply_status("s", next).unwrap()["error"], "断线");
    }
}
