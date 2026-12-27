use super::*;
use crate::{
    agent::Agent,
    collaboration::{CallbackSession, SessionState, save_callback_results},
    session_archive::finished_helpers,
    store::{HelperResult, SessionLaunch, Store},
};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, DuplexStream, duplex};
use yi_session::{
    Batch, CallbackRequest, Phase, ReplyOutcome, Session, TaskState,
    worker::{Posted, Record, Worker, relay, turn::Turn},
};

async fn antigravity_prompt(
    io: DuplexStream,
    commands: &async_channel::Receiver<Input>,
    events: &async_channel::Sender<Event>,
) -> Result<Result<()>, sdk::Error> {
    let (read, write) = tokio::io::split(io);
    let updates = events.clone();
    sdk::Client
        .v1()
        .on_receive_notification(
            async move |event: SessionNotification, _| {
                updates
                    .try_send(Event::Update(Box::new(event.update)))
                    .unwrap();
                Ok(())
            },
            sdk::on_receive_notification!(),
        )
        .connect_with(
            ByteStreams::new(write.compat_write(), read.compat()),
            async |wire: sdk::v1::ConnectionTo<sdk::Agent>| {
                Ok(prompt(
                    Agent::AntigravityChat,
                    &wire,
                    &SessionId::new("test"),
                    "核对".into(),
                    Attachments::default(),
                    false,
                    commands,
                    events,
                    &Mutex::new(Route::default()),
                )
                .await)
            },
        )
        .await
}

async fn prompt_id(reader: impl tokio::io::AsyncRead + Unpin) -> Result<Value> {
    let line = BufReader::new(reader)
        .lines()
        .next_line()
        .await?
        .context("未收到请求")?;
    let request: Value = serde_json::from_str(&line)?;
    assert_eq!(request["method"], "session/prompt");
    assert_eq!(request["params"]["sessionId"], "test");
    Ok(request["id"].clone())
}

fn callback_session(core: &mut Session) -> Option<CallbackSession<'_>> {
    Some(CallbackSession {
        core,
        model: Some("Gemini 4 Neon"),
        startup_error: None,
    })
}

