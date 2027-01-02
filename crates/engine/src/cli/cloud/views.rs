use super::Role;
use crate::cli::{self, Command, CommandError, ErrorCode, Session};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;
use uuid::Uuid;

mod controls;
mod pages;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct View {
    pub method: String,
    pub path: String,
    pub body: Option<Value>,
}

#[derive(Clone, Copy)]
enum Resource {
    Conversation,
    Tasks,
    Config,
    Extensions,
    Answer,
    Archive,
    Read,
    Messages,
}

#[derive(Clone, Copy)]
enum GroupResource {
    Detail,
    Messages,
    Control,
}

#[derive(Clone, Copy)]
enum Route<'a> {
    Directory,
    Providers,
    Extensions,
    Schedules,
    ScheduleAction(Uuid),
    Workspace {
        id: &'a str,
        archived: bool,
    },
    Flowchart(&'a str),
    Create(&'a str),
    CreateGroup(&'a str),
    Group {
        workspace: &'a str,
        id: Uuid,
        resource: GroupResource,
    },
    Session {
        workspace: &'a str,
        id: &'a str,
        resource: Resource,
    },
}

fn route<'a>(scope: Option<&str>, view: &'a View) -> Result<Route<'a>> {
    let parts: Vec<_> = view.path.splitn(8, '/').collect();
    let route = match parts.as_slice() {
        ["", "v1", "workspaces"] => Route::Directory,
        ["", "v1", "providers"] => Route::Providers,
        ["", "v1", "extensions"] => Route::Extensions,
        ["", "v1", "schedules"] => {
            ensure!(
                scope.is_none(),
                ErrorCode::Forbidden.message("当前设备仅授权访问指定工作区")
            );
            Route::Schedules
        }
        ["", "v1", "schedules", raw_id] => {
            ensure!(
                scope.is_none(),
                ErrorCode::Forbidden.message("当前设备仅授权访问指定工作区")
            );
            let id = uuid(raw_id).context(rejected("找不到指定定时任务"))?;
            Route::ScheduleAction(id)
        }
        ["", "v1", "workspaces", id] => Route::Workspace {
            id,
            archived: false,
        },
        ["", "v1", "workspaces", id, "archived"] => Route::Workspace { id, archived: true },
        ["", "v1", "workspaces", id, "flowchart"] => Route::Flowchart(id),
        ["", "v1", "workspaces", id, "sessions"] => Route::Create(id),
        ["", "v1", "workspaces", id, "groups"] => Route::CreateGroup(id),
        [
            "",
            "v1",
            "workspaces",
            workspace,
            "groups",
            raw_id,
            rest @ ..,
        ] => {
            let resource = match rest {
                [] => GroupResource::Detail,
                ["messages"] => GroupResource::Messages,
                ["control"] => GroupResource::Control,
                _ => return Err(rejected("找不到接口").into()),
            };
            let id = uuid(raw_id).context(session_not_found())?;
            Route::Group {
                workspace,
                id,
                resource,
            }
        }
        ["", "v1", "workspaces", workspace, "sessions", id, rest @ ..] => {
            let resource = match rest {
                [] => Resource::Conversation,
                ["tasks"] => Resource::Tasks,
                ["config"] => Resource::Config,
                ["extensions"] => Resource::Extensions,
                ["answer"] => Resource::Answer,
                ["archive"] => Resource::Archive,
                ["read"] => Resource::Read,
                ["messages"] => Resource::Messages,
                _ => return Err(rejected("找不到接口").into()),
            };
            ensure!(session_id(id), session_not_found());
            Route::Session {
                workspace,
                id,
                resource,
            }
        }
        _ => return Err(rejected("找不到接口").into()),
    };
    let target = match route {
        Route::Workspace { id, .. }
        | Route::Flowchart(id)
        | Route::Create(id)
        | Route::CreateGroup(id) => Some(id),
        Route::Group { workspace, .. } | Route::Session { workspace, .. } => Some(workspace),
        Route::Directory | Route::Providers | Route::Extensions | Route::Schedules => None,
        Route::ScheduleAction(_) => None,
    };
    ensure!(
        scope.is_none_or(workspace_id)
            && target.is_none_or(|id| workspace_id(id) && scope.is_none_or(|scope| id == scope)),
        workspace_not_found()
    );
    let allowed = match route {
        Route::Directory
        | Route::Providers
        | Route::Extensions
        | Route::Schedules
        | Route::Workspace { .. }
        | Route::Flowchart(_)
        | Route::Group {
            resource: GroupResource::Detail,
            ..
        }
        | Route::Session {
            resource: Resource::Conversation,
            ..
        } => view.method == "GET",
        Route::Session {
            resource: Resource::Tasks | Resource::Config,
            ..
        } => matches!(view.method.as_str(), "GET" | "POST"),
        Route::ScheduleAction(_)
        | Route::Create(_)
        | Route::CreateGroup(_)
        | Route::Group { .. }
        | Route::Session { .. } => view.method == "POST",
    };
    ensure!(
        allowed,
        ErrorCode::Unsupported.message("接口不支持该请求方法")
    );
    if view.method == "GET" {
        ensure!(view.body.is_none(), rejected("此请求不接受请求体"));
    }
    Ok(route)
}

