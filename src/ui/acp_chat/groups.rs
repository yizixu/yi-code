use super::*;
use crate::attachment::{Attachments, ImageAttachment};
use crate::group_history as history;
use crate::store::{Group, TaskState as State};
use anyhow::{Context as _, Result, anyhow, ensure};
use serde_json::{Value, json};
use std::cell::RefCell;

mod mentions;
mod panel;
pub(super) use history::GroupResult;
pub(in crate::ui) use history::Target;
use history::{Execution, GroupHost, History, Reply};
pub(super) use mentions::mention_items;

#[derive(Default)]
pub(super) struct GroupAttachmentDraft {
    pub(super) items: Vec<attachments::DraftAttachment>,
    pub(super) importing: Option<Uuid>,
    pub(super) error: Option<String>,
}

type GroupImageCache = HashMap<(Uuid, usize), Option<Arc<RenderImage>>>;

pub(in crate::ui) struct Groups {
    pub(in crate::ui) input: Entity<TextareaState>,
    pub(super) attachment_drafts: HashMap<Uuid, GroupAttachmentDraft>,
    pub(super) image_previews: RefCell<GroupImageCache>,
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
                .placeholder(t(
                    "Message group, type @ to mention…",
                    "发送群消息，输入 @ 指定成员…",
                ))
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
            attachment_drafts: HashMap::new(),
            image_previews: RefCell::new(HashMap::new()),
            dir,
            logs,
            scroll: ScrollHandle::new(),
            scroll_follow: panel::GroupScrollFollow::default(),
            visible: 40,
        }
    }

    pub(super) fn cached_round_image(
        &self,
        round_id: Uuid,
        index: usize,
        image: &ImageAttachment,
    ) -> Option<Arc<RenderImage>> {
        self.image_previews
            .borrow_mut()
            .entry((round_id, index))
            .or_insert_with(|| attachments::render_image(image))
            .clone()
    }

    fn log(&self, id: Uuid) -> Result<&History> {
        self.logs
            .get(&id)
            .context(t("Group was removed", "群聊已移除"))?
            .as_ref()
            .map_err(|e| anyhow!("{e}"))
    }

    pub(super) fn public_rounds(&self, id: Uuid) -> &[history::Round] {
        self.log(id).map_or(&[], |log| &log.rounds)
    }

    fn log_mut(&mut self, id: Uuid) -> Result<(&std::path::Path, &mut History)> {
        let log = self
            .logs
            .get_mut(&id)
            .context(t("Group was removed", "群聊已移除"))?
            .as_mut()
            .map_err(|e| anyhow!("{e}"))?;
        Ok((&self.dir, log))
    }

    pub(in crate::ui) fn pending(&self, id: Uuid, slug: &str) -> Option<&Reply> {
        let log = self.log(id).ok()?;
        let (i, j) = log.pending(slug)?;
        Some(&log.rounds[i].replies[j])
    }

    pub(super) fn ready(&self, id: Uuid, slug: &str) -> bool {
        self.log(id).is_ok_and(|log| log.ready(slug).is_some())
    }

    pub(super) fn running(&self, id: Uuid, slug: &str) -> Option<Uuid> {
        self.log(id).ok()?.running(slug)
    }
}

