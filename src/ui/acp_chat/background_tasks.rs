use super::transcript::{ToolResult, compact_elapsed_label, subagents::antigravity_brain_dir};
use super::*;
use agent_client_protocol::v1::schema::ToolKind;
use gpui::assets::IconName;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use url::Url;

const BACKGROUND_TASK_MARKER: &str = "Tool is running as a background task with task id:";
const TASK_DESCRIPTION_PREFIX: &str = "Task Description:";
const TASK_LOGS_PREFIX: &str = "Task logs are available at:";
const CREATED_AT_PREFIX: &str = "Created At:";
const COMPLETED_AT_PREFIX: &str = "Completed At:";
const BACKGROUND_TASKS_MAX_HEIGHT: f32 = 148.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BackgroundTaskStatus {
    #[default]
    Running,
    Completed,
    Cancelled,
    Failed,
}

impl BackgroundTaskStatus {
    pub(super) fn is_running(self) -> bool {
        self == Self::Running
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TranscriptTaskInfo {
    pub status: BackgroundTaskStatus,
    pub started_at: Option<chrono::DateTime<chrono::Local>>,
    pub log_path: Option<PathBuf>,
    pub description: Option<String>,
    pub title: Option<String>,
    pub detail: Option<String>,
    pub is_daemon: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PendingSteerQuery {
    pub entry: usize,
    pub normalized_text: String,
    pub occurrence: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct AntigravityLiveSyncResult {
    pub tasks: HashMap<String, TranscriptTaskInfo>,
    pub confirmed_steers: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ActiveBackgroundTask {
    pub tool_id: ToolCallId,
    pub task_id: String,
    pub short_id: String,
    pub title: String,
    pub detail: Option<String>,
    pub is_daemon: bool,
    pub log_path: Option<PathBuf>,
    pub started_at: Option<chrono::DateTime<chrono::Local>>,
}

impl ActiveBackgroundTask {
    pub(super) fn elapsed(&self, now: chrono::DateTime<chrono::Local>) -> Option<Duration> {
        let started = self.started_at?;
        let millis = (now - started).num_milliseconds();
        Some(Duration::from_millis(millis.max(0) as u64))
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct BackgroundTasksState {
    pub expanded: bool,
    pub dismissed_tasks: HashSet<String>,
    pub started_at_seen: HashMap<String, chrono::DateTime<chrono::Local>>,
    pub transcript_states: HashMap<String, TranscriptTaskInfo>,
    pub cancelled_tasks: HashSet<String>,
}

impl BackgroundTasksState {
    pub(super) fn toggle(&mut self) {
        self.expanded = !self.expanded;
    }

    pub(super) fn dismiss_current(&mut self, active: &[ActiveBackgroundTask]) {
        for task in active {
            self.dismissed_tasks.insert(task.task_id.clone());
        }
        self.expanded = false;
    }

    pub(super) fn clear(&mut self) {
        self.expanded = false;
        self.dismissed_tasks.clear();
        self.started_at_seen.clear();
        self.transcript_states.clear();
        self.cancelled_tasks.clear();
    }
}

#[derive(Clone, Debug)]
struct SpawnedTaskNotice {
    task_id: String,
    description: Option<String>,
    log_path: Option<PathBuf>,
    started_at: Option<chrono::DateTime<chrono::Local>>,
}

fn parse_spawned_background_task(text: &str) -> Option<SpawnedTaskNotice> {
    let mut task_id = None;
    let mut description = None;
    let mut log_path = None;
    let mut started_at = None;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if task_id.is_none() {
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix(CREATED_AT_PREFIX) {
                if started_at.is_none() {
                    started_at = parse_timestamp_local(rest.trim());
                }
                continue;
            }
            if line.starts_with(COMPLETED_AT_PREFIX) {
                continue;
            }
            if let Some(rest) = line.strip_prefix(BACKGROUND_TASK_MARKER) {
                let id = rest.trim();
                if is_valid_task_id(id) {
                    task_id = Some(id.to_owned());
                    continue;
                }
            }
            // Any other non-empty line before the marker means this is regular tool output
            // (e.g. `Command exited with code 0.` or echoed transcript logs), not a
            // framework-generated background task stub.
            return None;
        }
        if description.is_none()
            && let Some(rest) = line.strip_prefix(TASK_DESCRIPTION_PREFIX)
        {
            let desc = rest.trim();
            if !desc.is_empty() {
                description = Some(desc.to_owned());
            }
            continue;
        }
        if log_path.is_none()
            && let Some(rest) = line.strip_prefix(TASK_LOGS_PREFIX)
        {
            let uri = rest.trim();
            log_path = file_uri_to_path(uri);
            continue;
        }
        if started_at.is_none()
            && let Some(rest) = line.strip_prefix(CREATED_AT_PREFIX)
        {
            started_at = parse_timestamp_local(rest.trim());
        }
    }

    Some(SpawnedTaskNotice {
        task_id: task_id?,
        description,
        log_path,
        started_at,
    })
}

fn parse_timestamp_local(raw: &str) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.with_timezone(&chrono::Local))
}

fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    Url::parse(uri).ok()?.to_file_path().ok()
}

fn unwrap_json_quoted(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('"')
        && trimmed.ends_with('"')
        && trimmed.len() >= 2
        && let Ok(unquoted) = serde_json::from_str::<String>(trimmed)
    {
        return unquoted.trim().to_owned();
    }
    trimmed.to_owned()
}

fn collapse_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn tool_output_texts<'a>(tool: &'a Tool, scratch: &'a mut Vec<String>) -> Vec<&'a str> {
    if let Some(output) = &tool.output {
        if let Some(s) = output.as_str() {
            scratch.push(s.to_owned());
        } else if let Some(obj) = output.as_object() {
            for key in ["output", "content", "result", "text"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    scratch.push(s.to_owned());
                }
            }
        }
    }
    let mut out: Vec<&'a str> = scratch.iter().map(String::as_str).collect();
    for item in &tool.content {
        if let ToolResult::Text(_, text) = item {
            out.push(text.as_str());
        }
    }
    out
}

impl Tool {
    fn can_spawn_background_task(&self) -> bool {
        match self.canonical_tool_name() {
            Some(name) => matches!(name, "run_command" | "run_workflow" | "schedule"),
            None => matches!(self.kind, ToolKind::Execute | ToolKind::Other),
        }
    }

    pub(in crate::ui::acp_chat) fn is_antigravity_background_task_related(&self) -> bool {
        if matches!(
            self.canonical_tool_name(),
            Some("manage_task" | "run_workflow" | "schedule" | "run_command")
        ) {
            return true;
        }
        if !self.can_spawn_background_task() {
            return false;
        }
        let mut scratch = Vec::new();
        tool_output_texts(self, &mut scratch)
            .into_iter()
            .any(|text| parse_spawned_background_task(text).is_some())
    }

    fn extract_spawned_task(
        &self,
        tool_id: &ToolCallId,
    ) -> Option<(ActiveBackgroundTask, Option<String>)> {
        if !self.can_spawn_background_task() {
            return None;
        }
        let mut scratch = Vec::new();
        let notice = tool_output_texts(self, &mut scratch)
            .into_iter()
            .find_map(parse_spawned_background_task)?;

        let short_id = notice
            .task_id
            .rsplit('/')
            .next()
            .unwrap_or(&notice.task_id)
            .trim()
            .to_owned();
        let is_daemon = self
            .input
            .as_ref()
            .and_then(|input| input.get("IsDaemon").or_else(|| input.get("is_daemon")))
            .is_some_and(|val| {
                val.as_bool() == Some(true)
                    || val
                        .as_str()
                        .is_some_and(|s| unwrap_json_quoted(s).eq_ignore_ascii_case("true"))
            });

        let summary_input = self
            .subagent_input_any(&["toolSummary", "Description", "Prompt"])
            .map(unwrap_json_quoted)
            .filter(|s| !s.is_empty());
        let command_input = self
            .subagent_input_any(&["CommandLine", "CronExpression"])
            .map(unwrap_json_quoted)
            .filter(|s| !s.is_empty());
        let cleaned_title = {
            let t = collapse_single_line(&self.title);
            (!t.is_empty()
                && !matches!(
                    t.as_str(),
                    "run_command"
                        | "Run run_command"
                        | "schedule"
                        | "Run schedule"
                        | "run_workflow"
                ))
            .then_some(t)
        };

        let raw_detail = command_input
            .or_else(|| notice.description.clone())
            .map(|s| collapse_single_line(&s))
            .filter(|s| !s.is_empty());

        let title = summary_input
            .or(cleaned_title)
            .or_else(|| raw_detail.clone())
            .unwrap_or_else(|| short_id.clone());

        let detail = raw_detail.filter(|d| d != &title);

        Some((
            ActiveBackgroundTask {
                tool_id: tool_id.clone(),
                task_id: notice.task_id,
                short_id,
                title,
                detail,
                is_daemon,
                log_path: notice.log_path,
                started_at: notice.started_at,
            },
            notice.description,
        ))
    }

    fn killed_task_id(&self) -> Option<String> {
        if self.canonical_tool_name() == Some("manage_task")
            && self.status == ToolCallStatus::Completed
        {
            let action = self
                .subagent_input_any(&["Action", "action"])
                .map(unwrap_json_quoted);
            if matches!(action.as_deref(), Some("kill"))
                && let Some(task_id) = self
                    .subagent_input_any(&["TaskId", "task_id"])
                    .map(unwrap_json_quoted)
                    .filter(|s| !s.is_empty())
            {
                return Some(task_id);
            }
        }
        let mut scratch = Vec::new();
        for text in tool_output_texts(self, &mut scratch) {
            if let Some(id) = parse_cancelled_task_output(text) {
                return Some(id);
            }
        }
        None
    }
}

fn parse_cancelled_task_output(text: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with(CREATED_AT_PREFIX)
            || line.starts_with(COMPLETED_AT_PREFIX)
        {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Task \"")
            && let Some((id, suffix)) = rest.split_once('"')
            && (suffix.contains("cancelled")
                || suffix.contains("canceled")
                || suffix.contains("killed"))
            && is_valid_task_id(id.trim())
        {
            return Some(id.trim().to_owned());
        }
        return None;
    }
    None
}

impl Chat {
    pub(super) fn should_discover_antigravity_background_tasks(&self) -> bool {
        self.core.phase.is_running()
    }