pub(super) async fn call(
    dir: &Path,
    role: Role,
    workspace: Option<&str>,
    view: &View,
) -> Result<Value> {
    let route = route(workspace, view)?;
    let host = Host {
        dir,
        role,
        scope: workspace,
    };
    if view.method == "POST" {
        ensure!(
            role != Role::Viewer,
            ErrorCode::Forbidden.message("当前设备只有只读权限")
        );
        let body = view
            .body
            .as_ref()
            .context(rejected("请求体必须是有效的 UTF-8 JSON"))?;
        ensure!(
            serde_json::to_vec(body)?.len() <= 64 * 1024,
            rejected("请求体超过 64 KiB")
        );
        return host.mutate(route, body).await;
    }
    match route {
        Route::Directory => host.directory().await,
        Route::Providers => Ok(Value::Array(host.providers().await?)),
        Route::Extensions => host.extensions_catalog(),
        Route::Schedules => host.schedules().await,
        Route::Workspace { id, archived } => host.workspace(id, archived).await,
        Route::Flowchart(id) => host.flowchart(id).await,
        Route::Group {
            workspace,
            id,
            resource: GroupResource::Detail,
        } => host.group_detail(workspace, id).await,
        Route::Session {
            workspace,
            id,
            resource: Resource::Conversation,
        } => host.conversation(workspace, id).await,
        Route::Session {
            workspace,
            id,
            resource: Resource::Tasks,
        } => serde_json::to_value(host.tasks(workspace, id).await?).map_err(Into::into),
        Route::Session {
            workspace,
            id,
            resource: Resource::Config,
        } => host.config_view(workspace, id).await,
        _ => unreachable!("GET 路由已经校验"),
    }
}

/// 订阅帧只用于触发重取。Watch 按会话 ID 定位，调用方可通过初始帧核对
/// workspace_id 和 session_id。每次推送由 call 校验归属并生成页面数据。
pub(super) fn subscription(workspace: Option<&str>, view: &View) -> Result<Session> {
    let route = route(workspace, view)?;
    ensure!(
        view.method == "GET",
        ErrorCode::Unsupported.message("此接口不支持订阅")
    );
    match route {
        Route::Directory => Ok(Session::WatchList {
            workspace: workspace.map(str::to_owned),
            archived: false,
            all: false,
        }),
        Route::Workspace { id, archived } => Ok(Session::WatchList {
            workspace: Some(id.to_owned()),
            archived,
            all: false,
        }),
        Route::Group {
            id,
            resource: GroupResource::Detail,
            ..
        } => Ok(Session::WatchGroup { id }),
        Route::Session { id, resource, .. } => Ok(Session::Watch {
            id: id.to_owned(),
            history: matches!(resource, Resource::Conversation),
        }),
        _ => Err(ErrorCode::Unsupported.message("此接口不支持订阅").into()),
    }
}

struct Host<'a> {
    dir: &'a Path,
    role: Role,
    scope: Option<&'a str>,
}

