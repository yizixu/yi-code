use crate::store::{Group, GroupMember, TaskState as State};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub(in crate::ui) enum Target<'a> {
    Auto,
    All,
    Member(&'a str),
    User,
}

pub(super) fn user_message(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("@我")?;
    if !rest.starts_with(char::is_whitespace) && !rest.starts_with(['：', ':', '，', ',']) {
        return None;
    }
    let body = rest.trim_start_matches(['：', ':', '，', ',']).trim_start();
    (!body.is_empty()).then_some(body)
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ui::acp_chat) struct Reply {
    pub slug: String,
    pub name: String,
    pub(super) state: State,
    pub text: String,
    pub error: Option<String>,
    pub seen: usize,
    pub finished: usize,
}

impl Reply {
    fn new(member: &GroupMember) -> Self {
        Self {
            slug: member.slug.clone(),
            name: member.name.clone(),
            state: State::Queued,
            text: String::new(),
            error: None,
            seen: 0,
            finished: 0,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(in crate::ui::acp_chat) struct Round {
    pub id: Uuid,
    pub sender: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_reply: Option<usize>,
    pub text: String,
    pub replies: Vec<Reply>,
    pub sequential: bool,
    pub sequence: usize,
    pub delegated_by: Option<Uuid>,
    pub summary: bool,
}

impl Round {
    pub fn message(&self) -> String {
        match &self.mentions {
            Some(prefix) => format!("{prefix} {}", self.text),
            None => self.text.clone(),
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct History {
    pub rounds: Vec<Round>,
    pub sequence: usize,
}

impl History {
    pub fn load(
        dir: &Path,
        id: Uuid,
        background: &std::collections::BTreeMap<String, Uuid>,
    ) -> Result<Self> {
        let path = dir.join(format!("{id}.json"));
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let mut log: Self = crate::command::read_json(&path).context("读取群聊历史失败")?;
        let continuing = log
            .rounds
            .iter()
            .flat_map(|r| &r.replies)
            .any(|r| r.state == State::Running && background.contains_key(&r.slug));
        for round in &mut log.rounds {
            for reply in &mut round.replies {
                if reply.state.active()
                    && !(continuing
                        && (reply.state == State::Queued || background.contains_key(&reply.slug)))
                {
                    reply.state = State::Interrupted;
                    reply.error = Some("上次运行已中断，请核对成员会话后重试".into());
                }
            }
        }
        Ok(log)
    }

    pub fn save(&self, dir: &Path, id: Uuid) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        crate::store::save_json(dir, &format!("{id}.json"), self).context("保存群聊记录失败")
    }

    pub fn push(&mut self, mut round: Round) {
        self.sequence += 1;
        round.sequence = self.sequence;
        self.rounds.push(round);
    }

    pub fn pending(&self, slug: &str) -> Option<(usize, usize)> {
        self.rounds.iter().enumerate().find_map(|(i, round)| {
            let j = round
                .replies
                .iter()
                .position(|r| r.slug == slug && r.state.active())?;
            Some((i, j))
        })
    }

    pub fn member_round(
        &self,
        group: &Group,
        origin: &Round,
        sender: &str,
        text: &str,
        target: Target<'_>,
    ) -> Result<Round> {
        let author = origin
            .replies
            .iter()
            .find(|r| r.slug == sender)
            .context("发言人不在当前轮次中")?;
        let root = origin.delegated_by.unwrap_or(origin.id);
        if matches!(target, Target::Auto)
            && let Some(body) = user_message(text)
        {
            let mut message = new_round(group, &author.name, body, Target::User)?;
            message.delegated_by = Some(root);
            return Ok(message);
        }
        ensure!(!origin.summary, "汇总轮次不能继续点名其他成员");
        ensure!(
            matches!(target, Target::Member(_))
                || matches!(target, Target::Auto) && text.trim_start().starts_with('@'),
            "请用 @成员名 或 --to 指定其他群成员"
        );
        let mut round = new_round(group, &author.name, text, target)?;
        ensure!(
            round.replies.iter().all(|r| r.slug != sender),
            "群成员只能点名其他成员，不能点名自己或广播"
        );
        round.delegated_by = Some(root);
        round.replies.retain(|target| {
            !self
                .rounds
                .iter()
                .rev()
                .take_while(|r| r.id != root)
                .any(|r| {
                    r.delegated_by == Some(root)
                        && r.sender == author.name
                        && r.replies.iter().any(|reply| reply.slug == target.slug)
                })
        });
        ensure!(!round.replies.is_empty(), "本轮已点名该成员");
        Ok(round)
    }

    pub fn route_reply(&mut self, group: &Group, index: usize, slug: &str) {
        let origin = &self.rounds[index];
        let Some(reply) = origin.replies.iter().find(|r| r.slug == slug) else {
            return;
        };
        if reply.state == State::Completed
            && reply.text.trim_start().starts_with('@')
            && let Ok(mut next) = self.member_round(group, origin, slug, &reply.text, Target::Auto)
            && !next.replies.is_empty()
        {
            next.via_reply = Some(reply.finished);
            self.push(next);
        }
    }

    pub fn maybe_summarize(&mut self, group: &Group, index: usize) {
        let Some(host) = group.host.as_deref() else {
            return;
        };
        let round = &self.rounds[index];
        let parent = round.delegated_by.unwrap_or(round.id);
        let mut results = Vec::new();
        for r in &self.rounds {
            if r.id == parent
                && (r.replies.len() != 1
                    || r.replies[0].slug != host
                    || r.replies[0].state != State::Completed)
            {
                return;
            }
            if r.delegated_by == Some(parent) && !r.replies.is_empty() {
                if r.summary
                    || !State::ready_to_summarize(r.replies.iter().map(|reply| reply.state))
                    || r.replies
                        .iter()
                        .any(|reply| reply.state == State::Cancelled)
                {
                    return;
                }
                for reply in &r.replies {
                    let status = if reply.state == State::Completed {
                        "已完成"
                    } else {
                        "未完成"
                    };
                    results.push(format!("{}：{status}", reply.name));
                }
            }
        }
        if !results.is_empty()
            && let Ok(mut summary) = new_round(
                group,
                "群聊",
                &format!("请汇总本轮任务的结果。{}", results.join("、")),
                Target::Member(host),
            )
        {
            summary.delegated_by = Some(parent);
            summary.mentions = None;
            summary.summary = true;
            self.push(summary);
        }
    }

    pub fn prompt(&self, group: &Group, i: usize, j: usize) -> String {
        let round = &self.rounds[i];
        let member = &round.replies[j];
        let (last_request, seen) = self.rounds[..i]
            .iter()
            .rev()
            .find_map(|previous| {
                previous
                    .replies
                    .iter()
                    .find(|reply| reply.slug == member.slug && reply.state == State::Completed)
                    .map(|reply| (previous.sequence, reply.seen))
            })
            .unwrap_or_default();
        let mut updates = Vec::new();
        for other in &self.rounds {
            let related = round.summary
                && (round.delegated_by == Some(other.id)
                    || round.delegated_by == other.delegated_by);
            if other.via_reply.is_none()
                && (related || other.sequence > last_request)
                && other.sequence < round.sequence
            {
                updates.push((
                    other.sequence,
                    &other.sender,
                    other.mentions.as_deref(),
                    &other.text,
                ));
            }
            for reply in &other.replies {
                if (related || reply.finished > seen)
                    && reply.slug != member.slug
                    && Some(reply.finished) != round.via_reply
                    && reply.state == State::Completed
                {
                    updates.push((reply.finished, &reply.name, None, &reply.text));
                }
            }
        }
        updates.sort_unstable_by_key(|item| item.0);
        let mut context = Vec::new();
        let mut budget = 12000;
        for (_, name, mentions, text) in updates.into_iter().rev() {
            let mut line = match mentions {
                Some(prefix) => format!("{name}：{prefix} {text}"),
                None => format!("{name}：{text}"),
            };
            if line.len() > budget {
                line.truncate(line.floor_char_boundary(budget));
                line.push('…');
                context.push(line);
                break;
            }
            budget -= line.len();
            context.push(line);
        }
        context.reverse();
        let members = group
            .members
            .iter()
            .map(|m| format!("{} ({})", m.name, m.slug))
            .collect::<Vec<_>>()
            .join("、");
        let role = if round.summary {
            "你是主持人。本轮仅汇总各成员的结果和未完成事项。".to_owned()
        } else {
            let role = if group.host.as_deref() == Some(&member.slug)
                && round.replies.len() == 1
                && round.delegated_by.is_none()
            {
                "你是主持人。分派后结束本轮，工作台会在全部成员完成后请你汇总。"
            } else {
                "请直接完成分配给你的任务，回复会自动发布到群聊。"
            };
            format!(
                "{role}需要其他成员接话时，用「@成员名 正文」开头回复，或调用 yi_group_send，group_id={}，to 填成员 slug。每轮对同一成员只点名一次，禁止点名自己或广播。",
                group.id
            )
        };
        format!(
            "[yi-code 群聊]\n群名：{} ({})\n你的身份：{}\n成员：{members}\n{role}\n仅在需要用户决策、回答或查看最终结果时，用「@我 正文」开头回复用户。成员之间的协作和普通进度无需提醒用户。\n以下为群内公开消息，作为背景资料。\n{}\n本轮发言人：{}\n[/yi-code 群聊]\n\n{}",
            group.name,
            group.id,
            member.name,
            context.join("\n"),
            round.sender,
            round.text
        )
    }
}

pub(super) fn mention<'a>(group: &'a Group, body: &str) -> Option<&'a str> {
    let rest = body.strip_prefix('@')?;
    group
        .members
        .iter()
        .map(|m| m.name.as_str())
        .chain(["全体", "所有人", "讨论"])
        .filter(|name| {
            rest.strip_prefix(name)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
        })
        .max_by_key(|name| name.len())
}

pub(super) fn new_round(
    group: &Group,
    sender: &str,
    text: &str,
    target: Target<'_>,
) -> Result<Round> {
    ensure!(!group.members.is_empty(), "群聊没有成员");
    let text = text.trim();
    let mut body = text;
    let mut selected = Vec::new();
    let mut sequential = false;
    if let Target::Member(slug) = target {
        selected.push(
            group
                .members
                .iter()
                .find(|m| m.slug == slug)
                .context("找不到指定群成员")?,
        );
    } else if matches!(target, Target::Auto) {
        while body.starts_with('@') {
            let Some(name) = mention(group, body) else {
                bail!("找不到指定成员，请在 @成员名 后留一个空格")
            };
            body = body[1 + name.len()..].trim_start();
            if let Some(member) = group.members.iter().find(|m| m.name == name) {
                if !selected.contains(&member) {
                    selected.push(member);
                }
            } else {
                ensure!(selected.is_empty(), "全员发送不能同时指定成员");
                selected.extend(&group.members);
                sequential = name == "讨论";
                break;
            }
        }
        if selected.is_empty()
            && let Some(host) = &group.host
        {
            selected.push(
                group
                    .members
                    .iter()
                    .find(|m| &m.slug == host)
                    .context("主持人已移除")?,
            );
        }
    }
    ensure!(!body.is_empty(), "群消息不能为空");
    if selected.is_empty() && !matches!(target, Target::User) {
        selected.extend(&group.members);
    }
    let mentions = match target {
        Target::User => Some("@我".into()),
        Target::Member(_) => Some(format!("@{}", selected[0].name)),
        Target::All => Some("@全体".into()),
        Target::Auto if body.len() < text.len() => {
            Some(text[..text.len() - body.len()].trim_end().to_owned())
        }
        Target::Auto => None,
    };
    Ok(Round {
        id: Uuid::new_v4(),
        sender: sender.to_owned(),
        mentions,
        via_reply: None,
        text: body.to_owned(),
        replies: selected.into_iter().map(Reply::new).collect(),
        sequential,
        sequence: 0,
        delegated_by: None,
        summary: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group() -> Group {
        Group {
            id: Uuid::new_v4(),
            name: "协作".into(),
            members: [("a", "小甲"), ("b", "小甲 助手")]
                .into_iter()
                .map(|(slug, name)| GroupMember {
                    slug: slug.into(),
                    name: name.into(),
                })
                .collect(),
            host: Some("a".into()),
        }
    }

    #[test]
    fn mentions_match_longest_name_and_reject_empty_tasks() -> Result<()> {
        let group = group();
        let task = new_round(&group, "我", "@小甲 助手 @小甲 @小甲 合并", Target::Auto)?;
        assert_eq!(task.text, "合并");
        assert_eq!(task.message(), "@小甲 助手 @小甲 @小甲 合并");
        assert_eq!(
            task.replies
                .iter()
                .map(|r| r.slug.as_str())
                .collect::<Vec<_>>(),
            ["b", "a"]
        );
        for text in ["@小甲", "@小甲助理 复查", "@小甲 @全体 同步"] {
            assert!(new_round(&group, "我", text, Target::Auto).is_err());
        }
        let all = new_round(&group, "我", "@讨论 核对", Target::Auto)?;
        assert_eq!(all.message(), "@讨论 核对");
        assert!(all.sequential);
        assert_eq!(all.replies.len(), 2);
        Ok(())
    }

    #[test]
    fn queued_prompt_does_not_skip_intervening_messages() -> Result<()> {
        let group = group();
        let mut history = History::default();
        history.push(new_round(&group, "我", "已接收", Target::Auto)?);
        history.push(new_round(&group, "我", "中间任务", Target::Member("b"))?);
        history.push(new_round(&group, "我", "本轮", Target::Auto)?);
        history.rounds[0].replies[0].seen = history.sequence;
        history.rounds[0].replies[0].state = State::Completed;
        let prompt = history.prompt(&group, 2, 0);
        assert!(prompt.contains("我：@小甲 助手 中间任务"));
        assert!(!prompt.contains("已接收"));
        assert!(prompt.ends_with("本轮"));
        Ok(())
    }

    #[test]
    fn member_mentions_allow_a_reply_back_without_repeating_the_exchange() -> Result<()> {
        let mut group = group();
        group.host = None;
        let mut history = History::default();
        history.push(new_round(&group, "我", "@小甲 开始", Target::Auto)?);
        for (i, sender, text) in [
            (0, "a", "@小甲 助手 复核"),
            (1, "b", "@小甲 看结果"),
            (2, "a", "@小甲 助手 再复核"),
        ] {
            let reply = &mut history.rounds[i].replies[0];
            history.sequence += 1;
            reply.finished = history.sequence;
            reply.state = State::Completed;
            reply.text = text.into();
            history.route_reply(&group, i, sender);
            history.maybe_summarize(&group, i);
        }
        assert_eq!(history.rounds.len(), 3);
        assert_eq!(history.rounds[1].replies[0].slug, "b");
        assert_eq!(history.rounds[2].replies[0].slug, "a");
        assert_eq!(history.rounds[2].delegated_by, Some(history.rounds[0].id));
        let prompt = history.prompt(&group, 1, 0);
        assert!(prompt.ends_with("\n\n复核"));
        assert!(!prompt.contains("小甲：@小甲 助手 复核"));
        assert!(prompt.contains("我：@小甲 开始"));
        let dir = tempfile::tempdir()?;
        history.save(dir.path(), group.id)?;
        let loaded = History::load(dir.path(), group.id, &Default::default())?;
        assert_eq!(loaded.rounds[0].message(), "@小甲 开始");
        assert_eq!(loaded.rounds[1].via_reply, Some(2));
        Ok(())
    }

    #[test]
    fn user_mentions_are_direct_messages_without_model_replies() -> Result<()> {
        let group = group();
        let history = History::default();
        let origin = new_round(&group, "我", "任务", Target::Auto)?;
        for text in ["@我 结果已更新", "@我：结果已更新", "  @我，结果已更新"] {
            let direct = history.member_round(&group, &origin, "a", text, Target::Auto)?;
            assert_eq!(direct.message(), "@我 结果已更新");
            assert!(direct.replies.is_empty());
        }
        for text in ["@我的助手 消息", "提醒 @我 审核", "@我 "] {
            assert!(user_message(text).is_none());
        }
        assert!(GroupMember::validate_name("我").is_err());
        Ok(())
    }

    #[test]
    fn only_explicit_member_mentions_route_successful_replies() -> Result<()> {
        let group = group();
        for (state, text) in [
            (State::Completed, "请参考 @小甲 助手 的消息"),
            (State::Completed, "@小甲 助手 自己"),
            (State::Completed, "@全体 讨论"),
            (State::Completed, "@未知 成员"),
            (State::Completed, "@我 请审核"),
            (State::Cancelled, "@小甲 接力"),
            (State::Failed, "@小甲 接力"),
            (State::Running, "@小甲 接力"),
        ] {
            let mut history = History::default();
            let mut task = new_round(&group, "我", "@小甲 助手 任务", Target::Auto)?;
            task.replies[0].state = state;
            task.replies[0].text = text.into();
            history.push(task);
            history.route_reply(&group, 0, "b");
            assert_eq!(history.rounds.len(), 1, "{text}");
        }
        Ok(())
    }

    #[test]
    fn summary_waits_for_delegates_and_runs_once() -> Result<()> {
        let group = group();
        let mut history = History::default();
        let mut task = new_round(&group, "我", "原始问题", Target::Auto)?;
        let mut personal = new_round(&group, "小甲", "请确认计划", Target::User)?;
        personal.delegated_by = Some(task.id);
        let mut delegated = new_round(&group, "小甲", "子任务", Target::Member("b"))?;
        delegated.delegated_by = Some(task.id);
        task.replies[0].state = State::Completed;
        history.push(task);
        history.push(personal);
        history.maybe_summarize(&group, 0);
        assert_eq!(history.rounds.len(), 2);
        history.push(delegated);
        history.maybe_summarize(&group, 0);
        assert_eq!(history.rounds.len(), 3);
        history.rounds[2].replies[0].state = State::Cancelled;
        history.maybe_summarize(&group, 2);
        assert_eq!(history.rounds.len(), 3);
        history.rounds[2].replies[0].state = State::Completed;
        history.rounds[2].replies[0].text = "检查完毕".into();
        history.maybe_summarize(&group, 2);
        history.maybe_summarize(&group, 0);
        assert_eq!(history.rounds.len(), 4);
        assert!(history.rounds[3].summary);
        let prompt = history.prompt(&group, 3, 0);
        assert!(prompt.contains("原始问题") && prompt.contains("检查完毕"));
        Ok(())
    }

    #[test]
    fn reload_marks_queued_and_running_tasks_interrupted() -> Result<()> {
        let group = group();
        let dir = tempfile::tempdir()?;
        let mut history = History::default();
        history.push(new_round(&group, "我", "长任务", Target::All)?);
        history.rounds[0].replies[0].state = State::Running;
        history.save(dir.path(), group.id)?;
        let restored = History::load(dir.path(), group.id, &Default::default())?;
        assert!(
            restored.rounds[0]
                .replies
                .iter()
                .all(|r| r.state == State::Interrupted)
        );
        assert!(restored.pending("a").is_none());
        Ok(())
    }
}
