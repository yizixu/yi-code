use super::{
    pages::{Config, PARAMETERS, Tasks},
    *,
};
use serde_json::json;
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
    time::Duration,
};
use tokio::time::{Instant, sleep};

// 同一个会话的手机操作要串联完成版本检查和命令提交。
static CONTROLLING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

pub(super) struct Control<'a>(&'a str);

impl<'a> Control<'a> {
    pub(super) fn acquire(id: &'a str) -> Option<Self> {
        if CONTROLLING.lock().unwrap().insert(id.to_owned()) {
            Some(Self(id))
        } else {
            None
        }
    }
}

impl Drop for Control<'_> {
    fn drop(&mut self) {
        CONTROLLING.lock().unwrap().remove(self.0);
    }
}

impl Host<'_> {
    pub(super) async fn mutate(&self, route: Route<'_>, body: &Value) -> Result<Value> {
        let Route::Session {
            workspace,
            id,
            resource,
        } = route
        else {
            if let Route::Create(workspace) = route {
                return self.create(workspace, body).await;
            }
            unreachable!("POST 路由已经校验")
        };
        let _control = Control::acquire(id)
            .context(ErrorCode::Conflict.message("正在处理此会话的操作，请稍后刷新"))?;
        match resource {
            Resource::Tasks => self.control(workspace, id, body).await,
            Resource::Config => {
                serde_json::to_value(self.change_config(workspace, id, body).await?)
                    .map_err(Into::into)
            }
            Resource::Archive => self.set_archived(workspace, id, body).await,
            Resource::Read => self.mark_read(workspace, id, body).await,
            Resource::Messages => self.send(workspace, id, body).await,
            Resource::Conversation => unreachable!("POST 路由已经校验"),
        }
    }

    async fn create(&self, workspace: &str, body: &Value) -> Result<Value> {
        let invalid = || rejected("请指定智能体并检查会话参数");
        let payload = body.as_object().context(invalid())?;
        ensure!(
            payload.iter().all(|(key, value)| {
                (matches!(key.as_str(), "agent" | "name" | "text")
                    || PARAMETERS.iter().any(|&(field, _)| field == key))
                    && nonblank(value).is_some()
            }),
            invalid()
        );
        let agent = body["agent"].as_str().context(invalid())?;
        let name = body["name"].as_str().map(trim);
        ensure!(
            name.is_none_or(|name| name.chars().count() <= 80)
                && body["name"]
                    .as_str()
                    .is_none_or(|name| !name.contains(['\r', '\n', '\0'])),
            rejected("会话名称须为 1 至 80 个字符的单行文本")
        );
        let providers = self.providers().await?;
        let provider = providers
            .iter()
            .find(|item| item["agent"] == agent)
            .context(rejected("智能体已不可用，请刷新后重新选择"))?;
        for (field, _) in PARAMETERS {
            if let Some(value) = body[field].as_str() {
                ensure!(
                    items(&provider[field])?
                        .iter()
                        .any(|option| option["value"] == value),
                    rejected("模型或参数已不可用，请刷新后重新选择")
                );
            }
        }
        let agent = serde_json::from_value::<cli::ProviderName>(json!(agent))
            .map_err(|_| invalid_response())?;
        let text = body["text"].as_str();
        let receipt = self
            .session(Session::New {
                workspace: workspace.to_owned(),
                agent,
                name: name.unwrap_or("New Session").to_owned(),
                model: body["model"].as_str().map(str::to_owned),
                effort: body["effort"].as_str().map(str::to_owned),
                speed: body["speed"].as_str().map(str::to_owned),
                permission: None,
                configs: Vec::new(),
                wait: false,
                message: message(text),
                extensions: cli::ExtensionArgs::default(),
                activate: false,
                standalone: true,
                notify: false,
                allow_delegation: false,
                batch: None,
            })
            .await?;
        let id = field(&receipt, "session_id")?;
        ensure!(
            id.starts_with("chat-")
                && session_id(id)
                && receipt["workspace_id"] == workspace
                && (text.is_none() || receipt["message_id"].is_string()),
            invalid_response()
        );
        Ok(json!({"id": id}))
    }

    async fn send(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let invalid = || rejected("请求体须只包含非空的 text 字符串");
        ensure!(
            body.as_object().is_some_and(|body| body.len() == 1),
            invalid()
        );
        let text = nonblank(&body["text"]).context(invalid())?;
        self.owned_session(workspace, id, false).await?;
        let receipt = self
            .session(Session::Send {
                id: id.to_owned(),
                message: message(Some(text)),
                notify: false,
                batch: None,
            })
            .await?;
        ensure!(receipt["session_id"] == id, invalid_response());
        Ok(json!({"state": field(&receipt, "state")?}))
    }

    async fn mark_read(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        ensure!(
            body.as_object().is_some_and(|body| body.is_empty()),
            rejected("已读请求体须为空对象")
        );
        self.owned_session(workspace, id, false).await?;
        let receipt = self
            .session(Session::MarkRead { id: id.to_owned() })
            .await?;
        ensure!(receipt["id"] == id, invalid_response());
        Ok(json!({"id": id, "status": field(&receipt, "status")?}))
    }

    async fn set_archived(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let action = body["action"].as_str();
        ensure!(
            body.as_object().is_some_and(|body| body.len() == 1)
                && matches!(action, Some("archive" | "restore")),
            rejected("请指定归档或恢复操作")
        );
        let archive = action == Some("archive");
        self.owned_session(workspace, id, !archive).await?;
        if !archive {
            let receipt = self.session(Session::Restore { id: id.to_owned() }).await?;
            ensure!(receipt["applied"] == true, invalid_response());
            let mut result = json!({"id": id, "archived": false});
            if let Some(warning) = receipt.get("warning") {
                ensure!(warning.is_string(), invalid_response());
                result["warning"] = warning.clone();
            }
            return Ok(result);
        }
        let receipt = self
            .session(Session::Archive {
                ids: vec![id.to_owned()],
            })
            .await?;
        if let Some(item) = receipt["skipped"]
            .as_array()
            .and_then(|items| items.first())
            && item["id"] == id
        {
            let reason = item["reason"]
                .as_str()
                .filter(|reason| {
                    matches!(
                        *reason,
                        "后台会话正在接回"
                            | "无法读取待发队列"
                            | "有排队消息"
                            | "有待审批操作"
                            | "有待回答的问题"
                            | "会话运行中"
                            | "有待处理的协作任务"
                            | "有未发送的草稿或附件"
                            | "尚未发送消息的临时会话"
                            | "会话正在连接或配置"
                            | "有尚未确认的消息"
                    )
                })
                .unwrap_or("会话状态已变化，请刷新后重试");
            return Err(ErrorCode::Conflict
                .message(format!("无法归档，{reason}"))
                .into());
        }
        ensure!(receipt["archived"] == json!([id]), invalid_response());
        Ok(json!({"id": id, "archived": true}))
    }

    async fn change_config(&self, workspace: &str, id: &str, body: &Value) -> Result<Config> {
        let invalid = || rejected("请检查会话配置和选项");
        let payload = body.as_object().context(invalid())?;
        if payload.len() == 1 && body["action"] == "connect" {
            let mut current = self.config(workspace, id).await?;
            if current.status != "offline" {
                return Ok(current);
            }
            self.connect(id).await?;
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                sleep(Duration::from_millis(500)).await;
                current = self.config(workspace, id).await?;
                if !matches!(current.status.as_str(), "offline" | "connecting")
                    || Instant::now() >= deadline
                {
                    return Ok(current);
                }
            }
        }
        let field = body["field"]
            .as_str()
            .filter(|key| PARAMETERS.iter().any(|&(field, _)| field == *key))
            .context(invalid())?;
        let version = body["version"]
            .as_str()
            .filter(|version| hex(version, 64))
            .context(invalid())?;
        let value = nonblank(&body["value"])
            .filter(|value| trim(value) == *value && !value.contains('\0'))
            .context(invalid())?;
        ensure!(payload.len() == 3, invalid());
        let current = self.config(workspace, id).await?;
        let changed = || ErrorCode::Conflict.message("会话状态或配置已变化，请刷新后重新选择");
        ensure!(current.editable && current.version == version, changed());
        let slot = current
            .fields
            .iter()
            .find(|slot| slot.field == field)
            .context(changed())?;
        ensure!(
            slot.options.iter().any(|option| option.value == value),
            changed()
        );
        if slot.current == value {
            return Ok(current);
        }
        let options = cli::ConfigOptions::from_preferences(
            (field == "model").then(|| value.to_owned()),
            (field == "effort").then(|| value.to_owned()),
            (field == "speed").then(|| value.to_owned()),
        );
        let receipt = self
            .session(Session::Config {
                id: id.to_owned(),
                options,
            })
            .await?;
        let updated = current.with_receipt(&receipt)?;
        ensure!(
            updated
                .fields
                .iter()
                .any(|slot| slot.field == field && slot.current == value),
            ErrorCode::Conflict.message("工作台未确认该选项，请刷新配置")
        );
        Ok(updated)
    }

    async fn control(&self, workspace: &str, id: &str, body: &Value) -> Result<Value> {
        let control = TaskControl::parse(body)?;
        let current = self.tasks(workspace, id).await?;
        let receipt = self.session(control.command(id, &current)?).await?;
        control.confirm(&receipt)?;
        Ok(json!({"accepted": true}))
    }
}