#[tokio::test]
async fn antigravity_end_frame_after_exit_settles_callback_and_archives() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut store = Store::open(root.path().to_owned())?;
    store.create_session(
        "scratch",
        "source".into(),
        "发起者".into(),
        Agent::CodexChat,
        SessionLaunch::Active,
    )?;
    store.create_session(
        "scratch",
        "helper".into(),
        "协助".into(),
        Agent::AntigravityChat,
        SessionLaunch::Helper {
            parent: "source".into(),
            allow_delegation: false,
            side_chat: true,
        },
    )?;
    let mut queues = store.open_message_queues()?;
    let (message_id, _) = queues.dispatch(
        "helper",
        "核对".into(),
        Attachments::default(),
        Some(CallbackRequest {
            source: "source".into(),
            batch: None,
            resume: true,
            origin_turn: None,
        }),
    )?;
    let (acp, server) = duplex(8192);
    let (exited, process_exit) = oneshot::channel();
    let (draining, drain_started) = oneshot::channel();
    let server = async {
        let (read, mut write) = tokio::io::split(server);
        let id = prompt_id(read).await?;
        let chunk = json!({
            "jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": "test", "update": {
                    "sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "核对完成"}
                }
            }
        });
        write.write_all(format!("{chunk}\n").as_bytes()).await?;
        drain_started.await?;
        let response = json!({"jsonrpc": "2.0", "id": id, "result": {"stopReason": "end_turn"}});
        write.write_all(format!("{response}\n").as_bytes()).await?;
        write.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };

    let (inputs, commands) = async_channel::unbounded();
    let (events, provider_events) = async_channel::unbounded();
    let provider = async {
        assert!(matches!(commands.recv().await?, Input::Prompt(text, _) if text == "核对"));
        let result = acp_client_result(antigravity_prompt(acp, &commands, &events), async {
            process_exit.await.unwrap();
            draining.send(()).unwrap();
            Ok(std::process::ExitStatus::default())
        })
        .await;
        assert!(matches!(result, Err(Some(_))));
        Ok::<_, anyhow::Error>(())
    };
    let (client, mut pipe) = duplex(8192);
    let mut worker = Worker::new()?;
    let (mut core, inbox, ack) = Session::connected(Uuid::new_v4());
    core.phase = Phase::Idle;
    let mut chats = HashMap::from([("helper".to_owned(), core)]);
    let (deliveries, received) = async_channel::unbounded();
    let host = async {
        let background = Default::default();
        let core = chats.get_mut("helper").unwrap();
        assert!(queues.send_queued("helper", 0, false, true, |message| {
            let posted = Posted::new(message.text.clone(), Some((message.id, false)), None, None);
            core.send(
                Input::Prompt(message.text.clone(), message.attachments.clone()),
                Some(posted),
            )
            .unwrap()
        })?);
        let mut turn = Turn::default();
        assert!(!turn.apply(core, received.recv().await?));
        assert_eq!(turn.reply_text(), "核对完成");
        assert_eq!(
            core.reply_status("helper", message_id).unwrap()["state"],
            "running"
        );
        save_callback_results(&mut queues, &background, &mut chats, callback_session)?;
        assert!(queues.has_target("helper"));
        assert!(queues.get("source").is_none());
        exited.send(()).unwrap();

        let end = received.recv().await?;
        assert!(matches!(
            end.record,
            Record::Finished(Event::End(StopReason::EndTurn), _)
        ));
        let core = chats.get_mut("helper").unwrap();
        assert!(turn.apply(core, end));
        assert_eq!(core.phase, Phase::Idle);
        let (outcome, replies) = turn.finished.take().unwrap();
        let receipt = core.reply_status("helper", message_id).unwrap();
        assert_eq!(receipt["state"], "completed");
        assert_eq!(receipt["replies"], json!(["核对完成"]));
        core.connection().unwrap().detach(true);

        for _ in 0..2 {
            save_callback_results(&mut queues, &background, &mut chats, callback_session)?;
        }
        assert!(!queues.has_target("helper"));
        let notifications = queues.get("source").unwrap();
        assert_eq!(notifications.len(), 1);
        let batch = Batch::from_notification("source", &notifications[0].text).unwrap();
        assert_eq!(batch.tasks[0].message_id, message_id);
        assert_eq!(
            batch.tasks[0].result.as_ref().unwrap().state,
            TaskState::Completed
        );

        let (slugs, results) = finished_helpers(
            &store.library,
            &queues,
            |slug| {
                Some(SessionState {
                    core: chats.get(slug),
                    helper_finished: outcome == ReplyOutcome::Completed,
                    ..Default::default()
                })
            },
            |_| false,
            |_, _| {
                replies
                    .iter()
                    .map(|text| json!({"role": "assistant", "text": text}))
                    .collect()
            },
        );
        assert_eq!(slugs, ["helper"]);
        store.archive_sessions(&slugs, true, &results)?;
        let saved = HelperResult::load(root.path(), "helper")?;
        assert_eq!(saved.replies[&message_id], receipt);
        assert!(
            store
                .library
                .session_workspace("helper")
                .unwrap()
                .2
                .archived
        );
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(
            worker.attached(&mut pipe, &provider_events, |input| inputs
                .try_send(input)
                .is_ok()),
            relay(client, inbox, &deliveries, ack),
            provider,
            server,
            host,
        )
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn antigravity_eof_without_end_frame_reports_disconnect() -> Result<()> {
    let (client, server) = duplex(8192);
    let (_input, commands) = async_channel::unbounded();
    let (events, received) = async_channel::unbounded();
    let server = async {
        let (read, mut write) = tokio::io::split(server);
        prompt_id(read).await?;
        write.shutdown().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (result, server) = timeout(Duration::from_secs(5), async {
        tokio::join!(antigravity_prompt(client, &commands, &events), server)
    })
    .await?;
    server?;
    assert!(result?.is_err());
    assert!(received.is_empty());
    Ok(())
}
