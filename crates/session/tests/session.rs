use agent_client_protocol::v1::schema::{
    PermissionOption, PermissionOptionId, PermissionOptionKind, RequestPermissionRequest,
    SessionId, StopReason, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
};
use anyhow::{Result, bail};
use uuid::Uuid;
use yi_session::{
    Batch, CallbackRequest, Event, Input, MessageQueues, Phase, ReplyOutcome, Session,
    SessionStatus,
    question::{Answer, Question},
    worker::{Delivery, Posted, Record, turn::Effect},
};

fn permission() -> Box<RequestPermissionRequest> {
    Box::new(RequestPermissionRequest::new(
        SessionId::new("worker"),
        ToolCallUpdate::new(ToolCallId::new("read"), ToolCallUpdateFields::new()),
        vec![PermissionOption::new(
            PermissionOptionId::new("once"),
            "允许一次",
            PermissionOptionKind::AllowOnce,
        )],
    ))
}

fn question() -> Question {
    Question {
        source: String::new(),
        message: "选择工作区".into(),
        fields: Vec::new(),
    }
}

#[test]
fn queued_prompt_approval_and_callback_round_trip_without_a_window() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queues = MessageQueues::load(dir.path(), |_| true)?;
    let request = CallbackRequest {
        source: "caller".into(),
        batch: None,
        resume: true,
        origin_turn: None,
    };
    let (id, receipt) = queues.dispatch(
        "worker",
        "检查项目".into(),
        Default::default(),
        Some(request),
    )?;
    let mut session = Session::new(Phase::Idle);
    let mut worker = Vec::new();
    let mut send = |input: Input| {
        worker.push(serde_json::to_vec(&input)?);
        Ok(())
    };
    assert!(queues.send_queued("worker", 0, false, true, |message| {
        let input = Input::Prompt(message.text.clone(), message.attachments.clone());
        session.submit(input, Some(message.id), &mut send).unwrap()
    })?);
    let token = Uuid::new_v4();
    let event = serde_json::to_vec(&Event::Permission(token, permission()))?;
    let Event::Permission(token, request) = serde_json::from_slice(&event)? else {
        unreachable!()
    };
    assert!(session.request_permission(token, request));
    assert_eq!(session.status(true, false, false), SessionStatus::Approval);
    assert_eq!(
        session.reply_status("worker", id).unwrap()["state"],
        "awaiting_approval"
    );
    let decide = |option| Input::Decide(token, PermissionOptionId::new(option));
    assert!(!session.submit(decide("invalid"), None, &mut send)?);
    assert!(session.submit(decide("once"), None, &mut send)?);
    assert!(!session.submit(decide("once"), None, &mut send)?);
    assert_eq!(worker.len(), 2);
    assert!(
        matches!(serde_json::from_slice(&worker[0])?, Input::Prompt(text, _) if text == "检查项目")
    );
    assert!(matches!(serde_json::from_slice(&worker[1])?, Input::Decide(t, _) if t == token));
    session.finish(["通过"], ReplyOutcome::Completed);
    let task = queues.pending_callbacks().next().unwrap();
    let completion = task
        .completion(&queues, Some(&mut session), None, None)
        .unwrap();
    queues.complete_callbacks([(id, completion)].into())?;
    let reloaded = MessageQueues::load(dir.path(), |_| true)?;
    let notification = &reloaded.get("caller").unwrap()[0];
    let batch = Batch::from_notification("caller", &notification.text).unwrap();
    assert_eq!(serde_json::json!(batch.id), receipt["notification_id"]);
    assert_eq!(batch.tasks[0].message_id, id);
    assert_eq!(batch.tasks[0].result.as_ref().unwrap().summary, "通过");
    Ok(())
}

#[test]
fn cancellation_clears_pending_inputs_and_late_actions_are_ignored() -> Result<()> {
    let mut session = Session::new(Phase::Idle);
    let [id, token, first, next] = [1, 2, 3, 4].map(Uuid::from_u128);
    let send = |_| Ok(());
    let prompt = Input::Prompt("运行".into(), Default::default());
    assert!(session.submit(prompt, Some(id), send)?);
    session.ask(first, question()).unwrap();
    session.ask(next, question()).unwrap();
    assert_eq!(
        session.reply_status("s", id).unwrap()["state"],
        "awaiting_answer"
    );
    assert!(!session.submit(Input::Answer(next, Answer::Decline), None, send)?);
    assert!(session.submit(Input::Answer(first, Answer::Decline), None, send)?);
    session.request_permission(token, permission());
    assert!(
        session
            .submit(Input::Cancel, None, |_| bail!("断线"))
            .is_err()
    );
    assert_eq!(session.permissions().len(), 1);
    assert!(session.submit(Input::Cancel, None, send)?);
    assert!(session.questions().is_empty() && session.permissions().is_empty());
    assert!(!session.submit(Input::Answer(next, Answer::Decline), None, send)?);
    let outcome = ReplyOutcome::from_stop(
        StopReason::EndTurn,
        session.phase == Phase::Cancelling,
        None,
    );
    session.finish([], outcome);
    assert_eq!(session.reply_status("s", id).unwrap()["state"], "cancelled");
    assert_eq!(session.phase, Phase::Idle);
    Ok(())
}

