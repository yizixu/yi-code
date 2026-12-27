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
                origin_turn: None,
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
            Some("Has pending collaboration tasks")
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

#[test]
fn notification_steers_only_into_originating_turn_and_reconciles_in_flight() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut store = Store::open(dir.path().to_owned())?;
    let source = "source".to_owned();
    store.create_session(
        "scratch",
        source.clone(),
        "发起人".into(),
        Agent::AntigravityChat,
        SessionLaunch::Active,
    )?;
    store.create_session(
        "scratch",
        "helper".into(),
        "协助".into(),
        Agent::AntigravityChat,
        SessionLaunch::Helper {
            parent: source.clone(),
            allow_delegation: false,
            side_chat: true,
        },
    )?;
    let mut queues = store.open_message_queues()?;
    let origin_turn = Uuid::new_v4();
    let (task_msg, receipt) = queues.dispatch(
        "helper",
        "核对接口".into(),
        Default::default(),
        Some(CallbackRequest {
            source: source.clone(),
            batch: None,
            resume: true,
            origin_turn: Some(origin_turn),
        }),
    )?;
    let notif_id: Uuid = serde_json::from_value(receipt["notification_id"].clone())?;
    queues.replace("helper", Default::default())?;

    let mut helper_core = Session::new(Phase::Prompting);
    helper_core.record_message(task_msg, None);
    helper_core.finish(["已完成核对"], ReplyOutcome::Completed);

    let mut source_core = Session::new(Phase::Prompting);
    source_core.record_message(origin_turn, None);

    let mut chats = HashMap::from([
        ("helper".to_owned(), helper_core),
        (source.clone(), source_core),
    ]);
    save_callback_results(&mut queues, &BTreeMap::new(), &mut chats, |core| {
        Some(CallbackSession {
            core,
            model: Some("Gemini"),
            startup_error: None,
        })
    })?;

    // Different active turn or non-steerable state must NOT hijack the turn.
    let other_turn = Uuid::new_v4();
    let actions = notifications(
        &queues,
        &store.library,
        |_| true,
        |_| SessionState {
            core: chats.get(&source),
            active_turn: true,
            can_steer: true,
            active_turn_id: Some(other_turn),
            ..Default::default()
        },
    );
    assert!(actions.is_empty());

    // Matching origin_turn + can_steer schedules Notification::Steer(notif_id).
    let actions = notifications(
        &queues,
        &store.library,
        |_| true,
        |_| SessionState {
            core: chats.get(&source),
            active_turn: true,
            can_steer: true,
            active_turn_id: Some(origin_turn),
            ..Default::default()
        },
    );
    assert_eq!(
        actions,
        vec![(source.clone(), Notification::Steer(notif_id))]
    );

    // Simulate sending steer and receiving a runtime rejection -> reconciles back to queue without failed receipt.
    let idx = queues.position(&source, notif_id)?;
    assert!(queues.send_queued(&source, idx, true, false, |_| true)?);
    chats
        .get_mut(&source)
        .unwrap()
        .record_message(notif_id, Some(1));
    let _ = chats
        .get_mut(&source)
        .unwrap()
        .replies
        .confirm_steer(1, Some("拒绝"));
    save_callback_results(&mut queues, &BTreeMap::new(), &mut chats, |core| {
        Some(CallbackSession {
            core,
            model: None,
            startup_error: None,
        })
    })?;
    assert!(!queues.is_in_flight_notification(&source, notif_id));
    assert!(!chats[&source].replies.contains(notif_id));
    assert_eq!(queues.position(&source, notif_id)?, 0);
    // Once rejected, auto-steer will not retry in a loop.
    let actions = notifications(
        &queues,
        &store.library,
        |_| true,
        |_| SessionState {
            core: chats.get(&source),
            active_turn: true,
            can_steer: true,
            active_turn_id: Some(origin_turn),
            ..Default::default()
        },
    );
    assert!(actions.is_empty());
    Ok(())
}
