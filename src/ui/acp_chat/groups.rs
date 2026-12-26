use super::*;
use crate::group_history as history;
use crate::store::{Group, TaskState as State};
use anyhow::{Context as _, Result, anyhow, ensure};
use serde_json::{Value, json};

mod mentions;
mod panel;
pub(super) use history::GroupResult;
pub(in crate::ui) use history::Target;
use history::{History, Reply};
pub(super) use mentions::mention_items;

pub(in crate::ui) struct Groups {
    pub(in crate::ui) input: Entity<TextareaState>,
    dir: PathBuf,
    logs: HashMap<Uuid, Result<History, String>>,
    scroll: ScrollHandle,
    scroll_follow: panel::GroupScrollFollow,
    visible: usize,
}

impl Groups {
    pub(in crate::ui) fn new(
        dir: PathBuf,
        library: Option<&Library>,
        background: &std::collections::BTreeMap<String, Uuid>,
        send_key: SendKey,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(w, cx)
                .auto_grow(1, 6)
                .submit_on_enter(send_key == SendKey::Enter)
                .placeholder("发送群消息，输入 @ 指定成员…")
        });
        cx.subscribe_in(&input, w, |s, input, event, w, cx| {
            let Some(id) = s.view.library.active_group() else {
                return;
            };
            match event {
                InputEvent::Change => {
                    let text = input.read(cx).value();
                    s.chats.popup.close();
                    if let Some(trigger) =
                        input.update(cx, |input, cx| mentions::mention_trigger(input, w, cx))
                    {
                        s.chats.popup_surface = ChatSurface::Main;
                        s.chats.popup.trigger = Some(trigger);
                        s.chats.popup_scroll.scroll_to_item(0, ScrollStrategy::Top);
                    }
                    if text.trim().is_empty() {
                        s.ui_state.group_drafts.remove(&id);
                    } else {
                        s.ui_state.group_drafts.insert(id, text.to_string());
                    }
                    s.schedule_ui_state_save(cx);
                }
                InputEvent::PressEnter {
                    shift,
                    secondary: false,
                } => {
                    if !*shift && s.confirm_composer_popup(false, w, cx) {
                        return;
                    }
                    if !*shift && s.settings.general.send_key == SendKey::Enter {
                        s.send_group_input(w, cx);
                    } else {
                        input.update(cx, |input, cx| {
                            composer::continue_markdown_list_on_enter(input, w, cx);
                        });
                    }
                }
                InputEvent::Blur => s.chats.popup.close(),
                _ => {}
            }
            cx.notify();
        })
        .detach();
        cx.observe(&input, |s, input, cx| {
            if s.view.library.active_group().is_some()
                && let Some(trigger) = &s.chats.popup.trigger
                && input.read(cx).selected_range() != (trigger.range.end..trigger.range.end)
            {
                s.dismiss_composer_popup(cx);
            }
        })
        .detach();
        let mut logs = HashMap::new();
        if let Some(library) = library {
            for group in library.workspaces().flat_map(|(_, ws)| &ws.groups) {
                logs.insert(
                    group.id,
                    History::load(&dir, group.id, background).map_err(|e| format!("{e:#}")),
                );
            }
        }
        Self {
            input,
            dir,
            logs,
            scroll: ScrollHandle::new(),
            scroll_follow: panel::GroupScrollFollow::default(),
            visible: 40,
        }
    }

    fn log(&self, id: Uuid) -> Result<&History> {
        self.logs
            .get(&id)
            .context("群聊已移除")?
            .as_ref()
            .map_err(|e| anyhow!("{e}"))
    }

    pub(super) fn public_rounds(&self, id: Uuid) -> &[history::Round] {
        self.log(id).map_or(&[], |log| &log.rounds)
    }

    fn replace(&mut self, id: Uuid, log: History) -> Result<()> {
        log.save(&self.dir, id)?;
        self.logs.insert(id, Ok(log));
        Ok(())
    }

    fn pending(&self, id: Uuid, slug: &str) -> Option<&Reply> {
        let log = self.log(id).ok()?;
        let (i, j) = log.pending(slug)?;
        Some(&log.rounds[i].replies[j])
    }

    pub(super) fn running(&self, id: Uuid, slug: &str) -> Option<Uuid> {
        self.log(id).ok()?.running(slug)
    }
}