fn contains_local_path(message: &str) -> bool {
    message.contains("\\\\")
        || message
            .as_bytes()
            .windows(3)
            .any(|w| w[0].is_ascii_alphabetic() && w[1] == b':' && (w[2] == b'\\' || w[2] == b'/'))
}

fn map_error_code(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::WorkspaceNotFound => "找不到指定工作区",
        ErrorCode::SessionNotFound => "找不到指定会话",
        ErrorCode::ProviderUnavailable => "会话供应商暂不可用",
        ErrorCode::StaleTurn => "指定轮次已过期，请重新读取会话",
        ErrorCode::Conflict => "任务或队列状态已变化，请刷新后确认",
        ErrorCode::Busy => "工作台正忙，请稍后重试",
        ErrorCode::Disconnected => "工作台连接已断开",
        ErrorCode::Timeout => "等待工作台响应超时",
        ErrorCode::Unsupported => "当前宿主不支持此操作",
        ErrorCode::Forbidden => "当前会话无权执行此操作",
        ErrorCode::HistoryLoading => "会话历史仍在加载，请稍后重试",
        ErrorCode::HistoryNotLoaded => "会话历史尚未加载",
        ErrorCode::Rejected => "工作台未能完成操作",
    }
}

impl Host<'_> {
    async fn query(&self, command: Command) -> Result<Value> {
        cli::dispatch(self.dir, command, false)
            .await
            .map_err(|error| {
                let code = error
                    .downcast_ref::<CommandError>()
                    .map_or(ErrorCode::Rejected, |e| e.code);
                code.message(map_error_code(code)).into()
            })
    }

    async fn query_detail(&self, command: Command) -> Result<Value> {
        cli::dispatch(self.dir, command, false)
            .await
            .map_err(|error| {
                if let Some(err) = error.downcast_ref::<CommandError>() {
                    if matches!(
                        err.code,
                        ErrorCode::Rejected | ErrorCode::Conflict | ErrorCode::Forbidden
                    ) && !err.error.trim().is_empty()
                        && !contains_local_path(&err.error)
                    {
                        return err.code.message(err.error.clone()).into();
                    }
                    return err.code.message(map_error_code(err.code)).into();
                }
                let text = error.to_string();
                let cleaned = trim(&text);
                if !cleaned.is_empty()
                    && cleaned.chars().count() <= 200
                    && !contains_local_path(cleaned)
                {
                    return ErrorCode::Rejected.message(cleaned).into();
                }
                ErrorCode::Rejected
                    .message(map_error_code(ErrorCode::Rejected))
                    .into()
            })
    }

    async fn session(&self, action: Session) -> Result<Value> {
        self.query(Command::Session { action }).await
    }
}

pub(super) fn workspace_id(id: &str) -> bool {
    id.len() <= 128
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn session_id(id: &str) -> bool {
    id.split_once('-').is_some_and(|(prefix, suffix)| {
        !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_lowercase()) && hex(suffix, 32)
    })
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn uuid(raw: &str) -> Option<Uuid> {
    let id = Uuid::try_parse(raw).ok()?;
    (id.hyphenated().to_string() == raw).then_some(id)
}

fn version(data: impl Serialize) -> Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(&data)?)))
}

fn invalid_response() -> CommandError {
    rejected("工作台返回了无效数据")
}

fn rejected(message: &str) -> CommandError {
    ErrorCode::Rejected.message(message)
}

fn workspace_not_found() -> CommandError {
    ErrorCode::WorkspaceNotFound.message("找不到指定工作区")
}

fn session_not_found() -> CommandError {
    ErrorCode::SessionNotFound.message("找不到指定会话")
}

fn task_conflict() -> CommandError {
    ErrorCode::Conflict.message("任务或队列状态已变化，请刷新后确认")
}

fn items(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context(invalid_response())
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a str> {
    value[name].as_str().context(invalid_response())
}

fn trim(value: &str) -> &str {
    value.trim_matches(|ch: char| ch == '\u{feff}' || (ch.is_whitespace() && ch != '\u{85}'))
}

#[cfg(test)]
mod tests;