fn nonblank(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !trim(text).is_empty())
}

fn message(text: Option<&str>) -> Box<cli::SessionMessage> {
    Box::new(cli::SessionMessage {
        text: text.map(str::to_owned),
        ..Default::default()
    })
}

enum TaskAction {
    Dequeue(Uuid),
    MoveToFront(Uuid),
    Steer(Uuid),
    Resume,
    Cancel,
    Open,
}

pub(super) struct TaskControl<'a> {
    version: &'a str,
    action: TaskAction,
}

impl<'a> TaskControl<'a> {
    pub(super) fn parse(body: &'a Value) -> Result<Self> {
        let invalid = || rejected("请检查任务操作和消息 ID");
        let payload = body.as_object().context(invalid())?;
        let version = body["version"]
            .as_str()
            .filter(|version| hex(version, 64))
            .context(invalid())?;
        let action = match (body["action"].as_str(), payload.len()) {
            (Some(action @ ("dequeue" | "move-to-front" | "steer")), 3) => {
                let message = body["message"].as_str().and_then(uuid).context(invalid())?;
                match action {
                    "dequeue" => TaskAction::Dequeue(message),
                    "move-to-front" => TaskAction::MoveToFront(message),
                    _ => TaskAction::Steer(message),
                }
            }
            (Some("resume"), 2) => TaskAction::Resume,
            (Some("cancel"), 2) => TaskAction::Cancel,
            (Some("open"), 2) => TaskAction::Open,
            _ => return Err(invalid().into()),
        };
        Ok(Self { action, version })
    }

