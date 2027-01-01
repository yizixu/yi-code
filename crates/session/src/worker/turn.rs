use super::{Delivery, Record};
use crate::question::Question;
use crate::{Event, Phase, ReplyOutcome, Session};
use agent_client_protocol::v1::schema::{ContentBlock, MessageId, SessionUpdate};
use std::{mem, sync::Arc};

/// State changes that need a frontend reaction in addition to rendering the record.
pub enum Effect {
    None,
    Permission,
    Question(Arc<Question>),
    Steer(Option<uuid::Uuid>, SteerOutcome),
    Finished(ReplyOutcome),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SteerOutcome {
    Accepted,
    Cancelled,
    Rejected(String),
}

impl Session {
    pub fn delivery_phase(&self, delivery: &Delivery) -> &Phase {
        if delivery.previous {
            &self.replay_phase
        } else {
            &self.phase
        }
    }

    /// Use the host's existing transcript for receipts. No second copy of the stream is needed.
    pub fn apply<'a>(
        &mut self,
        delivery: &Delivery,
        replies: impl DoubleEndedIterator<Item = &'a str> + Clone,
    ) -> Effect {
        if !delivery.previous {
            return self.apply_record(&delivery.record, replies);
        }
        // Completed turns must never surface historical approvals or questions as pending.
        if matches!(
            delivery.record,
            Record::Event(Event::Permission(..) | Event::Question(..))
        ) {
            return Effect::None;
        }
        // Historical turns have a private phase. Never make a replaying session sendable.
        self.phase = mem::take(&mut self.replay_phase);
        let effect = self.apply_record(&delivery.record, replies);
        self.replay_phase = mem::replace(&mut self.phase, Phase::Connecting);
        effect
    }

    fn apply_record<'a>(
        &mut self,
        record: &Record,
        replies: impl DoubleEndedIterator<Item = &'a str> + Clone,
    ) -> Effect {
        match record {
            Record::Posted(post) => {
                if post.steer.is_none() {
                    self.phase = Phase::Prompting;
                }
                if self.phase.is_running()
                    && let Some(id) = post.message
                {
                    self.record_message(id, post.steer);
                }
            }
            Record::Cancelling if self.phase == Phase::Prompting => self.cancelling(),
            Record::Idle | Record::Event(Event::Ready(..)) => self.phase = Phase::Idle,
            Record::Event(Event::SteerResult(entry, result)) => {
                let outcome = match result {
                    Ok(()) => SteerOutcome::Accepted,
                    Err(error)
                        if self.phase == Phase::Cancelling || is_turn_cancelled_error(error) =>
                    {
                        SteerOutcome::Cancelled
                    }
                    Err(error) => {
                        let id = self.reject_steer(*entry, error);
                        return Effect::Steer(id, SteerOutcome::Rejected(error.clone()));
                    }
                };
                let id = self.replies.confirm_steer(*entry, None);
                return Effect::Steer(id, outcome);
            }
            Record::Event(Event::Permission(token, request)) => {
                if self.request_permission(*token, request.clone()) {
                    return Effect::Permission;
                }
            }
            Record::Event(Event::PermissionClosed(token)) => self.close_permission(*token),
            Record::Event(Event::Question(token, question)) => {
                if let Some(question) = self.ask(*token, question.clone()) {
                    return Effect::Question(question);
                }
            }
            Record::Event(Event::QuestionClosed(token)) => self.close_question(*token),
            Record::Finished(event, _) | Record::Event(event) => {
                let outcome = match event {
                    Event::End(reason) if self.phase.is_running() => {
                        let last = replies.clone().rfind(|text| !text.trim().is_empty());
                        ReplyOutcome::from_stop(*reason, self.phase == Phase::Cancelling, last)
                    }
                    Event::PromptError(error) => ReplyOutcome::Failed(error.clone()),
                    Event::Disconnected(error) => ReplyOutcome::Disconnected(error.clone()),
                    _ => return Effect::None,
                };
                self.finish(replies, outcome.clone());
                return Effect::Finished(outcome);
            }
            Record::Cancelling | Record::Detached => {}
        }
        Effect::None
    }
}

