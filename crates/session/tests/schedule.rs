use anyhow::{Result, anyhow};
use chrono::{Duration, Local};
use uuid::Uuid;
use yi_session::{
    MessageQueues,
    agent::Agent,
    schedule::{
        Action, Catalog, Delivery, Preparation, Resources, RunSource, RunStatus, Runtime,
        ScheduleDraft, ScheduleHost, ScheduleRun, ScheduleStore, ScheduleTarget, ScheduleTrigger,
        SessionInfo, drive,
    },
};

#[derive(Default)]
struct Host {
    session: Option<String>,
    bot: Option<Uuid>,
    draft: bool,
}

impl Catalog for Host {
    fn has_workspace(&self, id: &str) -> bool {
        id == "scratch"
    }
    fn session(&self, slug: &str) -> Option<SessionInfo<'_>> {
        (self.session.as_deref() == Some(slug)).then_some(SessionInfo {
            workspace: "scratch",
            agent: Agent::CodexChat,
            bot: self.bot,
            archived: false,
            group_member: false,
            draft: self.draft,
        })
    }
    fn bot(&self, id: Uuid) -> Option<(Agent, &str)> {
        (self.bot == Some(id)).then_some((Agent::CodexChat, "默认指令"))
    }
    fn can_use(&self, agent: Agent) -> bool {
        agent == Agent::CodexChat
    }
}

fn draft(target: ScheduleTarget) -> ScheduleDraft {
    ScheduleDraft {
        id: None,
        name: "巡检".repeat(40),
        enabled: true,
        trigger: ScheduleTrigger::Interval { every_minutes: 60 },
        target,
        prompt: "执行检查".into(),
        catch_up: false,
    }
}

#[test]
fn restart_after_advancing_and_after_dispatch_preserves_one_delivery() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    let start = Local::now();
    let due = start + Duration::minutes(1);
    let mut store = ScheduleStore::load(dir);
    assert!(store.wake_after(start).is_none());
    let task = store.upsert(
        ScheduleDraft {
            trigger: ScheduleTrigger::Once {
                at: due.to_rfc3339(),
            },
            ..draft(ScheduleTarget::Agent {
                workspace_id: "scratch".into(),
                agent: Agent::CodexChat,
                reuse_session: false,
                model: Some("deep".into()),
            })
        },
        start,
    )?;
    store.poll(start)?;
    assert_eq!(store.poll(due)?, [task.id]);
    let id = store.pending().unwrap().id;
    drop(store);

    let mut store = ScheduleStore::load(dir);
    assert!(!store.get(task.id).unwrap().enabled);
    assert!(store.poll(due + Duration::hours(2))?.is_empty());
    assert_eq!(store.pending().unwrap().id, id);
    let mut queues = MessageQueues::load(dir, |_| false)?;
    let mut host = Host::default();
    let Action::Prepare(Preparation::Create { slug, title, .. }) =
        store.dispatch_next(&host, &mut queues, None)?
    else {
        panic!("应先创建会话")
    };
    assert_eq!(title.chars().count(), 80);
    assert_eq!(slug, format!("sched-{}", id.simple()));
    assert!(queues.get(&slug).is_none());
    host.session = Some(slug.clone());
    drop(store);

    let mut store = ScheduleStore::load(dir);
    assert_eq!(
        store.dispatch_next(&host, &mut queues, None)?,
        Action::Configure {
            slug: slug.clone(),
            model: "deep".into()
        }
    );
    assert!(queues.get(&slug).is_none());
    assert_eq!(
        store.dispatch_next(&host, &mut queues, Some(&slug))?,
        Action::Queued {
            slug: slug.clone(),
            wake: true,
            reused: false
        }
    );
    let mut queues = MessageQueues::load(dir, |_| true)?;
    assert_eq!(queues.scheduled_heads(), std::slice::from_ref(&slug));
    assert!(queues.send_queued(&slug, 0, false, false, |m| m.id == id
        && m.text == "执行检查")?);

    // 模拟执行记录写入失败，消息已经离开队列，直接退出。
    let path = ScheduleStore::file_path(dir);
    let backup = dir.join("saved.json");
    std::fs::rename(&path, &backup)?;
    std::fs::create_dir(&path)?;
    assert!(
        store
            .complete(id, Ok(Delivery::Session(slug.clone())))
            .is_err()
    );
    store.reconcile(&mut queues)?;
    drop(store);
    drop(queues);
    std::fs::remove_dir(&path)?;
    std::fs::rename(&backup, &path)?;

    let mut store = ScheduleStore::load(dir);
    let mut queues = MessageQueues::load(dir, |_| false)?;
    assert_eq!(
        store.dispatch_next(&Host::default(), &mut queues, None)?,
        Action::Recorded(slug.clone())
    );
    assert!(queues.get(&slug).is_none());
    let run = store.complete(id, Ok(Delivery::Session(slug.clone())))?;
    assert_eq!(run.source, RunSource::Scheduled);
    assert_eq!(run.message_id, Some(id.to_string()));
    store.reconcile(&mut queues)?;
    assert!(queues.scheduled_target(id).is_none());
    let store = ScheduleStore::load(dir);
    assert!(store.pending().is_none());
    assert!(store.wake_after(due).is_none());
    let saved = store.get(task.id).unwrap();
    assert_eq!(saved.last_session_id, Some(slug));
    assert_eq!(saved.runs, [run]);
    Ok(())
}