    pub(super) fn record_background_task_starts(&mut self) {
        let now = chrono::Local::now();
        let session_id = self.antigravity_session_id();
        for entry in &self.entries {
            if let Entry::Tools { ids } = entry {
                for id in ids {
                    if let Some(tool) = self.tools.get(id)
                        && let Some((task, _)) = tool.extract_spawned_task(id)
                        && session_id
                            .as_deref()
                            .is_none_or(|sid| task_belongs_to_session(&task.task_id, sid))
                    {
                        self.background_tasks
                            .started_at_seen
                            .entry(task.task_id)
                            .or_insert_with(|| task.started_at.unwrap_or(now));
                    }
                }
            }
        }
    }

    pub(super) fn mark_running_background_tasks_cancelled(&mut self) {
        let mut ids: Vec<String> = self
            .spawned_background_tasks()
            .into_iter()
            .map(|t| t.task_id)
            .collect();
        for (task_id, info) in &self.background_tasks.transcript_states {
            if info.status.is_running() {
                ids.push(task_id.clone());
            }
        }
        for id in ids {
            self.background_tasks.cancelled_tasks.insert(id);
        }
    }

    fn spawned_background_tasks(&self) -> Vec<ActiveBackgroundTask> {
        let session_id = self.antigravity_session_id();
        let mut seen = HashSet::new();
        let mut tasks = Vec::new();
        for entry in &self.entries {
            if let Entry::Tools { ids } = entry {
                for id in ids {
                    if let Some(tool) = self.tools.get(id)
                        && let Some((task, _)) = tool.extract_spawned_task(id)
                        && session_id
                            .as_deref()
                            .is_none_or(|sid| task_belongs_to_session(&task.task_id, sid))
                        && seen.insert(task.task_id.clone())
                    {
                        tasks.push(task);
                    }
                }
            }
        }
        tasks
    }

    fn killed_background_task_ids_in_chat(&self) -> HashSet<String> {
        let session_id = self.antigravity_session_id();
        let mut killed = HashSet::new();
        for tool in self.tools.values() {
            if let Some(id) = tool.killed_task_id()
                && session_id
                    .as_deref()
                    .is_none_or(|sid| task_belongs_to_session(&id, sid))
            {
                killed.insert(id);
            }
        }
        killed
    }