#[test]
fn replay_skips_old_interactions_and_restores_the_current_question() {
    let (mut session, inbox, _) = Session::connected(Uuid::new_v4());
    let token = Uuid::new_v4();
    let post = || {
        Record::Posted(Posted::new(
            "检查".into(),
            Some((Uuid::new_v4(), false)),
            None,
            None,
        ))
    };
    for record in [
        post(),
        Record::Event(Event::Permission(token, permission())),
        Record::Event(Event::Question(token, question())),
        Record::Event(Event::End(StopReason::EndTurn)),
    ] {
        session.apply(
            &Delivery {
                record,
                previous: true,
            },
            std::iter::empty(),
        );
        assert_eq!(session.phase, Phase::Connecting);
        assert!(session.permissions().is_empty() && session.questions().is_empty());
    }
    session.apply(
        &Delivery {
            record: post(),
            previous: false,
        },
        std::iter::empty(),
    );
    let current = Event::Question(token, question()).into();
    assert!(matches!(
        session.apply(&current, std::iter::empty()),
        Effect::Question(_)
    ));
    assert!(inbox.is_empty());
    drop(inbox);
    assert!(
        session
            .send(Input::Answer(token, Answer::Decline), None)
            .is_err()
    );
    assert_eq!(session.questions().front().unwrap().0, token);
}

#[test]
fn disconnect_keeps_pending_queue_and_retry_targets_the_selected_message() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queues = MessageQueues::load(dir.path(), |_| true)?;
    let mut session = Session::new(Phase::Idle);
    let id = Uuid::new_v4();
    let prompt = Input::Prompt("开始".into(), Default::default());
    session.submit(prompt, Some(id), |_| Ok(()))?;
    let (first, _) = queues.dispatch("s", "第一条".into(), Default::default(), None)?;
    let (second, _) = queues.dispatch("s", "第二条".into(), Default::default(), None)?;
    session.finish(["部分回复"], ReplyOutcome::Disconnected("断线".into()));
    assert_eq!(
        session.reply_status("s", id).unwrap()["replies"][0],
        "部分回复"
    );
    assert_eq!(session.reply_status("s", id).unwrap()["state"], "failed");
    assert_eq!(session.phase, Phase::Offline);
    queues.move_message("s", second, 0)?;
    assert!(queues.move_message("s", first, 2).is_err());
    let mut queues = MessageQueues::load(dir.path(), |_| true)?;
    session.phase = Phase::Idle;
    assert!(queues.send_queued("s", 0, false, true, |msg| {
        let prompt = Input::Prompt(msg.text.clone(), msg.attachments.clone());
        session.submit(prompt, Some(msg.id), |_| Ok(())).unwrap()
    })?);
    session.finish(["完成"], ReplyOutcome::Completed);
    assert_eq!(
        session.reply_status("s", second).unwrap()["state"],
        "completed"
    );
    assert_eq!(queues.remove("s", first)?.text, "第一条");
    assert!(queues.get("s").is_none());
    Ok(())
}

#[test]
fn callback_distinguishes_startup_failure_from_a_removed_task() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut queues = MessageQueues::load(dir.path(), |_| true)?;
    let mut session = Session::default();
    let request = || {
        Some(CallbackRequest {
            source: "source".into(),
            batch: None,
            resume: true,
            origin_turn: None,
        })
    };
    let (id, _) = queues.dispatch("s", "自动唤醒".into(), Default::default(), request())?;
    let (removed, _) = queues.dispatch("s", "待移除".into(), Default::default(), request())?;
    queues.remove("s", removed)?;
    let mut tasks = queues.pending_callbacks();
    let first = tasks.next().unwrap();
    assert!(first.should_resume(&queues));
    assert!(first.completion(&queues, None, None, None).is_none());
    let error = first
        .completion(&queues, Some(&mut session), Some("test"), Some("连接失败"))
        .unwrap();
    assert_eq!(error.state, yi_session::TaskState::Failed);
    assert_eq!(error.summary, "连接失败");
    assert_eq!(session.reply_status("s", id).unwrap()["error"], "连接失败");
    let cancelled = tasks
        .next()
        .unwrap()
        .completion(&queues, None, None, None)
        .unwrap();
    assert_eq!(cancelled.state, yi_session::TaskState::Cancelled);
    Ok(())
}