fn public_text(entries: &[Entry]) -> String {
    entries
        .iter()
        .filter_map(|entry| match entry {
            Entry::Message(RoleInChat::Agent, _, text, _) if !text.trim().is_empty() => {
                Some(text.as_str())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

impl GroupResult {
    pub(super) fn new(id: Uuid, entries: &[Entry], outcome: &ReplyOutcome) -> Self {
        Self::from_outcome(id, public_text(entries), outcome)
    }
}

impl Workspace {
    pub(super) fn background_member_lost(
        &mut self,
        slug: &str,
        error: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.view.library.member_group(slug)
            && let Some(id) = self.groups.running(group.id, slug)
            && let Some(chat) = self.chats.tasks.get_mut(slug)
        {
            chat.group_result = Some(GroupResult {
                id,
                text: String::new(),
                state: State::Interrupted,
                error: Some(error.to_owned()),
            });
            self.drive_member(slug, w, cx);
        }
    }

    pub(in crate::ui) fn validate_bot_change(&self, bot: &crate::store::Bot) -> Result<()> {
        for task in self
            .view
            .library
            .sessions()
            .filter(|s| s.is_group_member() && s.bot_id == Some(bot.id))
        {
            let pending = self
                .view
                .library
                .member_group(&task.slug)
                .is_some_and(|g| self.groups.pending(g.id, &task.slug).is_some());
            let busy = self.chats.tasks.get(&task.slug).is_some_and(|chat| {
                chat.cli_job.is_some() || !matches!(chat.core.phase, Phase::Offline | Phase::Idle)
            });
            ensure!(
                !pending && !busy && !self.ui_state.background_sessions.contains_key(&task.slug),
                "群成员「{}」正在工作，请在任务完成后保存 Bot。",
                task.name
            );
        }
        Ok(())
    }

    pub(in crate::ui) fn validate_group_change(
        &self,
        id: Uuid,
        next: Option<&Group>,
    ) -> Result<()> {
        if let Some((ws, group)) = self.view.library.group(id) {
            for member in &group.members {
                let retained =
                    next.is_some_and(|group| group.members.iter().any(|m| m.slug == member.slug));
                let busy = ws
                    .sessions
                    .iter()
                    .find(|s| s.slug == member.slug)
                    .is_some_and(|task| {
                        matches!(
                            self.chats.session_status(task),
                            SessionStatus::Running
                                | SessionStatus::Approval
                                | SessionStatus::Question
                                | SessionStatus::Connecting
                                | SessionStatus::Queued
                        )
                    });
                ensure!(
                    self.groups.pending(id, &member.slug).is_none() && (retained || !busy),
                    "群成员「{}」正在运行，请先停止或等待任务完成",
                    member.name
                );
            }
        }
        Ok(())
    }

    pub(in crate::ui) fn submit_group(
        &mut self,
        workspace: String,
        group: Group,
        additions: Vec<Conversation>,
        cx: &mut Context<Self>,
    ) {
        if let Err(e) = self.validate_group_change(group.id, Some(&group)) {
            self.push_notice(notices::NoticeLevel::Error, e.to_string(), cx);
            cx.notify();
            return;
        }
        self.run(Command::SaveGroup(workspace, group, additions), cx);
    }

    pub(in crate::ui) fn reconcile_groups(
        &mut self,
        cmd: &Command,
        previous: &Library,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Command::SaveGlobalBot(bot) = cmd
            && previous.global_bot(bot.id) != self.view.library.global_bot(bot.id)
        {
            for task in self
                .view
                .library
                .sessions()
                .filter(|s| s.is_group_member() && s.bot_id == Some(bot.id))
            {
                self.chats.archive(&task.slug);
            }
            if let Some(task) = self
                .view
                .library
                .session()
                .filter(|s| s.is_group_member() && s.bot_id == Some(bot.id))
            {
                self.open_chat(&task.slug.clone(), w, cx);
            }
        }
        if matches!(
            cmd,
            Command::SaveGroup(..)
                | Command::DeleteGroup(..)
                | Command::DeleteWorkspace(..)
                | Command::CleanMergedWorkspace { .. }
                | Command::DeleteProject(..)
        ) {
            let mut deleted = Vec::new();
            for group in previous.workspaces().flat_map(|(_, ws)| &ws.groups) {
                if self.view.library.group(group.id).is_none() {
                    self.groups.logs.remove(&group.id);
                    self.ui_state.group_drafts.remove(&group.id);
                    self.ui_state.unread_group_mentions.remove(&group.id);
                    self.schedule_ui_state_save(cx);
                    let path = self.groups.dir.join(format!("{}.json", group.id));
                    if let Err(error) = std::fs::remove_file(path)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        self.push_notice(
                            notices::NoticeLevel::Error,
                            format!("清理群聊历史失败：{error}"),
                            cx,
                        );
                    }
                }
                if !matches!(
                    cmd,
                    Command::DeleteWorkspace(..)
                        | Command::CleanMergedWorkspace { .. }
                        | Command::DeleteProject(..)
                ) {
                    deleted.extend(
                        group
                            .members
                            .iter()
                            .filter(|m| self.view.library.session_workspace(&m.slug).is_none())
                            .map(|m| m.slug.as_str()),
                    );
                }
            }
            if !deleted.is_empty()
                && let Err(e) = self.chats.delete_session_data(&deleted)
            {
                self.push_notice(
                    notices::NoticeLevel::Error,
                    format!("清理成员会话失败：{e:#}"),
                    cx,
                );
            }
        }
        if let Command::SaveGroup(_, group, _) = cmd {
            self.groups
                .logs
                .entry(group.id)
                .or_insert_with(|| Ok(History::default()));
            if self.pending_cli.is_none() && self.view.library.active_group() != Some(group.id) {
                self.run(Command::SelectGroup(Some(group.id)), cx);
                return;
            }
        }
        if let Command::DeleteGroup(_, id) = cmd
            && self.form == Some(Form::DeleteGroup(*id))
        {
            self.close_form(w, cx);
        }
        let active = self.view.library.active_group();
        if active != previous.active_group()
            || matches!(cmd, Command::SelectGroup(_))
            || matches!(cmd, Command::SaveGroup(_, group, _) if active == Some(group.id) && self.pending_cli.is_none())
        {
            self.restore_group_input(w, cx);
        }
    }

    pub(in crate::ui) fn cli_group_draft(
        &mut self,
        id: Uuid,
        text: Option<String>,
        clear: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        if clear || text.is_some() {
            let text = text.filter(|t| !t.trim().is_empty()).unwrap_or_default();
            let mut state = self.ui_state.clone();
            if text.is_empty() {
                state.group_drafts.remove(&id);
            } else {
                state.group_drafts.insert(id, text.clone());
            }
            if self.view.library.active_group() == Some(id) {
                let (_, group) = self.view.library.group(id).context("找不到指定群聊")?;
                let draft = mentions::draft(group, &text)?;
                self.groups.input.update(cx, |input, cx| -> Result<()> {
                    ensure!(
                        input.marked_text_range(w, cx).is_none(),
                        "正在输入文字，请先完成输入"
                    );
                    state.save(&self.ui_state_dir)?;
                    input.set_value(draft, w, cx);
                    input.set_selected_range(text.len()..text.len(), cx);
                    Ok(())
                })?;
                self.chats.popup.close();
            } else {
                state.save(&self.ui_state_dir)?;
            }
            self.ui_state = state;
            cx.notify();
        }
        Ok(
            json!({"group_id":id, "text":self.ui_state.group_drafts.get(&id).map_or("", String::as_str)}),
        )
    }

    pub(in crate::ui) fn group_round_status(&self, id: Uuid, round_id: Uuid) -> Result<Value> {
        self.groups.log(id)?.round_status(
            id,
            round_id,
            |slug| self.chats.tasks.get(slug).map(|chat| &chat.core),
            |slug| self.group_stream(slug),
        )
    }

    pub(in crate::ui) fn group_read(&self, id: Uuid, limit: usize) -> Result<Value> {
        self.groups
            .log(id)?
            .read(limit, |slug| self.group_stream(slug))
    }

    fn group_stream(&self, slug: &str) -> String {
        if let Some(chat) = self.chats.tasks.get(slug)
            && chat.group_turn.is_some()
            && let Some(turn) = &chat.active_turn
        {
            return public_text(&chat.entries[turn.first_entry..]);
        }
        String::new()
    }

    pub(in crate::ui) fn group_status(&self, id: Uuid) -> Result<Value> {
        let (ws, group) = self.view.library.group(id).context("找不到群聊")?;
        Ok(self.groups.log(id)?.status(group, |slug| {
            ws.sessions
                .iter()
                .find(|s| s.slug == slug)
                .map(|s| self.chats.session_status(s))
        }))
    }

    fn ensure_group_send_ready(&self) -> Result<()> {
        ensure!(
            !matches!(self.pending_command, Some(PendingCommand::Operation)),
            "工作台正在处理其他操作，请稍后重试"
        );
        Ok(())
    }

    pub(in crate::ui) fn send_scheduled_group(
        &mut self,
        group_id: Uuid,
        run_id: Uuid,
        text: String,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (_, group) = self.view.library.group(group_id).context("找不到群聊")?;
        let log = self.groups.log(group_id)?;
        let Some(round) = log.scheduled_round(group, run_id, &text)? else {
            return Ok(());
        };
        self.ensure_group_send_ready()?;
        self.send_group_round(group_id, log.clone(), round, None, w, cx)?;
        Ok(())
    }

    pub(in crate::ui) fn group_send(
        &mut self,
        id: Uuid,
        sender: Option<&str>,
        text: String,
        target: Target<'_>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        self.ensure_group_send_ready()?;
        let (_, group) = self.view.library.group(id).context("找不到群聊")?;
        let log = self.groups.log(id)?;
        let round = log.sent_round(&self.view.library, group, sender, &text, target, |slug| {
            self.chats.tasks.get(slug).and_then(|chat| chat.group_turn)
        })?;
        self.send_group_round(id, log.clone(), round, sender, w, cx)
    }

    fn send_group_round(
        &mut self,
        id: Uuid,
        mut log: History,
        round: history::Round,
        member: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        let to_user = round.mentions.as_deref() == Some("@我");
        let receipt = round.receipt(id);
        for reply in &round.replies {
            if let Some(chat) = self.chats.tasks.get_mut(&reply.slug)
                && chat.core.phase == Phase::Offline
            {
                chat.clear_error();
            }
        }
        log.push(round);
        self.groups.replace(id, log)?;
        if let Some(sender) = member.filter(|_| to_user) {
            self.group_mention(id, sender, w, cx);
        }
        self.drive_group(id, w, cx);
        self.follow_group(id, true, cx);
        cx.notify();
        Ok(receipt)
    }

    fn group_mention(&mut self, id: Uuid, sender: &str, w: &mut Window, cx: &mut Context<Self>) {
        let visible = self.view.library.active_group() == Some(id);
        if !visible && self.ui_state.unread_group_mentions.insert(id) {
            self.schedule_ui_state_save(cx);
        }
        if !visible || !w.is_window_active() {
            self.notify_chat_event(sender, crate::notify::AlertKind::Mention, w, cx);
        }
    }

    pub(in crate::ui) fn group_stop(
        &mut self,
        id: Uuid,
        member: Option<&str>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let (_, group) = self.view.library.group(id).context("找不到群聊")?;
        ensure!(
            member.is_none_or(|slug| group.members.iter().any(|m| m.slug == slug)),
            "找不到指定群成员"
        );
        let mut log = self.groups.log(id)?.clone();
        log.cancel(member, |slug| self.group_stream(slug));
        self.groups.replace(id, log)?;
        for m in &group.members {
            if member.is_none_or(|slug| slug == m.slug)
                && let Some(chat) = self.chats.tasks.get_mut(&m.slug)
                && chat.group_turn.take().is_some()
                && chat.core.phase == Phase::Prompting
            {
                chat.send(acp::Input::Cancel);
            }
        }
        self.drive_group(id, w, cx);
        cx.notify();
        Ok(())
    }

    pub(in crate::ui) fn drive_member(
        &mut self,
        slug: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group) = self.view.library.member_group(slug) else {
            return;
        };
        let id = group.id;
        if let Some(result) = self
            .chats
            .tasks
            .get_mut(slug)
            .and_then(|chat| chat.group_result.take())
        {
            let Some(Ok(log)) = self.groups.logs.get_mut(&id) else {
                return;
            };
            let Some(to_user) = log.finish(group, slug, result) else {
                return;
            };
            if let Err(e) = log.save(&self.groups.dir, id) {
                self.push_notice(notices::NoticeLevel::Error, format!("{e:#}"), cx);
                return;
            }
            if to_user {
                self.group_mention(id, slug, w, cx);
            }
            self.drive_group(id, w, cx);
        } else if let Some(reply) = self.groups.pending(id, slug) {
            if reply.state == State::Queued {
                self.drive_group(id, w, cx);
            }
        } else {
            return;
        }
        self.follow_group(id, false, cx);
    }

    fn drive_group(&mut self, id: Uuid, w: &mut Window, cx: &mut Context<Self>) {
        let Some((_, group)) = self.view.library.group(id) else {
            return;
        };
        let group = group.clone();
        loop {
            let mut advanced = false;
            for member in &group.members {
                match self.dispatch_member(&group, &member.slug, w, cx) {
                    Ok(()) => {}
                    Err(error) => {
                        let Some(Ok(log)) = self.groups.logs.get_mut(&id) else {
                            return;
                        };
                        let Some((i, j)) = log.pending(&member.slug) else {
                            return;
                        };
                        log.fail_dispatch(&group, i, j, format!("{error:#}"));
                        if let Err(error) = log.save(&self.groups.dir, id) {
                            self.push_notice(notices::NoticeLevel::Error, format!("{error:#}"), cx);
                            return;
                        }
                        advanced = true;
                    }
                }
            }
            if !advanced {
                break;
            }
        }
    }

    fn dispatch_member(
        &mut self,
        group: &Group,
        slug: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        let log = self.groups.log(group.id)?;
        let Some((i, j)) = log.pending(slug) else {
            return Ok(());
        };
        if !log.rounds[i].ready(j) {
            return Ok(());
        }
        let (_, _, task) = self
            .view
            .library
            .session_workspace(slug)
            .context("成员会话已移除")?;
        ensure!(
            self.settings.can_use_provider(task.agent),
            "供应商不可用，请检查设置"
        );
        if self
            .chats
            .tasks
            .get(slug)
            .is_none_or(|c| c.core.phase == Phase::Offline && c.error.is_none())
        {
            self.open_chat(slug, w, cx);
        }
        let chat = self.chats.tasks.get_mut(slug).context("无法打开成员会话")?;
        match chat.core.phase {
            Phase::Offline => {
                return Err(anyhow!(
                    "{}",
                    chat.error.as_deref().unwrap_or("成员连接失败")
                ));
            }
            Phase::Idle if chat.cli_job.is_none() => {}
            _ => return Ok(()),
        }
        let log = self
            .groups
            .logs
            .get_mut(&group.id)
            .and_then(|log| log.as_mut().ok())
            .context("无法读取群聊历史")?;
        let (round_id, prompt, display) = log.start(group, i, j);
        log.save(&self.groups.dir, group.id)?;
        if !chat.start_prompt_with_display(
            prompt,
            display,
            Attachments::default(),
            Vec::new(),
            None,
            Some(round_id),
        ) {
            return Err(anyhow!(
                "{}",
                chat.error.as_deref().unwrap_or("发送群消息失败")
            ));
        }
        chat.sync_transcript_running(true);
        Ok(())
    }
}
