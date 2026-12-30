use super::*;
use chrono::DateTime;
use serde_json::json;
use std::{collections::HashMap, time::Duration};
use tokio::time::{Instant, sleep, timeout_at};

pub(super) const PARAMETERS: [(&str, &str); 3] = [
    ("model", "model"),
    ("effort", "thought_level"),
    ("speed", "speed"),
];
const MESSAGE_LIMIT: usize = 60;
const SCRATCH_GROUP: &str = "未关联项目";

#[derive(Serialize)]
struct Project {
    name: String,
    workspaces: Vec<Workspace>,
}

#[derive(Clone, Serialize)]
struct Workspace {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<WorkspaceStatus>,
}

#[derive(Clone, Copy, Default, Serialize)]
struct WorkspaceStatus {
    #[serde(skip_serializing_if = "is_zero")]
    pending: u64,
    #[serde(skip_serializing_if = "is_zero")]
    running: u64,
    #[serde(skip_serializing_if = "is_zero")]
    unread: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

fn workspace_status<'a>(
    sessions: &'a [Value],
    scope: Option<&str>,
) -> HashMap<&'a str, WorkspaceStatus> {
    let mut counts = HashMap::<_, WorkspaceStatus>::new();
    for session in sessions {
        let Some(id) = session["workspace_id"].as_str() else {
            continue;
        };
        if scope.is_some_and(|scope| id != scope) {
            continue;
        }
        match session["status"].as_str() {
            Some("awaiting_approval" | "awaiting_answer" | "failed") => {
                counts.entry(id).or_default().pending += 1
            }
            Some("running" | "connecting" | "queued" | "submitted") => {
                counts.entry(id).or_default().running += 1
            }
            Some("unread") => counts.entry(id).or_default().unread += 1,
            _ => {}
        }
    }
    counts
}

fn projects(
    raw_projects: &Value,
    raw_workspaces: &Value,
    scope: Option<&str>,
    stats: &HashMap<&str, WorkspaceStatus>,
) -> Result<Vec<Project>> {
    let mut directory = HashMap::new();
    let mut scratch = Vec::new();
    for item in items(raw_workspaces)? {
        if scope.is_some_and(|scope| item["id"] != scope) {
            continue;
        }
        let id = field(item, "id")?;
        ensure!(workspace_id(id), invalid_response());
        let workspace = Workspace {
            id: id.to_owned(),
            name: field(item, "name")?.to_owned(),
            status: stats.get(id).copied(),
        };
        if item["scratch"].as_bool() == Some(true) {
            scratch.push(workspace);
        } else {
            directory.insert(id, workspace);
        }
    }
    let mut groups = Vec::new();
    for project in items(raw_projects)? {
        let name = field(project, "name")?;
        let workspaces: Vec<_> = items(&project["workspace_ids"])?
            .iter()
            .filter_map(|id| directory.get(id.as_str()?).cloned())
            .collect();
        if scope.is_none() || !workspaces.is_empty() {
            groups.push(Project {
                name: name.to_owned(),
                workspaces,
            });
        }
    }
    if !scratch.is_empty() {
        groups.push(Project {
            name: SCRATCH_GROUP.to_owned(),
            workspaces: scratch,
        });
    }
    ensure!(scope.is_none() || !groups.is_empty(), workspace_not_found());
    Ok(groups)
}