    pub(super) fn command(&self, id: &str, current: &Tasks) -> Result<Session> {
        ensure!(self.version == current.version, task_conflict());
        let id = id.to_owned();
        let pending = matches!(
            current.status.as_str(),
            "awaiting_approval" | "awaiting_answer"
        );
        let running = current.status == "running";
        let position = |message| {
            current
                .queue
                .iter()
                .position(|item| item.id == message && !item.notification)
                .context(task_conflict())
        };
        Ok(match self.action {
            TaskAction::Dequeue(message) => {
                position(message)?;
                Session::Dequeue { id, message }
            }
            TaskAction::MoveToFront(message) => {
                ensure!(position(message)? != 0, task_conflict());
                Session::MoveToFront { id, message }
            }
            TaskAction::Steer(message) => {
                position(message)?;
                ensure!(
                    running && current.can_steer && current.active_turn_id.is_some(),
                    task_conflict()
                );
                Session::Steer {
                    id,
                    message,
                    turn: current.active_turn_id,
                }
            }
            TaskAction::Resume => {
                ensure!(
                    !current.queue.is_empty()
                        && !pending
                        && !running
                        && current.status != "connecting",
                    task_conflict()
                );
                Session::Resume { id }
            }
            TaskAction::Cancel => {
                ensure!(running || pending, task_conflict());
                Session::Cancel {
                    id,
                    message: current.active_turn_id,
                }
            }
            TaskAction::Open => {
                ensure!(pending, task_conflict());
                Session::Open { id }
            }
        })
    }

    pub(super) fn confirm(&self, receipt: &Value) -> Result<()> {
        match self.action {
            TaskAction::Dequeue(message)
            | TaskAction::MoveToFront(message)
            | TaskAction::Steer(message) => {
                ensure!(
                    receipt["message_id"].as_str().and_then(uuid) == Some(message),
                    invalid_response()
                );
            }
            _ => {}
        }
        match self.action {
            TaskAction::Cancel | TaskAction::Resume | TaskAction::Steer(_) => {
                ensure!(receipt["accepted"] == true, invalid_response())
            }
            TaskAction::Open => ensure!(receipt["applied"] == true, invalid_response()),
            _ => {}
        }
        Ok(())
    }
}