    pub(super) fn active_background_tasks(&self) -> Vec<ActiveBackgroundTask> {
        if self.core.phase == Phase::Offline {
            return Vec::new();
        }
        let killed = self.killed_background_task_ids_in_chat();
        let session_id = self.antigravity_session_id();
        let default_tasks_dir = session_id.as_deref().and_then(|sid| {
            let brain = antigravity_brain_dir()?;
            is_safe_id(sid).then(|| brain.join(sid).join(".system_generated").join("tasks"))
        });

        let mut active = Vec::new();
        let mut seen_ids = HashSet::new();
        for mut task in self.spawned_background_tasks() {
            seen_ids.insert(task.task_id.clone());
            if !task.is_daemon && !self.core.phase.is_running() {
                continue;
            }
            if killed.contains(&task.task_id)
                || self
                    .background_tasks
                    .cancelled_tasks
                    .contains(&task.task_id)
            {
                continue;
            }
            if let Some(info) = self.background_tasks.transcript_states.get(&task.task_id) {
                if !info.status.is_running() {
                    continue;
                }
                if task.started_at.is_none() {
                    task.started_at = info.started_at;
                }
                if task.log_path.is_none() {
                    task.log_path = info.log_path.clone();
                }
                if task.detail.is_none()
                    && let Some(desc) = &info.description
                {
                    let collapsed = collapse_single_line(desc);
                    if !collapsed.is_empty() && collapsed != task.title {
                        task.detail = Some(collapsed);
                    }
                }
            }
            if task.started_at.is_none() {
                task.started_at = self
                    .background_tasks
                    .started_at_seen
                    .get(&task.task_id)
                    .copied()
                    .or_else(|| {
                        self.active_turn.as_ref().map(|turn| {
                            let elapsed = turn.started_at.elapsed();
                            chrono::Local::now()
                                - chrono::Duration::from_std(elapsed).unwrap_or_default()
                        })
                    });
            }
            if task.log_path.is_none()
                && is_safe_id(&task.short_id)
                && let Some(dir) = &default_tasks_dir
            {
                task.log_path = Some(dir.join(format!("{}.log", task.short_id)));
            }
            active.push(task);
        }

        // Also surface running tasks discovered directly from Antigravity's transcript
        // (for tools like `run_workflow` whose ACP ToolCall keeps `output`/`content` empty
        // while running, or when reattaching to an already-running session).
        let mut transcript_only = Vec::new();
        for (task_id, info) in &self.background_tasks.transcript_states {
            if seen_ids.contains(task_id) || !info.status.is_running() {
                continue;
            }
            if session_id
                .as_deref()
                .is_some_and(|sid| !task_belongs_to_session(task_id, sid))
            {
                continue;
            }
            if !info.is_daemon && !self.core.phase.is_running() {
                continue;
            }
            if killed.contains(task_id) || self.background_tasks.cancelled_tasks.contains(task_id) {
                continue;
            }
            let short_id = task_id
                .rsplit('/')
                .next()
                .unwrap_or(task_id)
                .trim()
                .to_owned();
            let desc_collapsed = info
                .description
                .as_deref()
                .map(collapse_single_line)
                .filter(|s| !s.is_empty());
            let title = info
                .title
                .clone()
                .or_else(|| desc_collapsed.clone())
                .unwrap_or_else(|| short_id.clone());
            let detail = info
                .detail
                .clone()
                .or(desc_collapsed)
                .filter(|d| !d.is_empty() && d != &title);
            let started_at = info
                .started_at
                .or_else(|| self.background_tasks.started_at_seen.get(task_id).copied())
                .or_else(|| {
                    self.active_turn.as_ref().map(|turn| {
                        let elapsed = turn.started_at.elapsed();
                        chrono::Local::now()
                            - chrono::Duration::from_std(elapsed).unwrap_or_default()
                    })
                });
            let log_path = info.log_path.clone().or_else(|| {
                is_safe_id(&short_id)
                    .then(|| {
                        default_tasks_dir
                            .as_ref()
                            .map(|d| d.join(format!("{short_id}.log")))
                    })
                    .flatten()
            });
            transcript_only.push(ActiveBackgroundTask {
                tool_id: ToolCallId::new(format!("transcript:{task_id}")),
                task_id: task_id.clone(),
                short_id,
                title,
                detail,
                is_daemon: info.is_daemon,
                log_path,
                started_at,
            });
        }
        transcript_only.sort_by(|a, b| {
            a.started_at
                .cmp(&b.started_at)
                .then_with(|| a.task_id.cmp(&b.task_id))
        });
        active.extend(transcript_only);
        active
    }

    pub(super) fn visible_background_tasks(&self) -> Vec<ActiveBackgroundTask> {
        let active = self.active_background_tasks();
        if active.is_empty() {
            return active;
        }
        // If every currently active task was dismissed, keep hidden until a new non-dismissed task appears.
        if active
            .iter()
            .all(|t| self.background_tasks.dismissed_tasks.contains(&t.task_id))
        {
            return Vec::new();
        }
        active
    }

    pub(super) fn has_running_background_tasks(&self) -> bool {
        !self.active_background_tasks().is_empty()
    }

    pub(super) fn pending_steer_queries(&self) -> Vec<PendingSteerQuery> {
        if !self.core.phase.is_running() {
            return Vec::new();
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        let mut queries = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if let Entry::Message(RoleInChat::User, _, text, details) = entry {
                let norm = normalize_user_prompt_text(text);
                if norm.is_empty() {
                    continue;
                }
                let occ = counts.entry(norm.clone()).or_default();
                *occ += 1;
                if details
                    .as_ref()
                    .is_some_and(|d| d.steer == Some(SteerStatus::Pending))
                {
                    queries.push(PendingSteerQuery {
                        entry: idx,
                        normalized_text: norm,
                        occurrence: *occ,
                    });
                }
            }
        }
        queries
    }
}

fn normalize_user_prompt_text(raw: &str) -> String {
    yi_engine::cli::user_text(raw.trim()).trim().to_owned()
}

fn extract_transcript_user_request(content: &str) -> String {
    let inner = if let Some(start) = content.find("<USER_REQUEST>") {
        let after = &content[start + "<USER_REQUEST>".len()..];
        match after.find("</USER_REQUEST>") {
            Some(end) => &after[..end],
            None => after,
        }
    } else {
        content
    };
    normalize_user_prompt_text(inner)
}

fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn is_valid_task_id(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed != value {
        return false;
    }
    match trimmed.split_once('/') {
        Some((prefix, suffix)) => !suffix.contains('/') && is_safe_id(prefix) && is_safe_id(suffix),
        None => is_safe_id(trimmed),
    }
}

fn task_belongs_to_session(task_id: &str, session_id: &str) -> bool {
    match task_id.split_once('/') {
        Some((prefix, _)) => prefix == session_id,
        None => true,
    }
}

#[derive(Clone, Debug, Default)]
struct PlannedToolMeta {
    title: Option<String>,
    detail: Option<String>,
    is_daemon: bool,
}

fn transcript_arg_str(args: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        args.get(*key)
            .and_then(Value::as_str)
            .map(unwrap_json_quoted)
            .map(|s| collapse_single_line(&s))
            .filter(|s| !s.is_empty())
    })
}