fn session_summary(session: &Value) -> Result<Value> {
    let id = field(session, "id")?;
    ensure!(session_id(id), invalid_response());
    let status = field(session, "status")?;
    let mut result = json!({
        "id": id, "name": field(session, "name")?, "agent": field(session, "agent")?, "status": status,
    });
    if status == "archived"
        && session["helper_for"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    {
        result["helper"] = json!(true);
    }
    if let Some(count) = session["queue_count"]
        .as_u64()
        .filter(|&n| (1..=(1_u64 << 53) - 1).contains(&n))
    {
        result["queued"] = json!(count);
    }
    if let Some(time) = timestamp(&session["updated_at"]) {
        result["updatedAt"] = json!(time);
    }
    if status == "failed"
        && let Some(error) = session["error"]
            .as_str()
            .map(trim)
            .filter(|s| !s.is_empty())
    {
        result["error"] = json!(utf16_prefix(error, 200));
    }
    Ok(result)
}

fn timestamp(value: &Value) -> Option<&str> {
    value
        .as_str()
        .filter(|time| DateTime::parse_from_rfc3339(time).is_ok())
}

fn utf16_prefix(value: &str, limit: usize) -> &str {
    let mut remaining = limit;
    for (index, ch) in value.char_indices() {
        let Some(next) = remaining.checked_sub(ch.len_utf16()) else {
            return &value[..index];
        };
        remaining = next;
    }
    value
}

fn mobile_messages(raw: &Value) -> Result<Vec<Value>> {
    let mut messages: Vec<_> = items(raw)?
        .iter()
        .rev()
        .filter(|message| matches!(message["role"].as_str(), Some("user" | "assistant")))
        .take(MESSAGE_LIMIT)
        .map(|message| {
            let truncated = message["truncated"].as_bool().context(invalid_response())?;
            let mut result = json!({
                "role": message["role"], "text": field(message, "text")?, "truncated": truncated,
            });
            if let Some(time) = timestamp(&message["timestamp"]) {
                result["timestamp"] = json!(time);
            }
            Ok(result)
        })
        .collect::<Result<_>>()?;
    messages.reverse();
    Ok(messages)
}

#[derive(Serialize)]
pub(super) struct Choice {
    pub value: String,
    title: String,
}

#[derive(Serialize)]
pub(super) struct ConfigField {
    pub field: &'static str,
    pub current: String,
    pub options: Vec<Choice>,
}

#[derive(Serialize)]
pub(super) struct Config {
    pub id: String,
    name: String,
    agent: String,
    pub status: String,
    pub version: String,
    pub fields: Vec<ConfigField>,
    pub editable: bool,
}

impl Config {
    pub(super) fn from_details(details: &Value, can_edit: bool) -> Result<Self> {
        let id = field(details, "id")?;
        let name = field(details, "name")?;
        let agent = field(details, "agent")?;
        let status = field(details, "status")?;
        let config = match details.get("config") {
            Some(value) => items(value)?,
            None => &[],
        };
        let mut fields = Vec::new();
        for (key, category) in PARAMETERS {
            let Some(slot) = find_slot(config, category) else {
                continue;
            };
            let options = choices(Some(slot))?;
            if options.is_empty()
                || config.iter().any(|item| {
                    item["key"]
                        .as_str()
                        .is_some_and(|raw| raw.eq_ignore_ascii_case(key))
                        && item["category"] != category
                })
            {
                continue;
            }
            fields.push(ConfigField {
                field: key,
                current: field(slot, "current")?.to_owned(),
                options,
            });
        }
        Ok(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            agent: agent.to_owned(),
            status: status.to_owned(),
            // 结构体字段顺序与旧网关的 JSON.stringify 输入一致。
            version: version((id, agent, status, &fields))?,
            editable: can_edit && !fields.is_empty() && matches!(status, "ready" | "unread"),
            fields,
        })
    }

    pub(super) fn with_receipt(&self, receipt: &Value) -> Result<Self> {
        ensure!(
            receipt["accepted"] == true && receipt["session_id"] == self.id.as_str(),
            invalid_response()
        );
        Self::from_details(
            &json!({
                "id": self.id, "name": self.name, "agent": self.agent,
                "status": field(receipt, "status")?, "config": items(&receipt["config"])?,
            }),
            true,
        )
    }
}

fn find_slot<'a>(config: &'a [Value], category: &str) -> Option<&'a Value> {
    config.iter().find(|item| item["category"] == category)
}

fn choices(slot: Option<&Value>) -> Result<Vec<Choice>> {
    let Some(slot) = slot else {
        return Ok(Vec::new());
    };
    items(&slot["options"])?
        .iter()
        .map(|option| {
            let value = field(option, "value")?;
            ensure!(!value.is_empty(), invalid_response());
            Ok(Choice {
                value: value.to_owned(),
                title: field(option, "label")?.to_owned(),
            })
        })
        .collect()
}

