use super::*;
use crate::collaboration::{
    CallbackSession, Notification, notifications, pending_dispatches, save_callback_results,
};
use crate::{
    agent::Agent,
    store::{SessionLaunch, Store},
};
use std::collections::{BTreeMap, HashMap};
use uuid::Uuid;
use yi_session::{Batch, CallbackRequest, ReplyOutcome, Session, TaskState};

fn callback(core: &mut Session) -> Option<CallbackSession<'_>> {
    Some(CallbackSession {
        core,
        model: Some("模型"),
        startup_error: None,
    })
}

#[test]
fn handoff_keeps_batch_and_archived_receipts_by_message_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path().to_owned())?;
    store.create_session(
        "scratch",
        "source".into(),
        "发起人".into(),
        Agent::CodexChat,
        SessionLaunch::Active,
    )?;
    let mut queues = store.open_message_queues()?;
    let mut ids = Vec::new();
    for slug in ["first", "second"] {
        store.create_session(
            "scratch",
            slug.into(),
            slug.into(),
            Agent::CodexChat,
            SessionLaunch::Helper {
                parent: "source".into(),
                allow_delegation: false,
                side_chat: true,
            },
        )?;
        let (id, _) = queues.dispatch(
            slug,
            slug.into(),
            Default::default(),
            Some(CallbackRequest {
                source: "source".into(),
                batch: Some("验收".into()),
                resume: true,
            }),
        )?;
        ids.push(id);
    }
    let receipt = queues.close_batch("source", "验收")?;
    let mut background = BTreeMap::from([("second".to_owned(), Uuid::new_v4())]);
    let pending = pending_dispatches(
        &queues,
        &store.library,
        |_| true,
        |slug| SessionState {
            rejoining: background.contains_key(slug),
            ..Default::default()
        },
    );
    assert_eq!(pending, ["first"]);
    queues.remove("first", ids[0])?;
    queues.remove("second", ids[1])?;

    let mut chats = HashMap::new();
    for (index, slug) in ["first", "second"].into_iter().enumerate() {
        let mut queues = store.open_message_queues()?;
        if background.remove(slug).is_some() {
            // 无窗口宿主已接入 Worker，仍在回放历史，尚未收到这条消息的回执。
            chats.insert(slug.to_owned(), Session::new(Phase::Connecting));
            save_callback_results(&mut queues, &background, &mut chats, |_| None)?;
            assert!(queues.has_target(slug));
        }
        let mut core = Session::new(Phase::Prompting);
        core.record_message(ids[index], None);
        core.finish(["第一段", slug], ReplyOutcome::Completed);
        let expected = core.reply_status(slug, ids[index]).unwrap();
        let state = SessionState {
            core: Some(&core),
            ..Default::default()
        };
        assert_eq!(
            state.archive_blocker(slug, Some(&queues), || false),
            Some("有待处理的协作任务")
        );
        chats.insert(slug.to_owned(), core);
        save_callback_results(&mut queues, &background, &mut chats, callback)?;
        if index == 0 {
            assert!(queues.has_target("second"));
            assert!(queues.get("source").is_none());
        }
        let (slugs, results) = finished_helpers(
            &store.library,
            &queues,
            |slug| {
                Some(SessionState {
                    core: chats.get(slug),
                    helper_finished: true,
                    ..Default::default()
                })
            },
            |_| false,
            |slug, limit| {
                assert_eq!(limit, MAX_MESSAGES);
                vec![json!({"role": "assistant", "text": slug})]
            },
        );
        assert_eq!(slugs, [slug]);
        store.archive_sessions(&slugs, true, &results)?;
        chats.remove(slug);
        let saved = HelperResult::load(root.path(), slug)?;
        assert_eq!(saved.replies[&ids[index]], expected);
        assert_eq!(saved.messages[0]["text"], slug);
    }
    let mut queues = store.open_message_queues()?;
    save_callback_results(&mut queues, &background, &mut chats, callback)?;
    let queue = queues.get("source").unwrap();
    assert_eq!(queue.len(), 1);
    let batch = Batch::from_notification("source", &queue[0].text).unwrap();
    assert_eq!(json!(batch.id), receipt["notification_id"]);
    assert_eq!(batch.tasks.len(), ids.len());
    for (task, id) in batch.tasks.iter().zip(ids) {
        assert_eq!(task.message_id, id);
        let result = task.result.as_ref().unwrap();
        assert_eq!(result.state, TaskState::Completed);
        assert_eq!(result.model.as_deref(), Some("模型"));
        assert_eq!(result.summary, task.session_id);
    }
    let ready = notifications(
        &queues,
        &store.library,
        |_| true,
        |_| SessionState::default(),
    );
    assert_eq!(ready, [("source".to_owned(), Notification::Open)]);
    store.archive("source", true)?;
    assert!(
        notifications(
            &queues,
            &store.library,
            |_| true,
            |_| SessionState::default()
        )
        .is_empty()
    );
    assert!(queues.notification_first("source"));
    Ok(())
}

#[test]
fn notification_waits_for_replay_configuration_and_active_turns() {
    let core = Session::new(Phase::Idle);
    let mut state = SessionState {
        core: Some(&core),
        rejoining: true,
        ..Default::default()
    };
    assert_eq!(state.notification(), None);
    state.rejoining = false;
    state.configuring = true;
    assert_eq!(state.notification(), None);
    state.configuring = false;
    state.active_turn = true;
    assert_eq!(state.notification(), None);
    state.active_turn = false;
    assert_eq!(state.notification(), Some(Notification::Resume));
    let offline = Session::default();
    state.core = Some(&offline);
    assert_eq!(state.notification(), Some(Notification::Open));
    state.has_error = true;
    assert_eq!(state.notification(), None);
}