#[test]
fn manual_queue_keeps_order_and_original_target_across_edits_and_restart() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let now = Local::now();
    let mut store = ScheduleStore::load(temp.path());
    let mut queues = MessageQueues::load(temp.path(), |_| true)?;
    let bot_id = Uuid::new_v4();
    let task = store.upsert(
        ScheduleDraft {
            prompt: String::new(),
            ..draft(ScheduleTarget::Bot {
                bot_id,
                workspace_id: "scratch".into(),
                reuse_session: true,
            })
        },
        now,
    )?;
    let first = store.enqueue_manual(task.id, now)?;
    let edited = ScheduleDraft {
        id: Some(task.id),
        ..draft(ScheduleTarget::Session {
            session_id: "draft".into(),
        })
    };
    store.upsert(edited, now)?;
    let second = store.enqueue_manual(task.id, now)?;
    let mut store = ScheduleStore::load(temp.path());
    let mut host = Host {
        bot: Some(bot_id),
        ..Host::default()
    };
    assert!(store.complete(second, Err(anyhow!("乱序"))).is_err());
    let Action::Prepare(Preparation::RunBot { slug, .. }) =
        store.dispatch_next(&host, &mut queues, None)?
    else {
        panic!("应先运行原 Bot")
    };
    host.session = Some(slug.clone());
    assert!(matches!(
        store.dispatch_next(&host, &mut queues, None)?,
        Action::Queued { .. }
    ));
    assert_eq!(queues.get(&slug).unwrap()[0].text, "默认指令");
    let run = store.complete(first, Ok(Delivery::Session(slug)))?;
    assert_eq!(run.source, RunSource::Manual);
    assert_eq!(store.get(task.id).unwrap().last_session_id, None);
    host.session = Some("draft".into());
    host.draft = true;
    assert_eq!(
        store.dispatch_next(&host, &mut queues, None)?,
        Action::Prepare(Preparation::CommitDraft("draft".into()))
    );
    assert!(queues.get("draft").is_none());
    let run = store.complete(second, Err(anyhow!("提交失败")))?;
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(run.message_id, None);
    assert!(store.get(task.id).unwrap().last_failed());
    store.enqueue_manual(task.id, now)?;
    store.delete(task.id)?;
    assert!(ScheduleStore::load(temp.path()).pending().is_none());
    Ok(())
}

struct ReconnectingHost {
    scheduler: Runtime,
    queues: MessageQueues,
    slug: Option<String>,
    configuring: Option<Uuid>,
    wakes: Vec<String>,
}

impl ScheduleHost for ReconnectingHost {
    fn resources(&mut self) -> Result<Resources<'_, impl Catalog>> {
        Ok(Resources {
            runtime: &mut self.scheduler,
            queues: &mut self.queues,
            catalog: Host {
                session: self.slug.clone(),
                ..Host::default()
            },
        })
    }

    fn blocked(&self) -> bool {
        self.configuring.is_some()
    }

    fn prepare(&mut self, _: Uuid, _: Uuid, action: Preparation) -> Result<()> {
        let Preparation::Create { slug, .. } = action else {
            panic!("仅预期创建会话")
        };
        assert!(self.slug.replace(slug).is_none());
        Ok(())
    }

    fn configure(&mut self, id: Uuid, slug: &str, model: String) -> Result<bool> {
        assert_eq!(self.slug.as_deref(), Some(slug));
        assert_eq!(model, "deep");
        assert!(self.configuring.replace(id).is_none());
        Ok(false)
    }

    fn group(&mut self, _: Uuid, _: Uuid, _: String) -> Result<()> {
        unreachable!()
    }

    fn resume(&mut self, slug: &str, wake: bool, reused: bool) {
        assert!(wake && !reused);
        self.wakes.push(slug.to_owned());
    }

    fn completed(&mut self, _: String, run: ScheduleRun) {
        assert_eq!(run.status, RunStatus::Launched);
    }
}

#[test]
fn due_during_replay_survives_handoff_and_waits_for_configuration() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let open = |slug| -> Result<ReconnectingHost> {
        Ok(ReconnectingHost {
            scheduler: Runtime::load(temp.path()),
            queues: MessageQueues::load(temp.path(), |_| true)?,
            slug,
            configuring: None,
            wakes: Vec::new(),
        })
    };
    let start = Local::now();
    let due = start + Duration::minutes(1);
    let mut host = open(None)?;
    let task = host.scheduler.store.upsert(
        ScheduleDraft {
            trigger: ScheduleTrigger::Once {
                at: due.to_rfc3339(),
            },
            ..draft(ScheduleTarget::Agent {
                workspace_id: "scratch".into(),
                agent: Agent::CodexChat,
                reuse_session: false,
                model: Some("deep".into()),
            })
        },
        start,
    )?;
    assert!(!drive(&mut host, start, false)?);
    assert!(drive(&mut host, due, false)?);
    assert!(host.slug.is_none());
    let id = host.scheduler.store.pending().unwrap().id;
    drop(host);

    let mut host = open(None)?;
    assert!(!drive(&mut host, due, true)?);
    let slug = host.slug.clone().unwrap();
    assert_eq!(host.configuring, Some(id));
    drive(&mut host, due, true)?;
    assert!(host.queues.get(&slug).is_none());
    host.configuring = None;
    host.scheduler.configured(id, slug.clone());
    drive(&mut host, due, true)?;
    assert_eq!(host.wakes, [slug.as_str()]);
    assert_eq!(host.queues.scheduled_target(id), None);
    drop(host);

    let mut host = open(Some(slug.clone()))?;
    drive(&mut host, due, false)?;
    assert!(host.wakes.is_empty());
    drive(&mut host, due, true)?;
    drive(&mut host, due, true)?;
    assert_eq!(host.wakes, [slug.as_str()]);
    let queue = host.queues.get(&slug).unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].id, id);
    let runs = &host.scheduler.store.get(task.id).unwrap().runs;
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].id, id);
    Ok(())
}
