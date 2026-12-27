use crate::{agent::Agent, store::Library};
use anyhow::Result;
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;
use yi_session::{MessageQueues, Phase, Session};

#[derive(Default)]
pub struct SessionState<'a> {
    pub core: Option<&'a Session>,
    pub rejoining: bool,
    pub active_turn: bool,
    pub can_steer: bool,
    pub active_turn_id: Option<Uuid>,
    pub configuring: bool,
    pub has_error: bool,
    pub helper_finished: bool,
}

pub fn pending_dispatches<'a>(
    queues: &MessageQueues,
    library: &Library,
    can_use: impl Fn(Agent) -> bool,
    state: impl Fn(&str) -> SessionState<'a>,
) -> Vec<String> {
    queues
        .pending_callbacks()
        .filter(|task| task.should_resume(queues))
        .filter_map(|task| {
            let slug = &task.session_id;
            let (_, _, session) = library.session_workspace(slug)?;
            let chat = state(slug);
            if session.archived
                || !can_use(session.agent)
                || chat.rejoining
                || chat.active_turn
                || chat.core.is_some_and(|core| {
                    core.phase.is_running() || core.replies.contains(task.message_id)
                })
            {
                return None;
            }
            Some(slug.clone())
        })
        .collect()
}

pub struct CallbackSession<'a> {
    pub core: &'a mut Session,
    pub model: Option<&'a str>,
    pub startup_error: Option<&'a str>,
}

pub fn save_callback_results<C>(
    queues: &mut MessageQueues,
    background: &BTreeMap<String, Uuid>,
    chats: &mut HashMap<String, C>,
    mut session: impl FnMut(&mut C) -> Option<CallbackSession<'_>>,
) -> Result<()> {
    for slug in queues.in_flight_sessions() {
        if background.contains_key(&slug) {
            continue;
        }
        for id in queues.in_flight_notification_ids(&slug) {
            let action = match chats.get_mut(&slug).and_then(&mut session) {
                Some(chat) => {
                    if chat.core.replies.is_awaiting_steer(id) {
                        None
                    } else if chat.core.replies.is_failed_steer(id) {
                        chat.core.discard_steer_attempt(id);
                        Some(false)
                    } else if chat.core.replies.contains(id) {
                        Some(true)
                    } else if chat.core.phase.is_running() || chat.core.phase.is_opening() {
                        None
                    } else {
                        Some(false)
                    }
                }
                None => Some(false),
            };
            match action {
                Some(true) => {
                    queues.confirm_notification(&slug, id)?;
                }
                Some(false) => {
                    queues.reject_notification(&slug, id)?;
                }
                None => {}
            }
        }
    }
    let results = queues
        .pending_callbacks()
        .filter(|task| !background.contains_key(&task.session_id))
        .filter_map(|task| {
            // 已出队的消息要等 Worker 回放回执后才能判断是否取消。
            let result = match chats.get_mut(&task.session_id) {
                Some(chat) => {
                    let chat = session(chat)?;
                    task.completion(queues, Some(chat.core), chat.model, chat.startup_error)
                }
                None => task.completion(queues, None, None, None),
            }?;
            Some((task.message_id, result))
        })
        .collect();
    queues.complete_callbacks(results)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Notification {
    Open,
    Resume,
    Steer(Uuid),
}

impl SessionState<'_> {
    pub fn notification(&self) -> Option<Notification> {
        if self.rejoining || self.active_turn || self.configuring {
            return None;
        }
        match self.core {
            None => Some(Notification::Open),
            Some(core) if core.phase == Phase::Offline && !self.has_error => {
                Some(Notification::Open)
            }
            Some(core) if core.can_receive_notification() => Some(Notification::Resume),
            _ => None,
        }
    }

    pub fn steer_notification(&self, queues: &MessageQueues, slug: &str) -> Option<Notification> {
        if self.rejoining || self.configuring || !self.can_steer {
            return None;
        }
        let id = queues.steerable_notification(slug, self.active_turn_id)?;
        Some(Notification::Steer(id))
    }
}

pub fn notifications<'a>(
    queues: &MessageQueues,
    library: &Library,
    can_use: impl Fn(Agent) -> bool,
    state: impl Fn(&str) -> SessionState<'a>,
) -> Vec<(String, Notification)> {
    let mut actions: Vec<(String, Notification)> = queues
        .ready_notifications()
        .into_iter()
        .filter_map(|slug| {
            let (_, _, session) = library.session_workspace(&slug)?;
            if !session.is_open() || !can_use(session.agent) {
                return None;
            }
            let action = state(&slug).notification()?;
            Some((slug, action))
        })
        .collect();
    for slug in queues.steerable_notifications() {
        if actions.iter().any(|(existing, _)| existing == &slug) {
            continue;
        }
        let Some((_, _, session)) = library.session_workspace(&slug) else {
            continue;
        };
        if !session.is_open() || !can_use(session.agent) {
            continue;
        }
        if let Some(action) = state(&slug).steer_notification(queues, &slug) {
            actions.push((slug, action));
        }
    }
    actions
}