pub(super) fn public_text(entries: &[Entry]) -> String {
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
            chat.group_result = Some(GroupResult::interrupted(id, String::new(), error));
            self.drive_member(slug, w, cx);
        }
    }

    pub(in crate::ui) fn validate_bot_change(&self, bot: &crate::store::Bot) -> Result<()> {
        let library = &self.view.library;
        yi_engine::bot_commands::validate_member_updates(library, bot.id, |task| {
            self.group_member_busy(&task.slug)
                || library
                    .member_group(&task.slug)
                    .is_some_and(|group| self.groups.pending(group.id, &task.slug).is_some())
        })
    }

    fn group_member_busy(&self, slug: &str) -> bool {
        self.ui_state.background_sessions.contains_key(slug)
            || self.chats.tasks.get(slug).is_some_and(|chat| {
                chat.cli_job.is_some() || !matches!(chat.core.phase, Phase::Offline | Phase::Idle)
            })
            || self
                .chats
                .queues
                .as_ref()
                .is_ok_and(|q| q.get(slug).is_some())
    }

    pub(in crate::ui) fn validate_group_change(
        &self,
        id: Uuid,
        next: Option<&Group>,
    ) -> Result<()> {
        if let Some((_, group)) = self.view.library.group(id) {
            history::validate_change(
                group,
                next,
                |slug| self.groups.pending(id, slug).is_some(),
                |slug| self.group_member_busy(slug),
            )?;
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
            && previous
                .global_bot(bot.id)
                .zip(self.view.library.global_bot(bot.id))
                .is_some_and(|(prev, next)| !prev.runtime_config_eq(next))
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
                    self.groups.attachment_drafts.remove(&group.id);
                    self.ui_state.group_drafts.remove(&group.id);
                    self.ui_state.unread_group_mentions.remove(&group.id);
                    self.schedule_ui_state_save(cx);
                    let path = self.groups.dir.join(format!("{}.json", group.id));
                    if let Err(error) = std::fs::remove_file(path)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        self.push_notice(
                            notices::NoticeLevel::Error,
                            tf!(
                                "Failed to clean up group history: {error}",
                                "清理群聊历史失败：{error}"
                            ),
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
                    tf!(
                        "Failed to clean up member sessions: {e:#}",
                        "清理成员会话失败：{e:#}"
                    ),
                    cx,
                );
            }
        }
        if let Command::SaveGroup(_, group, _) = cmd {
            if let Some((_, prev_group)) = previous.group(group.id) {
                for member in &group.members {
                    if let Some(prev_member) =
                        prev_group.members.iter().find(|m| m.slug == member.slug)
                        && prev_member.config_tuple() != member.config_tuple()
                    {
                        self.chats.archive(&member.slug);
                        if self.panels.active_side_chat.as_deref() == Some(member.slug.as_str()) {
                            self.open_chat(&member.slug.clone(), w, cx);
                        }
                    }
                }
            }
            self.groups
                .logs
                .entry(group.id)
                .or_insert_with(|| Ok(History::default()));
            if let Some((orig_slug, orig_title, context_md)) = self.pending_group_upgrade.take() {
                if !context_md.trim().is_empty()
                    && let Ok((dir, log)) = self.groups.log_mut(group.id)
                    && let Err(error) = log.seed_context(
                        dir,
                        group.id,
                        tf!(
                            "Context from \"{orig_title}\"",
                            "继承自会话「{orig_title}」的上下文"
                        ),
                        context_md,
                    )
                {
                    self.push_notice(
                        notices::NoticeLevel::Error,
                        tf!(
                            "Failed to carry chat context into group: {error:#}",
                            "同步单聊上下文到群聊失败：{error:#}"
                        ),
                        cx,
                    );
                }
                let _ = orig_slug;
            }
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
                let (_, group) = self
                    .view
                    .library
                    .group(id)
                    .context(t("Group not found", "找不到指定群聊"))?;
                let draft = mentions::draft(group, &text)?;
                self.groups.input.update(cx, |input, cx| -> Result<()> {
                    ensure!(
                        input.marked_text_range(w, cx).is_none(),
                        "{}",
                        t(
                            "Finish IME input before editing",
                            "正在输入文字，请先完成输入"
                        )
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
        let (ws, group) = self
            .view
            .library
            .group(id)
            .context(t("Group not found", "找不到群聊"))?;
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
            "{}",
            t(
                "Workspace is busy with another operation, please try again shortly",
                "工作台正在处理其他操作，请稍后重试",
            )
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
        let (_, group) = self
            .view
            .library
            .group(group_id)
            .context(t("Group not found", "找不到群聊"))?;
        let ready = self.ensure_group_send_ready();
        let (dir, log) = self.groups.log_mut(group_id)?;
        if let Some(round) = log.enqueue_scheduled(dir, group, run_id, &text, ready)? {
            Self::reset_offline(&mut self.chats, round);
            self.start_group(group_id, w, cx);
        }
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
        self.group_send_with_attachments(id, sender, text, Attachments::default(), target, w, cx)
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::ui) fn group_send_with_attachments(
        &mut self,
        id: Uuid,
        sender: Option<&str>,
        text: String,
        attachments: Attachments,
        target: Target<'_>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Value> {
        self.ensure_group_send_ready()?;
        let (_, group) = self
            .view
            .library
            .group(id)
            .context(t("Group not found", "找不到群聊"))?;
        let log = self.groups.log(id)?;
        let round = log.sent_round_with_attachments(
            &self.view.library,
            group,
            sender,
            &text,
            attachments,
            target,
            |slug| self.chats.tasks.get(slug).and_then(|chat| chat.group_turn),
        )?;
        let (dir, log) = self.groups.log_mut(id)?;
        let round = log.enqueue(dir, id, round)?;
        let receipt = round.receipt(id);
        Self::reset_offline(&mut self.chats, round);
        if matches!(round.mentions.as_deref(), Some("@我" | "@me"))
            && let Some(sender) = sender
        {
            self.group_mention(id, sender, w, cx);
        }
        self.start_group(id, w, cx);
        Ok(receipt)
    }

    fn reset_offline(chats: &mut Chats, round: &history::Round) {
        for reply in &round.replies {
            if let Some(chat) = chats.tasks.get_mut(&reply.slug)
                && chat.core.phase == Phase::Offline
            {
                chat.clear_error();
            }
        }
    }

    fn start_group(&mut self, id: Uuid, w: &mut Window, cx: &mut Context<Self>) {
        self.drive_group(id, w, cx);
        self.follow_group(id, true, cx);
        cx.notify();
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
        let (_, group) = self
            .view
            .library
            .group(id)
            .context(t("Group not found", "找不到群聊"))?;
        ensure!(
            member.is_none_or(|slug| group.members.iter().any(|m| m.slug == slug)),
            "{}",
            t("Group member not found", "找不到指定群成员")
        );
        history::stop(
            &mut Desktop {
                workspace: self,
                w,
                cx,
            },
            id,
            member,
        )?;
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
        let pending = self.groups.pending(id, slug);
        let chat = self.chats.tasks.get(slug);
        let finished = chat.is_some_and(|chat| chat.group_result.is_some());
        if pending.is_none() && !finished {
            return;
        }
        if finished
            || pending.is_some_and(|reply| reply.state == State::Queued)
            || chat.is_none_or(|chat| !chat.core.phase.is_running())
        {
            self.drive_group(id, w, cx);
        }
        self.follow_group(id, false, cx);
    }

    fn drive_group(&mut self, id: Uuid, w: &mut Window, cx: &mut Context<Self>) {
        let Some((_, group)) = self.view.library.group(id) else {
            return;
        };
        let group = group.clone();
        let mut host = Desktop {
            workspace: self,
            w,
            cx,
        };
        if let Err(error) = history::drive(&mut host, &group) {
            self.push_notice(notices::NoticeLevel::Error, format!("{error:#}"), cx);
        }
    }
}

struct Desktop<'a, 'app> {
    workspace: &'a mut Workspace,
    w: &'a mut Window,
    cx: &'a mut Context<'app, Workspace>,
}

impl GroupHost for Desktop<'_, '_> {
    fn history(&mut self, id: Uuid) -> Result<(&std::path::Path, &mut History)> {
        self.workspace.groups.log_mut(id)
    }

    fn execution(&self, slug: &str) -> Execution<'_> {
        let workspace = &self.workspace;
        let chat = workspace.chats.tasks.get(slug);
        if workspace.ui_state.background_sessions.contains_key(slug) {
            return Execution::Rejoining;
        }
        if let Some(chat) = chat {
            if let Some(result) = &chat.group_result {
                return Execution::Finished(result.clone());
            }
            if let Some(id) = chat.group_turn
                && chat.core.phase.is_running()
            {
                return Execution::Running(id);
            }
        }
        Execution::Inactive(chat.and_then(|chat| chat.error.as_deref()))
    }

    fn stream(&self, slug: &str) -> String {
        self.workspace.group_stream(slug)
    }

    fn acknowledge(&mut self, id: Uuid, slug: &str, to_user: bool) -> Result<()> {
        if let Some(chat) = self.workspace.chats.tasks.get_mut(slug) {
            chat.group_result = None;
        }
        if to_user {
            self.workspace.group_mention(id, slug, self.w, self.cx);
        }
        Ok(())
    }

    fn cancel(&mut self, slug: &str) -> Result<()> {
        let chat = self
            .workspace
            .chats
            .tasks
            .get_mut(slug)
            .context(t("Member session was removed", "成员会话已移除"))?;
        chat.group_turn = None;
        if chat.core.phase == Phase::Prompting {
            chat.send(acp::Input::Cancel);
        }
        Ok(())
    }

    fn prepare(&mut self, slug: &str) -> Result<bool> {
        let workspace = &mut *self.workspace;
        let (_, _, task) = workspace
            .view
            .library
            .session_workspace(slug)
            .context(t("Member session was removed", "成员会话已移除"))?;
        ensure!(
            workspace.settings.can_use_provider(task.agent),
            "{}",
            t(
                "Provider unavailable; check settings",
                "供应商不可用，请检查设置"
            )
        );
        if workspace
            .chats
            .tasks
            .get(slug)
            .is_none_or(|c| c.core.phase == Phase::Offline && c.error.is_none())
        {
            workspace.open_chat(slug, self.w, self.cx);
        }
        let chat = workspace
            .chats
            .tasks
            .get(slug)
            .context(t("Failed to open member session", "无法打开成员会话"))?;
        ensure!(
            chat.core.phase != Phase::Offline,
            "{}",
            chat.error
                .as_deref()
                .unwrap_or_else(|| t("Failed to connect member", "成员连接失败"))
        );
        Ok(chat.core.phase == Phase::Idle && chat.cli_job.is_none())
    }

    fn submit(
        &mut self,
        slug: &str,
        round_id: Uuid,
        prompt: String,
        display: String,
        attachments: Attachments,
    ) -> Result<()> {
        let previews: Vec<_> = attachments
            .images
            .iter()
            .enumerate()
            .filter_map(|(idx, img)| self.workspace.groups.cached_round_image(round_id, idx, img))
            .collect();
        let chat = self
            .workspace
            .chats
            .tasks
            .get_mut(slug)
            .context(t("Member session was removed", "成员会话已移除"))?;
        if !chat.start_prompt_with_display(
            prompt,
            display,
            attachments,
            previews,
            None,
            Some(round_id),
        ) {
            return Err(anyhow!(
                "{}",
                chat.error
                    .as_deref()
                    .unwrap_or_else(|| t("Failed to send group message", "发送群消息失败"))
            ));
        }
        chat.sync_transcript_running(true);
        Ok(())
    }
}
