use super::*;
use crate::{
    bot_commands::{self, BotCommand},
    memory::{MemoryScope, MemoryStore},
};
use serde_json::json;

impl Host {
    fn sync_bot_extensions(&self, id: Uuid) {
        for task in self
            .store
            .library
            .sessions()
            .filter(|task| task.bot_id == Some(id) && task.extensions.is_none())
        {
            if let Some(connection) = self
                .chats
                .get(&task.slug)
                .and_then(|chat| chat.core.connection())
            {
                connection.set_extensions(self.store.library.session_extensions(&task.slug));
            }
        }
    }

    pub(super) fn bot(&mut self, action: cli::Bot, sender: Option<&str>) -> Result<Value> {
        ensure!(
            !matches!(action, cli::Bot::Run { activate: true, .. }),
            t(
                "This command requires opening the yi-code window",
                "此命令需要打开 yi-code 窗口"
            )
        );
        let notification_turn = self.in_notification_turn(sender);
        let library = &self.store.library;
        match bot_commands::prepare_bot(library, &self.dir, action, sender, notification_turn)? {
            BotCommand::Now(value) => Ok(value),
            BotCommand::Save(bot, value) => {
                let id = bot.id;
                bot_commands::validate_member_updates(library, id, |task| {
                    self.group_member_busy(&task.slug)
                        || library
                            .member_group(&task.slug)
                            .is_some_and(|group| self.groups.pending(group.id, &task.slug))
                })?;
                let previous = library.global_bot(id).cloned();
                self.store.save_global_bot(bot)?;
                self.sync_bot_extensions(id);
                if previous
                    .as_ref()
                    .zip(self.store.library.global_bot(id))
                    .is_some_and(|(prev, next)| !prev.runtime_config_eq(next))
                {
                    for task in self
                        .store
                        .library
                        .sessions()
                        .filter(|task| task.is_group_member() && task.bot_id == Some(id))
                    {
                        self.chats.remove(&task.slug);
                    }
                }
                Ok(value)
            }
            BotCommand::Delete(id) => {
                self.store.delete_global_bot(id)?;
                self.sync_bot_extensions(id);
                MemoryStore::new(&self.dir).delete_scope_files(&MemoryScope::Bot(id));
                Ok(json!({"applied": true}))
            }
            BotCommand::Run {
                workspace,
                id,
                launch,
                notify,
                batch,
            } => {
                let callback = self.callback_request(sender, notify, batch)?;
                let (slug, message, mut receipt) = bot_commands::dispatch_bot(
                    library,
                    &mut self.queues,
                    &workspace,
                    id,
                    callback,
                    |agent| self.settings.providers.enabled(agent),
                )?;
                if let Err(error) = self
                    .store
                    .run_global_bot(&workspace, id, slug.clone(), launch)
                {
                    self.queues.rollback_dispatch(&slug, message)?;
                    return Err(error);
                }
                if let Err(error) = self.start_bot(&slug, &mut receipt) {
                    self.rollback(&slug)?;
                    return Err(error);
                }
                Ok(receipt)
            }
        }
    }

    fn start_bot(&mut self, slug: &str, receipt: &mut Value) -> Result<()> {
        let (_, _, task) = self
            .store
            .library
            .session_workspace(slug)
            .context(t("Newly created session not found", "找不到新建的会话"))?;
        commands::finish_creation(receipt, task);
        self.connect(slug)?.send_on_connect = true;
        Ok(())
    }

    pub(super) fn memory(&mut self, action: cli::Memory, sender: Option<&str>) -> Result<Value> {
        bot_commands::memory(&self.store.library, &self.dir, action, sender)
    }
}