fn provider(item: &Value) -> Result<Value> {
    let config = if item["config"].is_null() {
        &[]
    } else {
        items(&item["config"])?
    };
    let mut result = json!({"agent": field(item, "agent")?, "name": field(item, "name")?});
    for (key, category) in PARAMETERS {
        result[key] = serde_json::to_value(choices(find_slot(config, category))?)?;
    }
    Ok(result)
}

#[derive(Serialize)]
pub(super) struct QueueEntry {
    pub id: Uuid,
    text: String,
    attachments: usize,
    pub notification: bool,
}

fn queue_entry(item: &Value) -> Result<QueueEntry> {
    let id = uuid(field(item, "id")?).context(invalid_response())?;
    let text = field(item, "text")?;
    let prefix = utf16_prefix(text, 2000);
    let attachments = ["images", "files", "contexts"]
        .iter()
        .filter_map(|key| item[*key].as_array().map(Vec::len))
        .sum();
    Ok(QueueEntry {
        id,
        text: if prefix.len() == text.len() {
            text.to_owned()
        } else {
            format!("{prefix}…")
        },
        attachments,
        notification: item["notification"] == true,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Tasks {
    id: String,
    name: String,
    pub status: String,
    pub can_steer: bool,
    pub active_turn_id: Option<Uuid>,
    pub version: String,
    pub queue: Vec<QueueEntry>,
    approvals: Vec<String>,
}

fn task_snapshot(session: &Value, queue: &Value, approvals: Vec<String>) -> Result<Tasks> {
    let id = field(session, "id")?;
    let status = field(session, "status")?;
    let can_steer = session["can_steer"].as_bool().context(invalid_response())?;
    let active_turn_id = match session.get("active_turn_id") {
        Some(Value::Null) => None,
        Some(Value::String(raw)) => Some(uuid(raw).context(invalid_response())?),
        _ => return Err(invalid_response().into()),
    };
    let queue: Vec<_> = items(queue)?
        .iter()
        .map(queue_entry)
        .collect::<Result<_>>()?;
    let queue_ids: Vec<_> = queue.iter().map(|item| item.id).collect();
    Ok(Tasks {
        id: id.to_owned(),
        name: field(session, "name")?.to_owned(),
        status: status.to_owned(),
        can_steer,
        active_turn_id,
        version: version((
            id,
            status,
            &session["updated_at"],
            can_steer,
            active_turn_id,
            &approvals,
            &queue_ids,
        ))?,
        queue,
        approvals,
    })
}

impl Host<'_> {
    async fn project_list(&self) -> Result<Value> {
        self.query(Command::Project {
            action: cli::Project::List,
        })
        .await
    }

    async fn workspace_list(&self) -> Result<Value> {
        self.query(Command::Workspace {
            action: cli::Workspace::List,
        })
        .await
    }

    async fn session_list(&self, workspace: Option<&str>, archived: bool) -> Result<Value> {
        self.session(Session::List {
            workspace: workspace.map(str::to_owned),
            archived,
            side_chat: false,
            parent: None,
            since: None,
        })
        .await
    }

    pub(super) async fn directory(&self) -> Result<Value> {
        let (raw_projects, raw_workspaces, sessions) = tokio::try_join!(
            self.project_list(),
            self.workspace_list(),
            self.session_list(self.scope, false)
        )?;
        let stats = workspace_status(items(&sessions)?, self.scope);
        Ok(json!({"projects": projects(&raw_projects, &raw_workspaces, self.scope, &stats)?}))
    }

    pub(super) async fn workspace(&self, id: &str, archived: bool) -> Result<Value> {
        let (raw_projects, raw_workspaces, raw_sessions) = tokio::try_join!(
            self.project_list(),
            self.workspace_list(),
            self.session_list(Some(id), archived)
        )?;
        for project in projects(&raw_projects, &raw_workspaces, Some(id), &HashMap::new())? {
            if let Some(workspace) = project.workspaces.into_iter().find(|w| w.id == id) {
                let sessions = items(&raw_sessions)?
                    .iter()
                    .filter(|row| in_workspace(row, id, archived))
                    .map(session_summary)
                    .collect::<Result<Vec<_>>>()?;
                return Ok(
                    json!({"id": id, "name": workspace.name, "project": project.name, "sessions": sessions}),
                );
            }
        }
        Err(workspace_not_found().into())
    }

    pub(super) async fn providers(&self) -> Result<Vec<Value>> {
        let result = self
            .query(Command::Provider {
                action: cli::Provider::Models {
                    agent: None,
                    refresh: false,
                },
            })
            .await?;
        items(&result)?
            .iter()
            .filter(|item| item["enabled"] == true && item["available"] == true)
            .map(provider)
            .collect()
    }

    pub(super) async fn owned_session(
        &self,
        workspace: &str,
        id: &str,
        archived: bool,
    ) -> Result<Value> {
        let list = self.session_list(Some(workspace), archived).await?;
        items(&list)?
            .iter()
            .find(|row| row["id"] == id && in_workspace(row, workspace, archived))
            .cloned()
            .context(session_not_found())
    }

    pub(super) async fn config(&self, workspace: &str, id: &str) -> Result<Config> {
        self.owned_session(workspace, id, false).await?;
        let details = self.session(Session::Show { id: id.to_owned() }).await?;
        ensure!(
            details["id"] == id && in_workspace(&details, workspace, false),
            session_not_found()
        );
        Config::from_details(&details, self.role != Role::Viewer)
    }

    pub(super) async fn tasks(&self, workspace: &str, id: &str) -> Result<Tasks> {
        let session = self.owned_session(workspace, id, false).await?;
        let queue = self.session(Session::Queue { id: id.to_owned() }).await?;
        let approvals = if session["status"] == "awaiting_approval" {
            let details = self.session(Session::Show { id: id.to_owned() }).await?;
            let changed = || ErrorCode::Conflict.message("审批状态已变化，请刷新后确认");
            ensure!(
                details["id"] == id
                    && details["workspace_id"] == workspace
                    && details["status"] == "awaiting_approval",
                changed()
            );
            details["approvals"]
                .as_array()
                .context(changed())?
                .iter()
                .map(|approval| {
                    approval["tool_call"]["title"]
                        .as_str()
                        .filter(|title| !trim(title).is_empty())
                        .map_or("智能体操作", |title| utf16_prefix(title, 300))
                        .to_owned()
                })
                .collect()
        } else {
            Vec::new()
        };
        task_snapshot(&session, &queue, approvals)
    }

    pub(super) async fn conversation(&self, workspace: &str, id: &str) -> Result<Value> {
        let mut summary = session_summary(&self.owned_session(workspace, id, false).await?)?;
        summary["messages"] = json!(self.read_messages(workspace, id).await?);
        Ok(summary)
    }

    async fn read_messages(&self, workspace: &str, id: &str) -> Result<Vec<Value>> {
        timeout_at(Instant::now() + Duration::from_secs(10), async {
            let mut connected = false;
            loop {
                let error = match self
                    .session(Session::Read {
                        id: id.to_owned(),
                        limit: MESSAGE_LIMIT,
                        search: None,
                        since: None,
                    })
                    .await
                {
                    Ok(raw) => return mobile_messages(&raw),
                    Err(error) => error,
                };
                match error.downcast_ref::<CommandError>().map(|error| error.code) {
                    Some(ErrorCode::HistoryNotLoaded) if self.role == Role::Viewer => {
                        return Err(error);
                    }
                    Some(ErrorCode::HistoryNotLoaded) if !connected => {
                        if let Some(_control) = super::controls::Control::acquire(id) {
                            self.owned_session(workspace, id, false).await?;
                            self.connect(id).await?;
                            connected = true;
                        }
                    }
                    Some(ErrorCode::HistoryLoading | ErrorCode::HistoryNotLoaded) => {}
                    _ => return Err(error),
                }
                sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context(ErrorCode::HistoryLoading.message("会话历史仍在加载，请稍后重试"))?
    }

    pub(super) async fn connect(&self, id: &str) -> Result<()> {
        let receipt = self.session(Session::Connect { id: id.to_owned() }).await?;
        ensure!(receipt["accepted"] == true, invalid_response());
        Ok(())
    }
}

fn in_workspace(row: &Value, workspace: &str, archived: bool) -> bool {
    row["workspace_id"] == workspace
        && row["status"]
            .as_str()
            .is_some_and(|s| (s == "archived") == archived)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::cloud::views::controls::TaskControl;

    const ID: &str = "chat-11111111111111111111111111111111";
    const TURN: &str = "2054ec62-84f4-4fdc-9f3e-1892de57f512";
    const MESSAGE: &str = "3b2ddb45-b554-4d0b-a38e-449269936aa5";

    #[test]
    fn directory_preserves_project_order_and_restricts_workspace_badges() -> Result<()> {
        let dirs = json!([
            {"name": "同名", "workspace_ids": ["gone", "one"]},
            {"name": "同名", "workspace_ids": ["two"]},
            {"name": "空项目", "workspace_ids": []}
        ]);
        let workspaces = json!([
            {"id": "two", "name": "第二个", "directory": "private"},
            {"id": "one", "name": "第一个"},
            {"id": "scratch", "name": "独立", "scratch": true}
        ]);
        let sessions = json!([
            {"workspace_id": "one", "status": "awaiting_answer"},
            {"workspace_id": "one", "status": "queued"},
            {"workspace_id": "one", "status": "unread"},
            {"workspace_id": "one", "status": "archived"},
            {"workspace_id": "two", "status": "failed"}
        ]);
        let stats = workspace_status(items(&sessions)?, None);
        let all = serde_json::to_value(projects(&dirs, &workspaces, None, &stats)?)?;
        assert_eq!(
            all,
            json!([
                {"name": "同名", "workspaces": [{"id": "one", "name": "第一个", "status": {"pending": 1, "running": 1, "unread": 1}}]},
                {"name": "同名", "workspaces": [{"id": "two", "name": "第二个", "status": {"pending": 1}}]},
                {"name": "空项目", "workspaces": []},
                {"name": "未关联项目", "workspaces": [{"id": "scratch", "name": "独立"}]}
            ])
        );
        let stats = workspace_status(items(&sessions)?, Some("two"));
        let one = serde_json::to_value(projects(&dirs, &workspaces, Some("two"), &stats)?)?;
        assert_eq!(
            one,
            json!([
                {"name": "同名", "workspaces": [{"id": "two", "name": "第二个", "status": {"pending": 1}}]}
            ])
        );
        assert!(projects(&dirs, &workspaces, Some("gone"), &stats).is_err());
        Ok(())
    }

    #[test]
    fn session_projection_preserves_only_mobile_fields() -> Result<()> {
        let raw = json!({
            "id": ID, "name": "会话", "agent": "Codex", "status": "failed",
            "workspace_id": "one", "queue_count": 2, "error": "  错误  ",
            "updated_at": "2026-12-30T09:00:00+08:00", "provider_session_id": "private"
        });
        assert!(in_workspace(&raw, "one", false));
        assert!(!in_workspace(&raw, "two", false));
        assert!(!in_workspace(&raw, "one", true));
        assert_eq!(
            session_summary(&raw)?,
            json!({
                "id": ID, "name": "会话", "agent": "Codex", "status": "failed",
                "queued": 2, "error": "错误", "updatedAt": "2026-12-30T09:00:00+08:00"
            })
        );
        let mut raw_messages = (0..61).map(|i| json!({
            "role": "user", "text": i.to_string(), "truncated": false, "images": ["private"],
        })).collect::<Vec<_>>();
        raw_messages.push(json!({"role": "tool", "text": "private"}));
        let messages = mobile_messages(&json!(raw_messages))?;
        assert_eq!(messages.len(), 60);
        assert_eq!(
            messages[0],
            json!({"role": "user", "text": "1", "truncated": false})
        );
        Ok(())
    }

    #[test]
    fn config_version_matches_gateway_and_viewer_config_is_read_only() -> Result<()> {
        let mut raw = json!({
            "id": ID, "name": "会话", "agent": "Codex", "status": "ready",
            "config": [
                {"key": "model_id", "category": "model", "current": "gpt-test",
                 "options": [{"value": "gpt-test", "label": "Test"}]},
                {"key": "effort_id", "category": "thought_level", "current": "high",
                 "options": [{"value": "high", "label": "高"}]},
                {"key": "EFFORT", "category": "other", "current": "low", "options": []}
            ]
        });
        let mutable = Config::from_details(&raw, true)?;
        let read_only = Config::from_details(&raw, false)?;
        assert!(mutable.editable);
        assert!(!read_only.editable);
        assert_eq!(mutable.fields.len(), 1);
        assert_eq!(mutable.version, read_only.version);
        assert_eq!(
            mutable.version,
            "0bf9f1d1f0ce5a5f4d9e46f95ac2976bdd57970fec3e1cbf1d2ff869368d0af3"
        );
        raw["status"] = json!("running");
        let running = Config::from_details(&raw, true)?;
        assert!(!running.editable);
        assert_ne!(running.version, mutable.version);
        Ok(())
    }

    #[test]
    fn provider_projection_uses_mobile_categories_and_names() -> Result<()> {
        let raw = json!({
            "agent": "codex", "name": "Codex", "enabled": true, "available": true,
            "config": [
                {"category": "thought_level", "options": [{"value": "high", "label": "高"}]},
                {"category": "mode", "options": [{"value": "full-access", "label": "权限"}]}
            ]
        });
        assert_eq!(
            provider(&raw)?,
            json!({
                "agent": "codex", "name": "Codex", "model": [],
                "effort": [{"value": "high", "title": "高"}], "speed": []
            })
        );
        Ok(())
    }

    #[test]
    fn tasks_use_gateway_versions_and_validate_current_turn_and_receipt() -> Result<()> {
        let mut row = json!({
            "id": ID, "name": "会话", "status": "running", "can_steer": true, "active_turn_id": TURN,
            "updated_at": "2026-12-30T09:00:00+08:00"
        });
        let mut queue = json!([{"id": MESSAGE, "text": "检查", "files": [{"path": "private"}]}]);
        let tasks = task_snapshot(&row, &queue, Vec::new())?;
        assert_eq!(
            tasks.version,
            "c9fd087e38eb5e88a98e7c7c3021a84782bfe0ce139281e6423a1b6abc165f56"
        );
        assert_eq!(
            json!(&tasks)["queue"][0],
            json!({
                "id": MESSAGE, "text": "检查", "attachments": 1, "notification": false
            })
        );
        let payload = json!({"version": tasks.version, "action": "steer", "message": MESSAGE});
        let control = TaskControl::parse(&payload)?;
        assert!(matches!(control.command(ID, &tasks)?,
            Session::Steer { message, turn, .. } if Some(message) == uuid(MESSAGE) && turn == uuid(TURN)
        ));
        assert!(
            control
                .confirm(&json!({"accepted": true, "message_id": TURN}))
                .is_err()
        );
        assert!(
            control
                .confirm(&json!({"accepted": false, "message_id": MESSAGE}))
                .is_err()
        );
        control.confirm(&json!({"accepted": true, "message_id": MESSAGE}))?;
        queue[0]["notification"] = json!(true);
        let notification = task_snapshot(&row, &queue, Vec::new())?;
        assert!(control.command(ID, &notification).is_err());
        row["active_turn_id"] = json!(MESSAGE);
        let new_turn = task_snapshot(&row, &queue, Vec::new())?;
        assert_ne!(tasks.version, new_turn.version);
        assert!(control.command(ID, &new_turn).is_err());
        Ok(())
    }
}
