use super::{Group, GroupResult, History, Round, Target, new_round};
use crate::i18n::t;
use anyhow::Result;
use std::path::Path;
use uuid::Uuid;
use yi_session::attachment::Attachments;

impl History {
    // 派发、确认结果和通知都只能使用已经写入磁盘的状态。
    fn update<T>(&mut self, dir: &Path, id: Uuid, edit: impl FnOnce(&mut Self) -> T) -> Result<T> {
        let mut next = self.clone();
        let output = edit(&mut next);
        self.commit(dir, id, next)?;
        Ok(output)
    }

    fn commit(&mut self, dir: &Path, id: Uuid, next: Self) -> Result<()> {
        next.save(dir, id)?;
        *self = next;
        Ok(())
    }

    pub fn enqueue(&mut self, dir: &Path, id: Uuid, round: Round) -> Result<&Round> {
        let index = self.rounds.len();
        self.update(dir, id, |log| log.push(round))?;
        Ok(&self.rounds[index])
    }

    pub fn enqueue_scheduled(
        &mut self,
        dir: &Path,
        group: &Group,
        run_id: Uuid,
        text: &str,
        ready: Result<()>,
    ) -> Result<Option<&Round>> {
        // 交接时调度器可能仍在补写回执，已入队的执行无需再次检查发送条件。
        if self.rounds.iter().any(|round| round.id == run_id) {
            return Ok(None);
        }
        ready?;
        let mut round = new_round(group, t("Me", "我"), text, Target::Auto)?;
        round.id = run_id;
        self.enqueue(dir, group.id, round).map(Some)
    }

    pub fn has_pending(&self, group: &Group) -> bool {
        group
            .members
            .iter()
            .any(|m| self.pending(&m.slug).is_some())
    }

    pub fn ready(&self, slug: &str) -> Option<(usize, usize)> {
        self.pending(slug).filter(|&(i, j)| self.rounds[i].ready(j))
    }
}

pub enum Execution<'a> {
    Rejoining,
    Running(Uuid),
    Finished(GroupResult),
    Inactive(Option<&'a str>),
}

pub trait GroupHost {
    fn history(&mut self, id: Uuid) -> Result<(&Path, &mut History)>;
    fn execution(&self, slug: &str) -> Execution<'_>;
    fn stream(&self, slug: &str) -> String;
    fn acknowledge(&mut self, id: Uuid, slug: &str, to_user: bool) -> Result<()>;
    fn cancel(&mut self, slug: &str) -> Result<()>;
    fn prepare(&mut self, slug: &str) -> Result<bool>;
    fn submit(
        &mut self,
        slug: &str,
        round: Uuid,
        prompt: String,
        display: String,
        attachments: Attachments,
    ) -> Result<()>;
}

pub fn stop(host: &mut impl GroupHost, id: Uuid, member: Option<&str>) -> Result<()> {
    let mut next = host.history(id)?.1.clone();
    next.cancel(member, |slug| host.stream(slug));
    let (dir, log) = host.history(id)?;
    log.commit(dir, id, next)
}

fn recover(host: &mut impl GroupHost, group: &Group, slug: &str) -> Result<()> {
    let (_, log) = host.history(group.id)?;
    let running = log.running(slug);
    let result = match host.execution(slug) {
        Execution::Rejoining => return Ok(()),
        Execution::Running(id) if Some(id) == running => return Ok(()),
        Execution::Running(_) => {
            // 取消已落盘后，交接的 Worker 仍可能回放旧的 Posted。
            host.cancel(slug)?;
            let Some(id) = running else { return Ok(()) };
            GroupResult::interrupted(
                id,
                String::new(),
                t("Group member session interrupted", "群成员会话已中断"),
            )
        }
        Execution::Finished(result) if Some(result.id) == running => result,
        Execution::Finished(_) => return host.acknowledge(group.id, slug, false),
        Execution::Inactive(error) => {
            let Some(id) = running else { return Ok(()) };
            GroupResult::interrupted(
                id,
                host.stream(slug),
                error.unwrap_or_else(|| t("Group member session interrupted", "群成员会话已中断")),
            )
        }
    };
    let (dir, log) = host.history(group.id)?;
    let mention = log.update(dir, group.id, |next| next.finish(group, slug, result))?;
    host.acknowledge(group.id, slug, mention == Some(true))
}

pub fn drive(host: &mut impl GroupHost, group: &Group) -> Result<()> {
    // 先保存已有结果，让后续派发的提示词包含同组成员的最新回复。
    for member in &group.members {
        recover(host, group, &member.slug)?;
    }
    loop {
        let mut advanced = false;
        for member in &group.members {
            let slug = &member.slug;
            let (_, log) = host.history(group.id)?;
            let Some((i, j)) = log.ready(slug) else {
                continue;
            };
            if !matches!(host.execution(slug), Execution::Inactive(_)) {
                continue;
            }
            let result = match host.prepare(slug) {
                Ok(false) => continue,
                Ok(true) => {
                    let (dir, log) = host.history(group.id)?;
                    let (id, prompt, display, attachments) =
                        log.update(dir, group.id, |next| next.start(group, i, j))?;
                    host.submit(slug, id, prompt, display, attachments)
                }
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                let (dir, log) = host.history(group.id)?;
                log.update(dir, group.id, |next| {
                    next.fail_dispatch(group, i, j, format!("{error:#}"));
                })?;
                advanced = true;
            }
        }
        if !advanced {
            return Ok(());
        }
    }
}