fn transcript_arg_bool(args: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|key| {
        args.get(*key).is_some_and(|val| {
            val.as_bool() == Some(true)
                || val
                    .as_str()
                    .is_some_and(|s| unwrap_json_quoted(s).eq_ignore_ascii_case("true"))
        })
    })
}

fn transcript_path_for(brain_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !is_safe_id(session_id) {
        return None;
    }
    Some(
        brain_dir
            .join(session_id)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl"),
    )
}

pub(super) fn resolve_antigravity_live_sync(
    session_id: &str,
    task_ids: &HashSet<String>,
    discover_tasks: bool,
    pending_steers: &[PendingSteerQuery],
) -> AntigravityLiveSyncResult {
    let Some(brain_dir) = antigravity_brain_dir() else {
        return AntigravityLiveSyncResult::default();
    };
    resolve_antigravity_live_sync_in(
        &brain_dir,
        session_id,
        task_ids,
        discover_tasks,
        pending_steers,
    )
}

pub(super) fn resolve_antigravity_live_sync_in(
    brain_dir: &Path,
    session_id: &str,
    task_ids: &HashSet<String>,
    discover_tasks: bool,
    pending_steers: &[PendingSteerQuery],
) -> AntigravityLiveSyncResult {
    let want_steers = !pending_steers.is_empty();
    let want_tasks = discover_tasks || !task_ids.is_empty();
    if !want_tasks && !want_steers {
        return AntigravityLiveSyncResult::default();
    }
    let Some(path) = transcript_path_for(brain_dir, session_id) else {
        return AntigravityLiveSyncResult::default();
    };
    let Ok(file) = File::open(&path) else {
        return AntigravityLiveSyncResult::default();
    };

    let reader = BufReader::new(file);

    let mut user_input_counts: HashMap<String, usize> = HashMap::new();
    let mut planned_tool_meta: HashMap<u64, PlannedToolMeta> = HashMap::new();
    let mut task_steps: HashMap<String, (u64, TranscriptTaskInfo)> = HashMap::new();
    let mut killed_ids: HashSet<String> = HashSet::new();
    let mut terminal_messages: HashMap<String, BackgroundTaskStatus> = HashMap::new();
    let mut last_global_stop_step: Option<u64> = None;

    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let maybe_steer = want_steers && trimmed.contains("\"USER_INPUT\"");
        let maybe_planner = want_tasks
            && trimmed.contains("\"PLANNER_RESPONSE\"")
            && (trimmed.contains("manage_task")
                || trimmed.contains("run_workflow")
                || trimmed.contains("run_command")
                || trimmed.contains("\"schedule\""));
        let maybe_task = want_tasks
            && (maybe_planner
                || trimmed.contains(BACKGROUND_TASK_MARKER)
                || trimmed.contains("SYSTEM_MESSAGE")
                || trimmed.contains("cancelled.")
                || trimmed.contains("canceled.")
                || trimmed.contains("killed."));
        if !maybe_steer && !maybe_task {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let step_index = entry["step_index"].as_u64().unwrap_or(0);
        let kind = entry["type"].as_str().unwrap_or("");

        match kind {
            "USER_INPUT" if want_steers => {
                if let Some(content) = entry["content"].as_str() {
                    let norm = extract_transcript_user_request(content);
                    if !norm.is_empty() {
                        *user_input_counts.entry(norm).or_default() += 1;
                    }
                }
            }
            "PLANNER_RESPONSE" if want_tasks => {
                if let Some(calls) = entry["tool_calls"].as_array() {
                    for (idx, call) in calls.iter().enumerate() {
                        match call["name"].as_str() {
                            Some("manage_task") => {
                                let args = &call["args"];
                                let action = args
                                    .get("Action")
                                    .or_else(|| args.get("action"))
                                    .and_then(Value::as_str)
                                    .map(unwrap_json_quoted);
                                if action.as_deref() == Some("kill")
                                    && let Some(tid) = args
                                        .get("TaskId")
                                        .or_else(|| args.get("task_id"))
                                        .and_then(Value::as_str)
                                        .map(unwrap_json_quoted)
                                        .filter(|s| {
                                            is_valid_task_id(s)
                                                && task_belongs_to_session(s, session_id)
                                        })
                                {
                                    killed_ids.insert(tid);
                                }
                            }
                            Some("run_workflow" | "run_command" | "schedule") => {
                                let args = &call["args"];
                                let title = transcript_arg_str(
                                    args,
                                    &["toolSummary", "Description", "Prompt"],
                                );
                                let detail =
                                    transcript_arg_str(args, &["CommandLine", "CronExpression"]);
                                let is_daemon =
                                    transcript_arg_bool(args, &["IsDaemon", "is_daemon"]);
                                planned_tool_meta.insert(
                                    step_index + 1 + idx as u64,
                                    PlannedToolMeta {
                                        title,
                                        detail,
                                        is_daemon,
                                    },
                                );
                            }
                            _ => {}
                        }
                    }
                }
            }
            "GENERIC" if want_tasks => {
                if let Some(content) = entry["content"].as_str() {
                    let step_status = entry["status"].as_str();
                    if (step_status.is_none() || step_status == Some("RUNNING"))
                        && let Some(notice) = parse_spawned_background_task(content)
                        && task_belongs_to_session(&notice.task_id, session_id)
                        && (discover_tasks || task_ids.contains(&notice.task_id))
                    {
                        let created = notice.started_at.or_else(|| {
                            entry["created_at"].as_str().and_then(parse_timestamp_local)
                        });
                        let planned = planned_tool_meta.get(&step_index);
                        task_steps.insert(
                            notice.task_id,
                            (
                                step_index,
                                TranscriptTaskInfo {
                                    status: BackgroundTaskStatus::Running,
                                    started_at: created,
                                    log_path: notice.log_path,
                                    description: notice.description,
                                    title: planned.and_then(|m| m.title.clone()),
                                    detail: planned.and_then(|m| m.detail.clone()),
                                    is_daemon: planned.is_some_and(|m| m.is_daemon),
                                },
                            ),
                        );
                    } else if let Some(cancelled_id) = parse_cancelled_task_output(content)
                        && task_belongs_to_session(&cancelled_id, session_id)
                    {
                        killed_ids.insert(cancelled_id);
                    }
                }
            }
            "SYSTEM_MESSAGE" if want_tasks => {
                if let Some(content) = entry["content"].as_str()
                    && let Some((sender, body)) = parse_system_message(content)
                {
                    if sender == "system" {
                        if body.contains("subagents and background tasks have been stopped") {
                            last_global_stop_step = Some(step_index);
                        }
                    } else if task_belongs_to_session(&sender, session_id)
                        && (discover_tasks || task_ids.contains(&sender))
                    {
                        if body.contains("finished with result:") {
                            terminal_messages.insert(sender, BackgroundTaskStatus::Completed);
                        } else if body.contains("was canceled")
                            || body.contains("was cancelled")
                            || body.contains("terminated")
                        {
                            terminal_messages.insert(sender, BackgroundTaskStatus::Cancelled);
                        } else if body.contains("failed with") {
                            terminal_messages.insert(sender, BackgroundTaskStatus::Failed);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let mut tasks = HashMap::new();
    if want_tasks {
        let mut all_ids: HashSet<String> = task_steps.keys().cloned().collect();
        for id in task_ids {
            if task_belongs_to_session(id, session_id) {
                all_ids.insert(id.clone());
            }
        }
        for id in all_ids {
            let (step_idx, mut info) = task_steps.remove(&id).unwrap_or((
                0,
                TranscriptTaskInfo {
                    status: BackgroundTaskStatus::Running,
                    started_at: None,
                    log_path: None,
                    description: None,
                    title: None,
                    detail: None,
                    is_daemon: false,
                },
            ));
            if let Some(&status) = terminal_messages.get(&id) {
                info.status = status;
            } else if killed_ids.contains(&id)
                || last_global_stop_step.is_some_and(|stop_step| stop_step > step_idx)
            {
                info.status = BackgroundTaskStatus::Cancelled;
            }
            tasks.insert(id, info);
        }
    }

    let mut confirmed_steers = Vec::new();
    for query in pending_steers {
        if !query.normalized_text.is_empty()
            && user_input_counts
                .get(&query.normalized_text)
                .copied()
                .unwrap_or(0)
                >= query.occurrence
        {
            confirmed_steers.push(query.entry);
        }
    }

    AntigravityLiveSyncResult {
        tasks,
        confirmed_steers,
    }
}

fn parse_system_message(text: &str) -> Option<(String, String)> {
    let start = text.find("[Message]")?;
    let rest = &text[start..];
    let sender_idx = rest.find("sender=")?;
    let after_sender = &rest[sender_idx + "sender=".len()..];
    let sender_end = after_sender
        .find(|c: char| c.is_whitespace())
        .unwrap_or(after_sender.len());
    let sender = after_sender[..sender_end].trim().to_owned();
    let content_idx = rest.find("content=")?;
    let after_content = &rest[content_idx + "content=".len()..];
    let body = after_content
        .split("</SYSTEM_MESSAGE>")
        .next()
        .unwrap_or(after_content)
        .trim()
        .to_owned();
    (!sender.is_empty()).then_some((sender, body))
}

impl Workspace {
    pub(super) fn background_tasks_card(
        &self,
        slug: &str,
        surface: ChatSurface,
        chat: &Chat,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        if chat.core.phase.is_opening() && !chat.showing_cache {
            return None;
        }
        let tasks = chat.visible_background_tasks();
        if tasks.is_empty() {
            return None;
        }

        let theme = cx.theme();
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let expanded = chat.background_tasks.expanded;
        let now = chrono::Local::now();
        let count = tasks.len();
        let slug_owned = slug.to_owned();
        let can_preview_file = self.view.work_dir.is_some();

        let count_badge = row()
            .id(SharedString::from(format!(
                "bg-tasks-count-{}-{slug}",
                surface.index()
            )))
            .flex_shrink_0()
            .gap_1p5()
            .items_center()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme.ring)
            .child(
                Spinner::new()
                    .icon(Icon::new(IconName::LoaderCircle))
                    .with_size(px(12.))
                    .color(theme.ring),
            )
            .child(tf!("{count} running", "{count} 个运行中"));

        let collapsed_summary = (!expanded).then(|| {
            let primary = &tasks[0];
            let elapsed_part = primary
                .elapsed(now)
                .map(|d| format!(" · {}", compact_elapsed_label(d)))
                .unwrap_or_default();
            format!("{} · {}{elapsed_part}", primary.short_id, primary.title)
        });

        let toggle_slug = slug_owned.clone();
        let chevron_slug = slug_owned.clone();
        let dismiss_slug = slug_owned.clone();

        let header = panel_header(IconName::SquareTerminal, theme.ring)
            .child(
                row()
                    .id(SharedString::from(format!(
                        "bg-tasks-toggle-{}-{slug}",
                        surface.index()
                    )))
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .h(px(26.))
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |s, _, w, cx| {
                        s.click(
                            Click::Chat(ChatAction::ToggleBackgroundTasks(toggle_slug.clone())),
                            w,
                            cx,
                        );
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.foreground)
                            .child(t("Background tasks", "后台任务")),
                    )
                    .child(count_badge)
                    .when_some(collapsed_summary, |d, summary| {
                        let tip = summary.clone();
                        d.child(
                            label(
                                SharedString::from(format!(
                                    "bg-tasks-summary-{}-{slug}",
                                    surface.index()
                                )),
                                summary,
                            )
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .font_weight(FontWeight::NORMAL)
                            .text_color(surfaces.sub)
                            .truncate()
                            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)),
                        )
                    }),
            )
            .child(
                row()
                    .flex_shrink_0()
                    .gap_1()
                    .items_center()
                    .child(
                        Button::new(SharedString::from(format!(
                            "bg-tasks-chevron-{}-{slug}",
                            surface.index()
                        )))
                        .ghost()
                        .icon(if expanded {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(26.))
                        .rounded_md()
                        .accessibility_label(if expanded {
                            t("Collapse background tasks", "收起后台任务")
                        } else {
                            t("Expand background tasks", "展开后台任务")
                        })
                        .tooltip(if expanded {
                            t("Collapse background tasks", "收起后台任务")
                        } else {
                            t("Expand background tasks", "展开后台任务")
                        })
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Chat(ChatAction::ToggleBackgroundTasks(
                                    chevron_slug.clone(),
                                )),
                                w,
                                cx,
                            );
                        })),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "bg-tasks-dismiss-{}-{slug}",
                            surface.index()
                        )))
                        .ghost()
                        .icon(IconName::X)
                        .size(px(26.))
                        .rounded_md()
                        .accessibility_label(t("Hide background tasks card", "隐藏后台任务卡片"))
                        .tooltip(t(
                            "Hide background tasks card (reappears when a new task starts)",
                            "隐藏后台任务卡片（新后台任务启动时自动重新显示）",
                        ))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            s.click(
                                Click::Chat(ChatAction::DismissBackgroundTasks(
                                    dismiss_slug.clone(),
                                )),
                                w,
                                cx,
                            );
                        })),
                    ),
            );

        let body = expanded.then(|| {
            let list = col()
                .id(SharedString::from(format!(
                    "bg-tasks-list-{}-{slug}",
                    surface.index()
                )))
                .gap_1()
                .children(tasks.iter().enumerate().map(|(index, item)| {
                    let elapsed_label = item
                        .elapsed(now)
                        .map(compact_elapsed_label)
                        .unwrap_or_else(|| t("Running", "运行中").into());
                    let open_log_path = item
                        .log_path
                        .as_ref()
                        .filter(|p| can_preview_file && p.is_file())
                        .cloned();
                    let stop_slug = slug_owned.clone();
                    let stop_task_id = item.task_id.clone();

                    let mut tip_lines = vec![format!("{} · {}", item.short_id, item.title)];
                    if let Some(detail) = &item.detail {
                        tip_lines.push(detail.clone());
                    }
                    tip_lines.push(tf!("Task ID: {}", "任务 ID：{}", item.task_id));
                    let row_tip = tip_lines.join("\n");

                    col()
                        .id(SharedString::from(format!(
                            "bg-task-row-{}-{slug}-{index}",
                            surface.index()
                        )))
                        .w_full()
                        .min_w_0()
                        .px_1p5()
                        .py_1()
                        .gap_0p5()
                        .rounded(px(8.))
                        .bg(surfaces.over.opacity(0.55))
                        .tooltip(move |w, cx| wrapped_tooltip(row_tip.clone(), w, cx))
                        .child(
                            row()
                                .w_full()
                                .min_w_0()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .px_1p5()
                                        .py(px(1.))
                                        .rounded(px(5.))
                                        .bg(surfaces.tint)
                                        .border_1()
                                        .border_color(surfaces.accent_edge)
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.ring)
                                        .child(item.short_id.clone()),
                                )
                                .when(item.is_daemon, |r| {
                                    r.child(
                                        div()
                                            .flex_shrink_0()
                                            .px_1p5()
                                            .py(px(1.))
                                            .rounded(px(5.))
                                            .bg(surfaces.over)
                                            .border_1()
                                            .border_color(surfaces.line)
                                            .text_size(px(10.5))
                                            .text_color(surfaces.sub)
                                            .child(t("Daemon", "常驻")),
                                    )
                                })
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme.foreground)
                                        .truncate()
                                        .child(item.title.clone()),
                                )
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_xs()
                                        .text_color(surfaces.sub)
                                        .child(elapsed_label),
                                )
                                .when_some(open_log_path, |r, path| {
                                    r.child(
                                        Button::new(SharedString::from(format!(
                                            "bg-task-log-{}-{slug}-{index}",
                                            surface.index()
                                        )))
                                        .ghost()
                                        .xsmall()
                                        .size(px(22.))
                                        .rounded(px(5.))
                                        .cursor_pointer()
                                        .icon(
                                            Icon::new(IconName::FileText)
                                                .with_size(px(12.))
                                                .text_color(surfaces.sub),
                                        )
                                        .tooltip(t(
                                            "View task logs in file panel",
                                            "在右侧文件面板查看任务日志",
                                        ))
                                        .accessibility_label(t(
                                            "View background task logs",
                                            "查看后台任务日志",
                                        ))
                                        .on_click(
                                            cx.listener(move |workspace, _, window, cx| {
                                                workspace.click(
                                                    Click::SideTab(SideTab::Files),
                                                    window,
                                                    cx,
                                                );
                                                if let Some(tree) = &workspace.panels.files {
                                                    let file: Arc<Path> = path.clone().into();
                                                    tree.update(cx, |tree, cx| {
                                                        tree.open_preview(file, None, cx);
                                                    });
                                                }
                                            }),
                                        ),
                                    )
                                })
                                .child(
                                    Button::new(SharedString::from(format!(
                                        "bg-task-stop-{}-{slug}-{index}",
                                        surface.index()
                                    )))
                                    .ghost()
                                    .xsmall()
                                    .px_1p5()
                                    .h(px(22.))
                                    .rounded(px(5.))
                                    .cursor_pointer()
                                    .label(t("Stop", "终止"))
                                    .tooltip(t(
                                        "Prefill command to stop this background task",
                                        "在输入框填入终止此后台任务的指令",
                                    ))
                                    .accessibility_label(t(
                                        "Prefill command to stop background task",
                                        "填入终止后台任务指令",
                                    ))
                                    .on_click(cx.listener(move |workspace, _, window, cx| {
                                        workspace.click(
                                            Click::Chat(ChatAction::PrefillStopBackgroundTask(
                                                stop_slug.clone(),
                                                surface,
                                                stop_task_id.clone(),
                                            )),
                                            window,
                                            cx,
                                        );
                                    })),
                                ),
                        )
                        .when_some(item.detail.as_ref(), |c, detail| {
                            c.child(
                                div()
                                    .w_full()
                                    .min_w_0()
                                    .text_xs()
                                    .text_color(surfaces.mut_fg)
                                    .truncate()
                                    .child(detail.clone()),
                            )
                        })
                }));

            col().w_full().child(
                scroll_edges::VerticalScroll::new(list).max_h(px(BACKGROUND_TASKS_MAX_HEIGHT)),
            )
        });

        Some(
            composer_panel(&surfaces, cx)
                .id(SharedString::from(format!(
                    "bg-tasks-card-{}-{slug}",
                    surface.index()
                )))
                .role(Role::Group)
                .aria_label(t("Background tasks", "后台任务"))
                .flex_shrink_0()
                .child(header)
                .when_some(body, |d, body| d.child(body)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BackgroundTaskStatus, Chat, PendingSteerQuery, Phase, SessionUpdate, ToolCallContent,
        ToolCallId, ToolCallStatus, resolve_antigravity_live_sync_in,
    };
    use agent_client_protocol::v1::schema::{Content, ToolCall, ToolKind};
    use serde_json::{Value, json};
    use std::collections::HashSet;

    #[test]
    fn extracts_background_task_from_acp_tool_and_tracks_lifecycle() {
        let mut chat = Chat {
            core: yi_session::Session::new(Phase::Prompting),
            ..Chat::default()
        };
        let tool_id = ToolCallId::new("cmd-1");
        let output_text = "\
Tool is running as a background task with task id: 88a328d6-ea6c-4593-8ca0-1077352b2065/task-2
Task logs are available at: file:///C:/tmp/task-2.log
Log output:
searching...";
        let call = ToolCall::new(tool_id.clone(), "run_command")
            .kind(ToolKind::Execute)
            .status(ToolCallStatus::Completed)
            .raw_input(json!({
                "CommandLine": "rg -n \"插话未确认\" src/",
                "toolSummary": "Search warning strings",
                "WaitMsBeforeAsync": 5000
            }))
            .content(vec![ToolCallContent::Content(Content::new(output_text))]);
        chat.update(SessionUpdate::ToolCall(call));
        chat.record_background_task_starts();

        let active = chat.active_background_tasks();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].short_id, "task-2");
        assert_eq!(active[0].title, "Search warning strings");
        assert_eq!(
            active[0].detail.as_deref(),
            Some("rg -n \"插话未确认\" src/")
        );

        // Dismissing hides current tasks until a new task starts.
        chat.background_tasks.dismiss_current(&active);
        assert!(chat.visible_background_tasks().is_empty());

        let second_output = "\
Tool is running as a background task with task id: 88a328d6-ea6c-4593-8ca0-1077352b2065/task-5
Task logs are available at: file:///C:/tmp/task-5.log";
        let call2 = ToolCall::new("cmd-2", "Run unit tests")
            .kind(ToolKind::Execute)
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Content(Content::new(second_output))]);
        chat.update(SessionUpdate::ToolCall(call2));
        assert_eq!(chat.visible_background_tasks().len(), 2);

        // Killing task-2 via manage_task immediately removes task-2 from active list.
        let mut kill_tool = ToolCall::new("kill-1", "manage_task")
            .status(ToolCallStatus::Completed)
            .raw_input(json!({
                "Action": "kill",
                "TaskId": "88a328d6-ea6c-4593-8ca0-1077352b2065/task-2"
            }));
        kill_tool.meta =
            Some(serde_json::from_value(json!({ "toolName": "manage_task" })).unwrap());
        chat.update(SessionUpdate::ToolCall(kill_tool));
        chat.tools.get_mut(&ToolCallId::new("kill-1")).unwrap().name = Some("manage_task".into());

        let remaining = chat.active_background_tasks();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].short_id, "task-5");

        // Once the non-daemon turn finishes (Phase::Idle), remaining non-daemon tasks clear.
        chat.core.phase = Phase::Idle;
        assert!(chat.active_background_tasks().is_empty());
    }

    #[test]
    fn transcript_live_sync_confirms_repeated_steers_by_occurrence_and_resolves_tasks() {
        let temp = tempfile::tempdir().unwrap();
        let sid = "88a328d6-ea6c-4593-8ca0-1077352b2065";
        let logs_dir = temp.path().join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript_path = logs_dir.join("transcript.jsonl");

        let lines = [
            json!({
                "step_index": 0,
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>\n[yi-code CLI]\nctx\n[/yi-code CLI]\n\n改\n</USER_REQUEST>"
            }),
            json!({
                "step_index": 2,
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-25T01:53:44Z",
                "content": "Created At: 2026-12-25T09:53:44+08:00\nTool is running as a background task with task id: 88a328d6-ea6c-4593-8ca0-1077352b2065/task-2\nTask Description: rg -n foo src/\nTask logs are available at: file:///C:/tmp/task-2.log"
            }),
            json!({
                "step_index": 5,
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-25T02:05:27Z",
                "content": "Tool is running as a background task with task id: 88a328d6-ea6c-4593-8ca0-1077352b2065/task-147"
            }),
            json!({
                "step_index": 7,
                "type": "SYSTEM_MESSAGE",
                "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-25T02:06:26Z sender=88a328d6-ea6c-4593-8ca0-1077352b2065/task-147 priority=MESSAGE_PRIORITY_HIGH content=Task id \"88a328d6-ea6c-4593-8ca0-1077352b2065/task-147\" finished with result:\nDone\n</SYSTEM_MESSAGE>"
            }),
        ];
        let body = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&transcript_path, body).unwrap();

        let task_ids = HashSet::from([format!("{sid}/task-2"), format!("{sid}/task-147")]);
        // Second "改" (occurrence = 2) has NOT arrived in transcript yet!
        let queries = vec![PendingSteerQuery {
            entry: 4,
            normalized_text: "改".into(),
            occurrence: 2,
        }];
        let first_sync =
            resolve_antigravity_live_sync_in(temp.path(), sid, &task_ids, false, &queries);
        assert!(first_sync.confirmed_steers.is_empty());
        assert_eq!(
            first_sync.tasks[&format!("{sid}/task-2")].status,
            BackgroundTaskStatus::Running
        );
        assert_eq!(
            first_sync.tasks[&format!("{sid}/task-147")].status,
            BackgroundTaskStatus::Completed
        );

        // Append the second "改" USER_INPUT and a force-cancel system message.
        let extra = [
            json!({
                "step_index": 10,
                "type": "USER_INPUT",
                "content": "<USER_REQUEST>\n改\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\ntime\n</ADDITIONAL_METADATA>"
            }),
            json!({
                "step_index": 12,
                "type": "SYSTEM_MESSAGE",
                "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-25T02:30:57Z sender=system priority=MESSAGE_PRIORITY_LOW content=[Notice] All your subagents and background tasks have been stopped due to user force cancellation.\n</SYSTEM_MESSAGE>"
            }),
        ];
        let appended = format!(
            "\n{}",
            extra
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        );
        use std::io::Write as _;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript_path)
            .unwrap()
            .write_all(appended.as_bytes())
            .unwrap();

        let second_sync =
            resolve_antigravity_live_sync_in(temp.path(), sid, &task_ids, false, &queries);
        assert_eq!(second_sync.confirmed_steers, vec![4]);
        assert_eq!(
            second_sync.tasks[&format!("{sid}/task-2")].status,
            BackgroundTaskStatus::Cancelled
        );
    }

    #[test]
    fn ignores_echoed_background_markers_in_command_output_and_other_sessions() {
        let mut chat = Chat {
            core: yi_session::Session::new(Phase::Prompting),
            cache_session: Some(agent_client_protocol::v1::schema::SessionId::new(
                "d68fe779-ce4c-4cfa-977c-e7e91046484d",
            )),
            ..Chat::default()
        };

        // 1. Regular completed command output that prints another session's transcript lines.
        let echoed = "\
Command exited with code 0.

Command output:
241 [12/27/2026 10:32:07] GENERIC (RUNNING) :: Created At: 2026-12-27T18:32:07+08:00 Tool is running as a background task with task id: 6499b479-07a4-4893-b423-b5be220b22b2/task-241 Task Description: Stage 2
Tool is running as a background task with task id: b923b047-f4ce-4665-8d61-eb26960af126/task-24";
        let cmd = ToolCall::new("cmd-echo", "run_command")
            .kind(ToolKind::Execute)
            .status(ToolCallStatus::Completed)
            .raw_input(json!({
                "CommandLine": "Get-Content transcript.jsonl",
                "toolSummary": "Inspect steps 236-256 of transcript"
            }))
            .content(vec![ToolCallContent::Content(Content::new(echoed))]);
        chat.update(SessionUpdate::ToolCall(cmd));

        // 2. Raw marker whose session prefix belongs to a different conversation.
        let foreign = "\
Tool is running as a background task with task id: 6499b479-07a4-4893-b423-b5be220b22b2/task-241
Task Description: Stage 2";
        let foreign_cmd = ToolCall::new("cmd-foreign", "run_command")
            .kind(ToolKind::Execute)
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Content(Content::new(foreign))]);
        chat.update(SessionUpdate::ToolCall(foreign_cmd));

        // 3. read_file output containing a marker line should also be ignored.
        let read_tool = ToolCall::new("read-1", "read_file")
            .kind(ToolKind::Read)
            .status(ToolCallStatus::Completed)
            .content(vec![ToolCallContent::Content(Content::new(
                "Showing lines 1-2 of 2\nTool is running as a background task with task id: d68fe779-ce4c-4cfa-977c-e7e91046484d/task-9",
            ))]);
        chat.update(SessionUpdate::ToolCall(read_tool));
        chat.record_background_task_starts();

        assert!(chat.active_background_tasks().is_empty());
    }

    #[test]
    fn discovers_run_workflow_background_tasks_from_transcript_even_without_acp_output() {
        let temp = tempfile::tempdir().unwrap();
        let sid = "6499b479-07a4-4893-b423-b5be220b22b2";
        let logs_dir = temp.path().join(sid).join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let transcript_path = logs_dir.join("transcript.jsonl");

        let lines = [
            json!({
                "step_index": 238,
                "type": "PLANNER_RESPONSE",
                "status": "DONE",
                "tool_calls": [
                    {"name": "update_steps", "args": {}},
                    {"name": "write_file", "args": {}},
                    {
                        "name": "run_workflow",
                        "args": {
                            "Description": "\"Stage 2: Internationalize core UI & settings\"",
                            "ScriptPath": "\"C:\\\\tmp\\\\stage2.py\""
                        }
                    }
                ]
            }),
            json!({
                "step_index": 241,
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-27T10:32:07Z",
                "content": "Created At: 2026-12-27T18:32:07+08:00\nTool is running as a background task with task id: 6499b479-07a4-4893-b423-b5be220b22b2/task-241\nTask Description: Stage 2: Internationalize core UI & settings\nTask logs are available at: file:///C:/tmp/task-241.log"
            }),
            json!({
                "step_index": 246,
                "type": "GENERIC",
                "status": "RUNNING",
                "created_at": "2026-12-27T10:32:37Z",
                "content": "Created At: 2026-12-27T18:32:37+08:00\nTool is running as a background task with task id: 6499b479-07a4-4893-b423-b5be220b22b2/task-246\nTask Description: Stage 3"
            }),
            json!({
                "step_index": 249,
                "type": "SYSTEM_MESSAGE",
                "content": "<SYSTEM_MESSAGE>\n[Message] timestamp=2026-12-27T10:39:47Z sender=6499b479-07a4-4893-b423-b5be220b22b2/task-246 priority=MESSAGE_PRIORITY_HIGH content=Task id \"6499b479-07a4-4893-b423-b5be220b22b2/task-246\" finished with result:\nDone\n</SYSTEM_MESSAGE>"
            }),
        ];
        let body = lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&transcript_path, body).unwrap();

        let mut chat = Chat {
            core: yi_session::Session::new(Phase::Prompting),
            cache_session: Some(agent_client_protocol::v1::schema::SessionId::new(sid)),
            ..Chat::default()
        };
        // Antigravity ACP emits `run_workflow` with `status: InProgress` and empty output/content.
        let wf = ToolCall::new("wf-1", "Run run_workflow")
            .kind(ToolKind::Other)
            .status(ToolCallStatus::InProgress)
            .raw_input(json!({
                "Description": "Stage 2: Internationalize core UI & settings",
                "ScriptPath": "C:\\tmp\\stage2.py"
            }));
        chat.update(SessionUpdate::ToolCall(wf));
        assert!(
            chat.tools
                .get(&ToolCallId::new("wf-1"))
                .unwrap()
                .is_antigravity_background_task_related()
        );
        assert!(chat.should_discover_antigravity_background_tasks());

        let sync = resolve_antigravity_live_sync_in(temp.path(), sid, &HashSet::new(), true, &[]);
        chat.background_tasks.transcript_states = sync.tasks;

        let active = chat.active_background_tasks();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].short_id, "task-241");
        assert_eq!(
            active[0].title,
            "Stage 2: Internationalize core UI & settings"
        );
        assert!(active[0].log_path.is_some());

        // Cancelling the turn marks transcript-discovered tasks cancelled too.
        chat.mark_running_background_tasks_cancelled();
        assert!(chat.active_background_tasks().is_empty());
    }
}