fn is_turn_cancelled_error(error: &str) -> bool {
    error == "本轮已取消"
        || matches!(
            error.trim().to_ascii_lowercase().as_str(),
            "turn cancelled"
                | "turn canceled"
                | "turn was cancelled"
                | "turn was canceled"
                | "this turn was cancelled"
                | "this turn was canceled"
                | "current turn cancelled"
                | "current turn canceled"
                | "current turn was cancelled"
                | "current turn was canceled"
                | "the turn was cancelled"
                | "the turn was canceled"
        )
}

/// Text-only hosts can collect replies here instead of maintaining a rich transcript.
#[derive(Default)]
pub struct Turn {
    pub last_error: Option<String>,
    pub finished: Option<(ReplyOutcome, Vec<String>)>,
    pub steer_results: Vec<(Option<uuid::Uuid>, SteerOutcome)>,
    replies: Vec<(Option<MessageId>, String)>,
    continuing_anonymous: bool,
}

impl Turn {
    pub fn replies(&self) -> impl DoubleEndedIterator<Item = &str> + Clone {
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
        let effect = core.apply(&delivery, self.replies());
        if let Effect::Steer(id, outcome) = effect {
            self.steer_results.push((id, outcome));
            return false;
        }
        if let Effect::Finished(outcome) = effect {
            let advance = !delivery.previous
                && matches!(delivery.record, Record::Finished(..))
                && outcome == ReplyOutcome::Completed;
            self.last_error = outcome.status().1.map(str::to_owned);
            self.finished = Some((
                outcome,
                self.replies.drain(..).map(|(_, text)| text).collect(),
            ));
            self.continuing_anonymous = false;
            return advance;
        }
        let running = core.delivery_phase(&delivery).is_running();
        match delivery.record {
            Record::Posted(post) => {
                if post.steer.is_none() {
                    self.last_error = None;
                }
                self.continuing_anonymous = false;
            }
            Record::Event(Event::Ready(..)) => return !delivery.previous,
            Record::Event(Event::Update(update)) if running => self.update(*update),
            _ => {}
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
                avg_tokens_per_sec: None,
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
    fn rejected_steer_cannot_cancel_the_original_turn() {
        let mut core = Session::new(Phase::Idle);
        let mut turn = Turn::default();
        let prompt = Uuid::new_v4();
        let steer = Uuid::new_v4();
        for record in [
            posted(prompt, None),
            posted(steer, Some(1)),
            Record::Event(Event::SteerResult(1, Err("拒绝".into()))),
        ] {
            assert!(!turn.apply(&mut core, live(record)));
        }
        assert_eq!(core.active_messages(), &[prompt]);
        assert!(core.check_cancel(Some(steer)).is_err());
        assert!(core.check_cancel(Some(prompt)).is_ok());
        let failed = core.reply_status("s", steer).unwrap();
        assert_eq!(failed["error"], "拒绝");
        turn.apply(&mut core, live(chunk("a", "完成")));
        assert!(turn.apply(&mut core, live(end())));
        assert_eq!(
            core.reply_status("s", prompt).unwrap()["replies"],
            json!(["完成"])
        );
        assert_eq!(core.reply_status("s", steer).unwrap(), failed);
    }

    #[test]
    fn cancelled_steer_keeps_the_turn_receipt_across_replay() {
        let mut session = Session::new(Phase::Connecting);
        let mut turn = Turn::default();
        let prompt = Uuid::new_v4();
        let steer = Uuid::new_v4();
        for record in [
            posted(prompt, None),
            posted(steer, Some(1)),
            chunk("a", "部分回复"),
            Record::Cancelling,
            Record::Event(Event::SteerResult(1, Err("请求中止".into()))),
            end(),
        ] {
            assert!(!turn.apply(
                &mut session,
                Delivery {
                    record,
                    previous: true
                }
            ));
            assert_eq!(session.phase, Phase::Connecting);
        }
        for message in [prompt, steer] {
            let receipt = session.reply_status("s", message).unwrap();
            assert_eq!(receipt["state"], "cancelled");
            assert_eq!(receipt["replies"], json!(["部分回复"]));
        }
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
