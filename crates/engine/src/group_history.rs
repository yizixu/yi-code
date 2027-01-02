use crate::i18n::t;
use crate::store::{Group, GroupMember, Library, TaskState as State};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;
use yi_session::{ReplyOutcome, Session, SessionStatus, attachment::Attachments};

mod execution;
mod management;
pub use execution::{Execution, GroupHost, drive, stop};
pub use management::{new_member, validate_change};

#[derive(Clone, Copy)]
pub enum Target<'a> {
    Auto,
    All,
    Member(&'a str),
    User,
}

pub fn user_message(text: &str) -> Option<&str> {
    let trimmed = text.trim();
    let rest = trimmed.strip_prefix("@我").or_else(|| {
        let after_at = trimmed.strip_prefix('@')?;
        after_at
            .get(..2)
            .filter(|prefix| prefix.eq_ignore_ascii_case("me"))
            .map(|_| &after_at[2..])
    })?;
    if !rest.starts_with(char::is_whitespace) && !rest.starts_with(['：', ':', '，', ',']) {
        return None;
    }
    let body = rest.trim_start_matches(['：', ':', '，', ',']).trim_start();
    (!body.is_empty()).then_some(body)
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Reply {
    pub slug: String,
    pub name: String,
    pub state: State,
    pub text: String,
    pub error: Option<String>,
    pub seen: usize,
    pub finished: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at_ms: Option<i64>,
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
            started_at_ms: None,
            completed_at_ms: None,
        }
    }

    pub fn elapsed(&self) -> Option<std::time::Duration> {
        let start = self.started_at_ms?;
        let end = self.completed_at_ms?;
        u64::try_from(end.saturating_sub(start))
            .ok()
            .map(std::time::Duration::from_millis)
    }

    pub fn completed_at(&self) -> Option<chrono::DateTime<chrono::Local>> {
        chrono::DateTime::from_timestamp_millis(self.completed_at_ms?)
            .map(|dt| dt.with_timezone(&chrono::Local))
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Round {
    pub id: Uuid,
    pub sender: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mentions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_reply: Option<usize>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Attachments::is_empty")]
    pub attachments: Attachments,
    pub replies: Vec<Reply>,
    pub sequential: bool,
    pub sequence: usize,
    pub delegated_by: Option<Uuid>,
    pub summary: bool,
}

impl Round {
    pub fn ready(&self, index: usize) -> bool {
        self.replies[index].state == State::Queued
            && !(self.sequential && self.replies[..index].iter().any(|r| r.state.active()))
    }

    pub fn receipt(&self, group_id: Uuid) -> Value {
        let members = self.replies.iter().map(|r| &r.slug).collect::<Vec<_>>();
        json!({"group_id":group_id,"round_id":self.id,"members":members})
    }

    pub fn message(&self) -> String {
        match &self.mentions {
            Some(prefix) if self.text.is_empty() => prefix.clone(),
            Some(prefix) => format!("{prefix} {}", self.text),
            None => self.text.clone(),
        }
    }
}

#[derive(Clone)]
pub struct GroupResult {
    pub id: Uuid,
    pub text: String,
    pub state: State,
    pub error: Option<String>,
}

impl GroupResult {
    pub fn interrupted(id: Uuid, text: String, error: &str) -> Self {
        Self {
            id,
            text,
            state: State::Interrupted,
            error: Some(error.to_owned()),
        }
    }

    pub fn from_outcome(id: Uuid, text: String, outcome: &ReplyOutcome) -> Self {
        let (state, error) = outcome.status();
        Self {
            id,
            text,
            state,
            error: error.map(str::to_owned),
        }
    }
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct History {
    pub rounds: Vec<Round>,
    pub sequence: usize,
}

pub fn directory(root: &Path) -> PathBuf {
    root.join("group-chats")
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
        let mut log: Self = yi_session::storage::read_json(&path)
            .context(t("Failed to read group chat history", "读取群聊历史失败"))?;
        let continuing = log
            .rounds
            .iter()
            .flat_map(|r| &r.replies)
            .any(|r| r.state.active() && background.contains_key(&r.slug));
        let mut interrupted = false;
        for round in &mut log.rounds {
            for reply in &mut round.replies {
                if reply.state.active()
                    && !(continuing
                        && (reply.state == State::Queued || background.contains_key(&reply.slug)))
                {
                    reply.state = State::Interrupted;
                    reply.error = Some(
                        t(
                            "The previous run was interrupted; check member sessions and retry",
                            "上次运行已中断，请核对成员会话后重试",
                        )
                        .into(),
                    );
                    interrupted = true;
                }
            }
        }
        if interrupted {
            log.save(dir, id)?;
        }
        Ok(log)
    }

    fn save(&self, dir: &Path, id: Uuid) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        crate::store::save_json(dir, &format!("{id}.json"), self)
            .context(t("Failed to save group chat history", "保存群聊记录失败"))
    }

    fn push(&mut self, mut round: Round) {
        self.sequence += 1;
        round.sequence = self.sequence;
        self.rounds.push(round);
    }

    pub fn seed_context(
        &mut self,
        dir: &Path,
        id: Uuid,
        sender: String,
        text: String,
    ) -> Result<()> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        self.push(Round {
            id: Uuid::new_v4(),
            sender,
            mentions: None,
            via_reply: None,
            text: trimmed.to_owned(),
            attachments: Attachments::default(),
            replies: Vec::new(),
            sequential: false,
            sequence: 0,
            delegated_by: None,
            summary: false,
        });
        self.save(dir, id)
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

    pub fn running(&self, slug: &str) -> Option<Uuid> {
        let (i, j) = self.pending(slug)?;
        let round = &self.rounds[i];
        (round.replies[j].state == State::Running).then_some(round.id)
    }

    fn start(&mut self, group: &Group, i: usize, j: usize) -> (Uuid, String, String, Attachments) {
        let prompt = self.prompt(group, i, j);
        let round = &mut self.rounds[i];
        let base_display = crate::tf!(
            "[Group · {}] {}: {}",
            "[群聊 · {}] {}：{}",
            group.name,
            round.sender,
            round.message()
        );
        let display = round.attachments.prompt_text(&base_display).into_owned();
        let attachments = round.attachments.clone();
        round.replies[j].state = State::Running;
        round.replies[j].seen = self.sequence;
        round.replies[j].started_at_ms = Some(chrono::Utc::now().timestamp_millis());
        round.replies[j].completed_at_ms = None;
        (round.id, prompt, display, attachments)
    }

    fn fail_dispatch(&mut self, group: &Group, i: usize, j: usize, error: String) {
        let reply = &mut self.rounds[i].replies[j];
        reply.state = State::Failed;
        reply.error = Some(error);
        reply.completed_at_ms = Some(chrono::Utc::now().timestamp_millis());
        self.maybe_summarize(group, i);
    }

    // Ignore stale Worker results after cancellation or replay of a completed turn.
    fn finish(&mut self, group: &Group, slug: &str, result: GroupResult) -> Option<bool> {
        let (i, j) = self.pending(slug)?;
        let round = &mut self.rounds[i];
        let reply = &mut round.replies[j];
        if round.id != result.id || reply.state != State::Running {
            return None;
        }
        self.sequence += 1;
        reply.finished = self.sequence;
        reply.text = result.text;
        reply.state = result.state;
        reply.error = result.error;
        reply.completed_at_ms = Some(chrono::Utc::now().timestamp_millis());
        let to_user = reply.state == State::Completed && user_message(&reply.text).is_some();
        if !to_user {
            self.route_reply(group, i, slug);
        }
        self.maybe_summarize(group, i);
        Some(to_user)
    }

    fn cancel(&mut self, member: Option<&str>, stream: impl Fn(&str) -> String) {
        for reply in self.rounds.iter_mut().flat_map(|r| &mut r.replies) {
            if reply.state.active() && member.is_none_or(|slug| slug == reply.slug) {
                if reply.state == State::Running {
                    reply.text = stream(&reply.slug);
                    reply.completed_at_ms = Some(chrono::Utc::now().timestamp_millis());
                }
                reply.state = State::Cancelled;
            }
        }
    }

    pub fn status(&self, group: &Group, status: impl Fn(&str) -> Option<SessionStatus>) -> Value {
        let members = group
            .members
            .iter()
            .map(|m| {
                let state = match status(&m.slug) {
                    Some(SessionStatus::Approval) => "awaiting_approval",
                    Some(SessionStatus::Question) => "awaiting_answer",
                    _ => match self
                        .pending(&m.slug)
                        .map(|(i, j)| self.rounds[i].replies[j].state)
                    {
                        Some(State::Queued) => "queued",
                        Some(State::Running) => "running",
                        _ => "idle",
                    },
                };
                json!({"member_id":m.slug,"name":m.name,"state":state})
            })
            .collect::<Vec<_>>();
        json!({"group_id":group.id,"members":members,"rounds":self.rounds.len()})
    }

    pub fn round_status<'a>(
        &self,
        id: Uuid,
        round_id: Uuid,
        session: impl Fn(&str) -> Option<&'a Session>,
        stream: impl Fn(&str) -> String,
    ) -> Result<Value> {
        let round = self
            .rounds
            .iter()
            .find(|r| r.id == round_id)
            .context(t("Group chat round not found", "找不到指定群聊轮次"))?;
        let mut rounds = vec![round.clone()];
        rounds.extend(
            self.rounds
                .iter()
                .filter(|r| r.delegated_by == Some(round_id))
                .cloned(),
        );
        let mut state = (0, "completed");
        for reply in rounds.iter_mut().flat_map(|r| &mut r.replies) {
            let current = match reply.state {
                State::Running => {
                    reply.text = stream(&reply.slug);
                    match session(&reply.slug) {
                        Some(core) if !core.permissions().is_empty() => (7, "awaiting_approval"),
                        Some(core) if !core.questions().is_empty() => (6, "awaiting_answer"),
                        _ => (5, "running"),
                    }
                }
                State::Queued => (4, "queued"),
                State::Failed => (3, "failed"),
                State::Interrupted => (2, "interrupted"),
                State::Cancelled => (1, "cancelled"),
                State::Completed => (0, "completed"),
            };
            state = state.max(current);
        }
        Ok(
            json!({"group_id":id, "round_id":round_id, "state":state.1, "replies":rounds[0].replies, "related":&rounds[1..]}),
        )
    }

    pub fn read(&self, limit: usize, stream: impl Fn(&str) -> String) -> Result<Value> {
        let mut recent = self.rounds[self.rounds.len().saturating_sub(limit)..].to_vec();
        for reply in recent
            .iter_mut()
            .flat_map(|r| &mut r.replies)
            .filter(|r| r.state == State::Running)
        {
            reply.text = stream(&reply.slug);
        }
        Ok(serde_json::to_value(recent)?)
    }

    pub fn sent_round(
        &self,
        library: &Library,
        group: &Group,
        sender: Option<&str>,
        text: &str,
        target: Target<'_>,
        active: impl FnOnce(&str) -> Option<Uuid>,
    ) -> Result<Round> {
        self.sent_round_with_attachments(
            library,
            group,
            sender,
            text,
            Attachments::default(),
            target,
            active,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn sent_round_with_attachments(
        &self,
        library: &Library,
        group: &Group,
        sender: Option<&str>,
        text: &str,
        attachments: Attachments,
        target: Target<'_>,
        active: impl FnOnce(&str) -> Option<Uuid>,
    ) -> Result<Round> {
        if let Some(sender) = sender.filter(|slug| group.members.iter().any(|m| m.slug == *slug)) {
            let parent = active(sender).context(t(
                "Mention other members within the current group chat round",
                "请在当前群聊轮次内点名其他成员",
            ))?;
            let origin = self.rounds.iter().find(|r| r.id == parent).context(t(
                "Current group chat round not found",
                "找不到当前群聊轮次",
            ))?;
            self.member_round(group, origin, sender, text, target)
        } else {
            let author = sender
                .and_then(|slug| library.session_workspace(slug))
                .map(|(_, _, session)| crate::tf!("Session \"{}\"", "会话「{}」", session.name));
            new_round_with_attachments(
                group,
                author.as_deref().unwrap_or_else(|| t("Me", "我")),
                text,
                attachments,
                target,
            )
        }
    }

    fn member_round(
        &self,
        group: &Group,
        origin: &Round,
        sender: &str,
        text: &str,
        target: Target<'_>,
    ) -> Result<Round> {
        let author = origin.replies.iter().find(|r| r.slug == sender).context(t(
            "Speaker is not part of the current round",
            "发言人不在当前轮次中",
        ))?;
        let root = origin.delegated_by.unwrap_or(origin.id);
        if matches!(target, Target::Auto)
            && let Some(body) = user_message(text)
        {
            let mut message = new_round(group, &author.name, body, Target::User)?;
            message.delegated_by = Some(root);
            return Ok(message);
        }
        ensure!(
            !origin.summary,
            t(
                "Cannot mention other members during a summary round",
                "汇总轮次不能继续点名其他成员"
            )
        );
        ensure!(
            matches!(target, Target::Member(_))
                || matches!(target, Target::Auto) && text.trim_start().starts_with('@'),
            t(
                "Use @member or --to to specify another group member",
                "请用 @成员名 或 --to 指定其他群成员"
            )
        );
        let mut round = new_round(group, &author.name, text, target)?;
        ensure!(
            round.replies.iter().all(|r| r.slug != sender),
            t(
                "Group members can only mention other members, not themselves or everyone",
                "群成员只能点名其他成员，不能点名自己或广播"
            )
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
        ensure!(
            !round.replies.is_empty(),
            t(
                "This member has already been mentioned in this round",
                "本轮已点名该成员"
            )
        );
        Ok(round)
    }

    fn route_reply(&mut self, group: &Group, index: usize, slug: &str) {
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

    fn maybe_summarize(&mut self, group: &Group, index: usize) {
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
                        t("Completed", "已完成")
                    } else {
                        t("Incomplete", "未完成")
                    };
                    let member_name = &reply.name;
                    results.push(crate::tf!(
                        "{member_name}: {status}",
                        "{member_name}：{status}"
                    ));
                }
            }
        }
        if !results.is_empty() {
            let joined = results.join(t(", ", "、"));
            if let Ok(mut summary) = new_round(
                group,
                t("Group", "群聊"),
                &crate::tf!(
                    "Please summarize the results of this round's tasks. {joined}",
                    "请汇总本轮任务的结果。{joined}"
                ),
                Target::Member(host),
            ) {
                summary.delegated_by = Some(parent);
                summary.mentions = None;
                summary.summary = true;
                self.push(summary);
            }
        }
    }

    fn prompt(&self, group: &Group, i: usize, j: usize) -> String {
        const TOTAL_CONTEXT_BUDGET: usize = 12000;
        const SINGLE_ENTRY_BUDGET: usize = 4000;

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
        let mut updates: Vec<(usize, &str, Option<&str>, String)> = Vec::new();
        for other in &self.rounds {
            let related = round.summary
                && (round.delegated_by == Some(other.id)
                    || round.delegated_by == other.delegated_by);
            if other.via_reply.is_none()
                && (related || other.sequence > last_request)
                && other.sequence < round.sequence
            {
                let mut body = other.attachments.prompt_text(&other.text).into_owned();
                if !other.attachments.images.is_empty() {
                    let names = other
                        .attachments
                        .images
                        .iter()
                        .map(|img| img.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    if !body.is_empty() {
                        body.push(' ');
                    }
                    body.push_str(&crate::tf!("[Images: {names}]", "[附图：{names}]"));
                }
                let normalized_mentions = match other.mentions.as_deref() {
                    Some("@我" | "@me") => Some(t("@User", "@用户")),
                    other_mention => other_mention,
                };
                updates.push((other.sequence, &other.sender, normalized_mentions, body));
            }
            for reply in &other.replies {
                if (related || reply.finished > seen)
                    && reply.slug != member.slug
                    && Some(reply.finished) != round.via_reply
                    && reply.state == State::Completed
                {
                    let normalized_body = match user_message(&reply.text) {
                        Some(body) => crate::tf!("@User {body}", "@用户 {body}"),
                        None => reply.text.clone(),
                    };
                    updates.push((reply.finished, &reply.name, None, normalized_body));
                }
            }
        }
        updates.sort_unstable_by_key(|item| item.0);
        let mut context = Vec::new();
        let mut budget = TOTAL_CONTEXT_BUDGET;
        for (_, name, mentions, text) in updates.into_iter().rev() {
            let mut line = match mentions {
                Some(prefix) if text.is_empty() => {
                    crate::tf!("{name}: {prefix}", "{name}：{prefix}")
                }
                Some(prefix) => crate::tf!("{name}: {prefix} {text}", "{name}：{prefix} {text}"),
                None => crate::tf!("{name}: {text}", "{name}：{text}"),
            };
            if line.len() > SINGLE_ENTRY_BUDGET {
                line.truncate(line.floor_char_boundary(SINGLE_ENTRY_BUDGET));
                line.push('…');
            }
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
            .join(t(", ", "、"));
        let role = if round.summary {
            t(
                "You are the host. In this round, only summarize each member's results and any incomplete items.",
                "你是主持人。本轮仅汇总各成员的结果和未完成事项。",
            )
            .to_owned()
        } else {
            let role = if group.host.as_deref() == Some(&member.slug)
                && round.replies.len() == 1
                && round.delegated_by.is_none()
            {
                t(
                    "You are the host. Finish your turn after delegating; the workspace will ask you to summarize once all members finish.",
                    "你是主持人。分派后结束本轮，工作台会在全部成员完成后请你汇总。",
                )
            } else {
                t(
                    "Complete the task assigned to you directly; your reply will be posted to the group chat automatically.",
                    "请直接完成分配给你的任务，回复会自动发布到群聊。",
                )
            };
            let group_id = group.id;
            crate::tf!(
                "{role} To hand off to another member, start your reply with \"@member message\" or call yi_group_send with group_id={group_id} and the member's slug in `to`. Mention each member at most once per round; do not mention yourself or broadcast.",
                "{role}需要其他成员接话时，用「@成员名 正文」开头回复，或调用 yi_group_send，group_id={group_id}，to 填成员 slug。每轮对同一成员只点名一次，禁止点名自己或广播。"
            )
        };
        let is_direct_user_turn = round.delegated_by.is_none()
            && round.via_reply.is_none()
            && matches!(round.sender.as_str(), "我" | "Me");
        let mention_rule = if is_direct_user_turn {
            t(
                "This round is a direct prompt from the user: reply directly WITHOUT starting with \"@me\". Only start with \"@me question\" if you are blocked and need the user to clarify, approve, or decide something.",
                "本轮是用户直接发起的消息：正常回复请直接输出正文，不要加「@我」前缀；仅在遇到阻塞需要用户补充信息、授权或拍板时，才用「@我 问题说明」开头向用户提问。",
            )
        } else {
            t(
                "Do not add \"@me\" during routine collaboration between members; only start with \"@me message\" when you need the user to make a decision, answer a question, or review final deliverables.",
                "成员间协作和普通进度不要加「@我」；仅在需要用户决策、回答问题或验收最终产出时，才用「@我 正文」开头提醒用户。",
            )
        };
        let group_name = &group.name;
        let group_id = group.id;
        let member_name = &member.name;
        let context_text = context.join("\n");
        let sender = &round.sender;
        let round_text = if round.text.is_empty() && !round.attachments.is_empty() {
            t("Please review the attached content.", "请查看附带的内容。")
        } else {
            round.text.as_str()
        };
        crate::tf!(
            "[yi-code Group Chat]\nGroup: {group_name} ({group_id})\nYour identity: {member_name}\nMembers: {members}\n{role}\n{mention_rule}\nDo not call interactive question popup tools (such as ask_question or request_user_input) in group chat; if you hit a permission restriction, missing requirement, or decision point, finish your turn and ask in the group reply starting with \"@me question\".\nKeep group chat replies concise and focused on conclusions or key points. For long designs, detailed reports, or large code listings (over ~20 lines or 500 words), write the full content to \".yi-code/group-docs/<topic>.md\" in the workspace (unless the user specified another path) and post a short summary with a Markdown link like \"[<topic>.md](.yi-code/group-docs/<topic>.md)\".\nThe public group messages below are provided as background context.\n{context_text}\nCurrent speaker: {sender}\n[/yi-code Group Chat]\n\n{round_text}",
            "[yi-code 群聊]\n群名：{group_name} ({group_id})\n你的身份：{member_name}\n成员：{members}\n{role}\n{mention_rule}\n群聊中禁止调用交互式提问弹窗工具（如 ask_question / request_user_input）；若遇到权限受限、缺少信息或需用户确认的事项，请直接结束本轮并在群聊回复中用「@我 问题说明」向用户提问。\n群聊回复请保持简明扼要，聚焦结论与核心要点，避免长篇大论刷屏。若需输出长篇方案、详细报告或大段代码（如超过约 20 行或 500 字），除非用户指定了目标路径，请先将完整内容写入工作区「.yi-code/group-docs/<主题>.md」，在群里仅发精简摘要并附上 Markdown 文件链接（如「[<主题>.md](.yi-code/group-docs/<主题>.md)」）。\n以下为群内公开消息，作为背景资料。\n{context_text}\n本轮发言人：{sender}\n[/yi-code 群聊]\n\n{round_text}"
        )
    }
}

const BROADCAST_MENTIONS: [&str; 6] = ["全体", "所有人", "讨论", "all", "everyone", "discuss"];

pub fn mention<'a>(group: &'a Group, body: &str) -> Option<&'a str> {
    let rest = body.strip_prefix('@')?;
    let member_match = group
        .members
        .iter()
        .map(|m| m.name.as_str())
        .filter(|name| {
            rest.strip_prefix(name)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with(char::is_whitespace))
        });
    let keyword_match = BROADCAST_MENTIONS.into_iter().filter(|name| {
        rest.get(..name.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
            && rest[name.len()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
    });
    member_match
        .chain(keyword_match)
        .max_by_key(|name| name.len())
}

fn new_round(group: &Group, sender: &str, text: &str, target: Target<'_>) -> Result<Round> {
    new_round_with_attachments(group, sender, text, Attachments::default(), target)
}

fn new_round_with_attachments(
    group: &Group,
    sender: &str,
    text: &str,
    attachments: Attachments,
    target: Target<'_>,
) -> Result<Round> {
    ensure!(
        !group.members.is_empty(),
        t("Group chat has no members", "群聊没有成员")
    );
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
                .context(t("Group member not found", "找不到指定群成员"))?,
        );
    } else if matches!(target, Target::Auto) {
        while body.starts_with('@') {
            let Some(name) = mention(group, body) else {
                bail!(t(
                    "Member not found; add a space after @member",
                    "找不到指定成员，请在 @成员名 后留一个空格"
                ))
            };
            body = body[1 + name.len()..].trim_start();
            if let Some(member) = group.members.iter().find(|m| m.name == name) {
                if !selected.contains(&member) {
                    selected.push(member);
                }
            } else {
                ensure!(
                    selected.is_empty(),
                    t(
                        "Cannot combine a broadcast mention with specific members",
                        "全员发送不能同时指定成员"
                    )
                );
                selected.extend(&group.members);
                sequential = matches!(name, "讨论" | "discuss");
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
                    .context(t("Host has been removed", "主持人已移除"))?,
            );
        }
    }
    ensure!(
        !body.is_empty() || !attachments.is_empty(),
        t("Group message cannot be empty", "群消息不能为空")
    );
    if selected.is_empty() && !matches!(target, Target::User) {
        selected.extend(&group.members);
    }
    let mentions = match target {
        Target::User => Some(t("@me", "@我").into()),
        Target::Member(_) => Some(format!("@{}", selected[0].name)),
        Target::All => Some(t("@all", "@全体").into()),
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
        attachments,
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
                .map(|(slug, name)| GroupMember::new(slug.into(), name.into()))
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
    fn scheduled_round_deduplicates_by_run_id_after_reload() -> Result<()> {
        let group = group();
        let dir = tempfile::tempdir()?;
        let mut history = History::default();
        let run_id = Uuid::new_v4();
        let text = "@小甲 助手 复核";
        let round = history
            .enqueue_scheduled(dir.path(), &group, run_id, text, Ok(()))?
            .unwrap();
        assert_eq!(round.id, run_id);
        assert_eq!(round.replies[0].slug, "b");

        let mut loaded = History::load(dir.path(), group.id, &Default::default())?;
        let busy = Err(anyhow::anyhow!("工作台繁忙"));
        assert!(
            loaded
                .enqueue_scheduled(dir.path(), &group, run_id, "", busy)?
                .is_none()
        );
        assert_eq!(loaded.rounds.len(), 1);
        assert!(
            loaded
                .enqueue_scheduled(dir.path(), &group, Uuid::new_v4(), text, Ok(()))?
                .is_some()
        );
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
        assert!(prompt.contains("我: @小甲 助手 中间任务"));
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
        assert!(!prompt.contains("小甲: @小甲 助手 复核"));
        assert!(prompt.contains("我: @小甲 开始"));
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
            assert_eq!(direct.message(), "@me 结果已更新");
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
    fn rejoining_discussion_advances_once_and_ignores_late_results() -> Result<()> {
        let group = group();
        let dir = tempfile::tempdir()?;
        let mut history = History::default();
        history.push(new_round(&group, "我", "@讨论 复核", Target::Auto)?);
        let (id, _, _, _) = history.start(&group, 0, 0);
        history.save(dir.path(), group.id)?;
        let background = [("a".to_owned(), Uuid::new_v4())].into();
        let mut history = History::load(dir.path(), group.id, &background)?;
        assert_eq!(history.running("a"), Some(id));
        assert!(!history.rounds[0].ready(0));
        assert!(!history.rounds[0].ready(1));
        let result =
            || GroupResult::from_outcome(id, "第一项已核对".into(), &ReplyOutcome::Completed);
        assert_eq!(history.finish(&group, "a", result()), Some(false));
        assert_eq!(history.finish(&group, "a", result()), None);
        assert!(history.rounds[0].ready(1));
        let (_, prompt, _, _) = history.start(&group, 0, 1);
        assert!(prompt.contains("小甲: 第一项已核对"));
        let progress = history.round_status(group.id, id, |_| None, |_| "检查中".into())?;
        assert_eq!(progress["state"], "running");
        assert_eq!(progress["replies"][1]["text"], "检查中");
        history.cancel(Some("b"), |_| "检查中".into());
        assert_eq!(history.finish(&group, "b", result()), None);
        let stopped = history.round_status(group.id, id, |_| None, |_| String::new())?;
        assert_eq!(stopped["state"], "cancelled");
        assert_eq!(stopped["replies"][1]["text"], "检查中");
        Ok(())
    }

    #[test]
    fn drive_retries_failed_writes_without_replaying_a_discussion() -> Result<()> {
        struct Host<'a> {
            dir: &'a Path,
            log: History,
            posted: Vec<(String, Uuid)>,
            result: Option<GroupResult>,
        }

        impl GroupHost for Host<'_> {
            fn history(&mut self, _: Uuid) -> Result<(&Path, &mut History)> {
                Ok((self.dir, &mut self.log))
            }

            fn execution(&self, slug: &str) -> Execution<'_> {
                if slug == "a"
                    && let Some(result) = &self.result
                {
                    return Execution::Finished(result.clone());
                }
                match self.posted.last() {
                    Some((member, id)) if member == slug => Execution::Running(*id),
                    _ => Execution::Inactive(None),
                }
            }

            fn stream(&self, _: &str) -> String {
                unreachable!()
            }
            fn cancel(&mut self, _: &str) -> Result<()> {
                unreachable!()
            }
            fn prepare(&mut self, _: &str) -> Result<bool> {
                Ok(true)
            }

            fn acknowledge(&mut self, _: Uuid, _: &str, _: bool) -> Result<()> {
                self.result = None;
                Ok(())
            }

            fn submit(
                &mut self,
                slug: &str,
                id: Uuid,
                _: String,
                _: String,
                _: Attachments,
            ) -> Result<()> {
                assert_eq!(self.log.running(slug), Some(id));
                self.posted.push((slug.into(), id));
                Ok(())
            }
        }

        let group = group();
        let dir = tempfile::tempdir()?;
        let blocked = tempfile::NamedTempFile::new()?;
        let id = Uuid::new_v4();
        let mut log = History::default();
        log.enqueue_scheduled(dir.path(), &group, id, "@讨论 复核", Ok(()))?;
        let mut host = Host {
            dir: blocked.path(),
            log,
            posted: Vec::new(),
            result: None,
        };
        assert!(drive(&mut host, &group).is_err());
        assert!(host.posted.is_empty() && host.log.rounds[0].ready(0));

        host.dir = dir.path();
        drive(&mut host, &group)?;
        let background = [("a".to_owned(), Uuid::new_v4())].into();
        host.log = History::load(dir.path(), group.id, &background)?;
        drive(&mut host, &group)?;
        assert_eq!(host.posted, [("a".to_owned(), id)]);

        let result = GroupResult::from_outcome(id, "已复核".into(), &ReplyOutcome::Completed);
        host.result = Some(result.clone());
        host.dir = blocked.path();
        assert!(drive(&mut host, &group).is_err());
        assert!(host.result.is_some() && !host.log.rounds[0].ready(1));
        host.dir = dir.path();
        drive(&mut host, &group)?;
        host.result = Some(result);
        drive(&mut host, &group)?;
        assert_eq!(host.posted, [("a".to_owned(), id), ("b".to_owned(), id)]);
        Ok(())
    }

    #[test]
    fn handoff_while_members_connect_preserves_queued_discussion() -> Result<()> {
        let group = group();
        let dir = tempfile::tempdir()?;
        let mut history = History::default();
        history.push(new_round(&group, "我", "@讨论 复核", Target::Auto)?);
        history.save(dir.path(), group.id)?;
        let background = [("a".to_owned(), Uuid::new_v4())].into();
        let restored = History::load(dir.path(), group.id, &background)?;
        assert_eq!(restored.ready("a"), Some((0, 0)));
        assert_eq!(restored.ready("b"), None);
        assert_eq!(restored.rounds[0].replies[1].state, State::Queued);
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
        let background = [("a".to_owned(), Uuid::new_v4())].into();
        let reloaded = History::load(dir.path(), group.id, &background)?;
        assert!(!reloaded.has_pending(&group));
        Ok(())
    }

    #[test]
    fn seeded_context_persists_and_feeds_first_member_round() -> Result<()> {
        let group = group();
        let dir = tempfile::tempdir()?;
        let mut history = History::default();
        history.seed_context(
            dir.path(),
            group.id,
            "继承自会话「重构」的上下文".into(),
            "  历史结论：保持 JSON 向后兼容  ".into(),
        )?;
        // Blank context is a no-op.
        history.seed_context(dir.path(), group.id, "空".into(), "   \n ".into())?;
        assert_eq!(history.rounds.len(), 1);
        assert!(history.rounds[0].replies.is_empty());

        let mut reloaded = History::load(dir.path(), group.id, &Default::default())?;
        assert_eq!(reloaded.rounds.len(), 1);
        assert_eq!(reloaded.rounds[0].text, "历史结论：保持 JSON 向后兼容");

        reloaded.push(new_round(&group, "我", "@all 继续评估", Target::Auto)?);
        let (_, prompt, _, _) = reloaded.start(&group, 1, 0);
        assert!(
            prompt.contains("历史结论：保持 JSON 向后兼容"),
            "first member prompt should include seeded context, got: {prompt}"
        );
        Ok(())
    }

    #[test]
    fn reply_records_start_and_completion_timing_with_backwards_compat() -> Result<()> {
        let group = group();
        let mut history = History::default();
        history.push(new_round(&group, "我", "1+1=?", Target::All)?);
        assert_eq!(history.rounds[0].replies[0].started_at_ms, None);
        assert_eq!(history.rounds[0].replies[0].completed_at_ms, None);
        assert_eq!(history.rounds[0].replies[0].elapsed(), None);

        let (id, _, _, _) = history.start(&group, 0, 0);
        assert!(history.rounds[0].replies[0].started_at_ms.is_some());
        assert_eq!(history.rounds[0].replies[0].completed_at_ms, None);

        let result = GroupResult::from_outcome(id, "2".into(), &ReplyOutcome::Completed);
        assert_eq!(history.finish(&group, "a", result), Some(false));
        let reply = &history.rounds[0].replies[0];
        assert!(reply.completed_at_ms.is_some());
        assert!(reply.elapsed().is_some());
        assert!(reply.completed_at().is_some());

        // Legacy JSON without timing fields still deserializes cleanly.
        let legacy_json = serde_json::json!({
            "slug": "a",
            "name": "甲",
            "state": "completed",
            "text": "2",
            "error": null,
            "seen": 1,
            "finished": 2
        });
        let legacy: Reply = serde_json::from_value(legacy_json)?;
        assert_eq!(legacy.started_at_ms, None);
        assert_eq!(legacy.completed_at_ms, None);
        assert_eq!(legacy.elapsed(), None);
        Ok(())
    }

    #[test]
    fn prompt_normalizes_user_mentions_caps_verbose_entries_and_guides_doc_links() -> Result<()> {
        let mut group = group();
        group.host = None;
        let mut history = History::default();

        // Round 0: early user requirement addressed to member b.
        history.push(new_round(
            &group,
            "我",
            "@小甲 助手 关键约束：必须保留旧版接口兼容",
            Target::Auto,
        )?);
        let (r0_id, _, _, _) = history.start(&group, 0, 0);
        let verbose_reply = format!("@我 结论如下：{}", "x".repeat(9500));
        history.finish(
            &group,
            "b",
            GroupResult::from_outcome(r0_id, verbose_reply, &ReplyOutcome::Completed),
        );

        // Round 1: second verbose reply from member b (>4000 bytes each; without per-entry cap,
        // 2 * 9500 > 12000 would completely evict Round 0's user prompt!).
        history.push(new_round(
            &group,
            "我",
            "@小甲 助手 补充第二点",
            Target::Auto,
        )?);
        let (r1_id, _, _, _) = history.start(&group, 1, 0);
        history.finish(
            &group,
            "b",
            GroupResult::from_outcome(
                r1_id,
                format!("@me 补充细节：{}", "y".repeat(9500)),
                &ReplyOutcome::Completed,
            ),
        );

        // Round 2: user now asks member a directly.
        history.push(new_round(&group, "我", "@小甲 你怎么看？", Target::Auto)?);
        let prompt = history.prompt(&group, 2, 0);

        // 1. Direct user turn instructs not to prefix routine answers with @me / @我,
        // forbids ask_question popups, and directs long docs to .yi-code/group-docs/.
        assert!(prompt.contains("ask_question"), "prompt={prompt}");
        assert!(prompt.contains(".yi-code/group-docs/"), "prompt={prompt}");
        assert!(
            prompt.contains("WITHOUT starting with \"@me\"")
                || prompt.contains("不要加「@我」前缀"),
            "prompt={prompt}"
        );

        // 2. Previous @我 / @me replies in background context are normalized to @User / @用户.
        assert!(
            !prompt.contains("小甲 助手: @我 ")
                && !prompt.contains("小甲 助手：@我 ")
                && !prompt.contains("小甲 助手: @me ")
                && !prompt.contains("小甲 助手：@me "),
            "raw @我/@me leaked into background context: {prompt}"
        );
        assert!(
            prompt.contains("@User 结论如下：") || prompt.contains("@用户 结论如下："),
            "expected normalized @User/@用户 in context: {prompt}"
        );

        // 3. Per-entry cap kept the early user requirement inside the 12,000-byte window.
        assert!(
            prompt.contains("关键约束：必须保留旧版接口兼容"),
            "early user prompt was evicted by verbose replies: {prompt}"
        );
        Ok(())
    }

    #[test]
    fn round_supports_attachment_only_messages_and_forwards_to_members() -> Result<()> {
        use yi_session::attachment::{FileAttachment, ImageAttachment};

        let group = group();
        let mut attachments = Attachments::default();
        attachments.images.push(ImageAttachment {
            name: "ui-bug.png".into(),
            mime_type: "image/png".into(),
            data: "iVBORw0KGgo=".into(),
            width: 320,
            height: 240,
        });
        attachments.files.push(FileAttachment {
            name: "spec.md".into(),
            uri: "file:///tmp/spec.md".into(),
        });

        let round = new_round_with_attachments(&group, "我", "@小甲", attachments, Target::Auto)?;
        assert_eq!(round.mentions.as_deref(), Some("@小甲"));
        assert_eq!(round.text, "");
        assert_eq!(round.message(), "@小甲");
        assert_eq!(round.attachments.images.len(), 1);
        assert_eq!(round.attachments.files.len(), 1);

        let mut history = History::default();
        history.push(round);
        let (id, _prompt, display, dispatched) = history.start(&group, 0, 0);
        assert_eq!(dispatched.images.len(), 1);
        assert_eq!(dispatched.files.len(), 1);
        assert!(display.contains("spec.md"), "display={display}");
        history.finish(
            &group,
            "a",
            GroupResult::from_outcome(id, "已看完截图".into(), &ReplyOutcome::Completed),
        );

        // Next round for member b sees the attached file & image name in background context.
        history.push(new_round(&group, "我", "@小甲 助手 接着看", Target::Auto)?);
        let next_prompt = history.prompt(&group, 1, 0);
        assert!(
            next_prompt.contains("ui-bug.png"),
            "next_prompt={next_prompt}"
        );
        assert!(next_prompt.contains("spec.md"), "next_prompt={next_prompt}");
        Ok(())
    }
}
