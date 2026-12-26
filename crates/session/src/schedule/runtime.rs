use super::{Action, Catalog, Delivery, Preparation, ScheduleRun, ScheduleStore};
use crate::MessageQueues;
use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use std::{path::Path, time::Duration};
use uuid::Uuid;

pub struct Runtime {
    pub store: ScheduleStore,
    restored: bool,
    configured: Option<(Uuid, String)>,
}

impl Runtime {
    pub fn load(dir: &Path) -> Self {
        Self {
            store: ScheduleStore::load(dir),
            restored: false,
            configured: None,
        }
    }

    pub fn wake_after(&self, now: DateTime<Local>) -> Option<Duration> {
        if self.restored {
            self.store.wake_after(now)
        } else {
            Some(Duration::from_secs(1))
        }
    }

    /// 配置结果可能晚于任务删除。只有原执行项仍在队首时才能消费它。
    pub fn configured(&mut self, id: Uuid, slug: String) {
        if self.store.pending().is_some_and(|run| run.id == id) {
            self.configured = Some((id, slug));
        }
    }

    pub fn finish(&mut self, id: Uuid, result: Result<Delivery>) -> Result<(String, ScheduleRun)> {
        let name = self
            .store
            .pending()
            .context("没有待执行的定时任务")?
            .name
            .clone();
        Ok((name, self.store.complete(id, result)?))
    }
}

pub struct Resources<'a, C> {
    pub runtime: &'a mut Runtime,
    pub queues: &'a mut MessageQueues,
    pub catalog: C,
}

impl<C: Catalog> Resources<'_, C> {
    fn restore(self) -> Vec<String> {
        if self.runtime.restored {
            return Vec::new();
        }
        self.runtime.restored = true;
        self.queues
            .scheduled_heads()
            .into_iter()
            .filter(|slug| {
                self.catalog
                    .session(slug)
                    .is_some_and(|session| !session.archived && self.catalog.can_use(session.agent))
            })
            .collect()
    }

    fn next(self) -> Option<(Uuid, Uuid, Result<Action>)> {
        let run = self.runtime.store.pending()?;
        let configured = self
            .runtime
            .configured
            .take()
            .filter(|(id, _)| *id == run.id);
        let action = self.runtime.store.dispatch_next(
            &self.catalog,
            self.queues,
            configured.as_ref().map(|(_, slug)| slug.as_str()),
        );
        Some((run.id, run.task_id, action))
    }
}

/// 每次创建或配置完成后重新读取目录。异步宿主在等待期间暂停分发。
pub trait ScheduleHost {
    fn resources(&mut self) -> Result<Resources<'_, impl Catalog>>;
    fn blocked(&self) -> bool;
    fn prepare(&mut self, run: Uuid, task: Uuid, action: Preparation) -> Result<()>;
    fn configure(&mut self, run: Uuid, slug: &str, model: String) -> Result<bool>;
    fn group(&mut self, group: Uuid, run: Uuid, text: String) -> Result<()>;
    fn resume(&mut self, slug: &str, wake: bool, reused: bool);
    fn completed(&mut self, name: String, run: ScheduleRun);
}

/// 到期轮询可在 Worker 重连期间进行，队列恢复和分发必须等待回放结束。
pub fn drive(host: &mut impl ScheduleHost, now: DateTime<Local>, ready: bool) -> Result<bool> {
    let triggered = !host.resources()?.runtime.store.poll(now)?.is_empty();
    if !ready {
        return Ok(triggered);
    }
    let heads = host.resources()?.restore();
    for slug in heads {
        host.resume(&slug, true, false);
    }
    while !host.blocked() {
        let Some((id, task, action)) = host.resources()?.next() else {
            break;
        };
        let result = match action {
            Ok(Action::Prepare(action)) => match host.prepare(id, task, action) {
                Ok(()) => continue,
                Err(error) => Err(error),
            },
            Ok(Action::Configure { slug, model }) => match host.configure(id, &slug, model) {
                Ok(true) => {
                    host.resources()?.runtime.configured(id, slug);
                    continue;
                }
                Ok(false) => break,
                Err(error) => Err(error),
            },
            Ok(Action::Group { group_id, text }) => host
                .group(group_id, id, text)
                .map(|()| Delivery::Group(group_id)),
            Ok(Action::Recorded(slug)) => Ok(Delivery::Session(slug)),
            Ok(Action::Queued { slug, wake, reused }) => {
                // 消息和回执已经一起落盘。唤醒失败时保留队首，交接后可继续发送。
                if wake || reused {
                    host.resume(&slug, wake, reused);
                }
                Ok(Delivery::Session(slug))
            }
            Err(error) => Err(error),
        };
        let (name, run) = host.resources()?.runtime.finish(id, result)?;
        host.completed(name, run);
    }
    let Resources {
        runtime, queues, ..
    } = host.resources()?;
    runtime.store.reconcile(queues)?;
    Ok(triggered)
}
