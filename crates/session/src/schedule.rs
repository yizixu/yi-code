use crate::agent::Agent;
use crate::i18n::{is_zh, t};
use anyhow::{Context, Result, anyhow, bail, ensure};
use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeSet, VecDeque},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod dispatch;
mod runtime;
pub use dispatch::{Action, Catalog, Delivery, PendingRun, Preparation, SessionInfo};
pub use runtime::{Resources, Runtime, ScheduleHost, drive};

const FILE_NAME: &str = "schedules.json";
pub const MAX_NAME_CHARS: usize = 80;
pub const MAX_PROMPT_BYTES: usize = 1024 * 1024;
pub const MAX_RUN_HISTORY: usize = 30;
pub const MIN_INTERVAL_MINUTES: u32 = 1;
pub const MAX_INTERVAL_MINUTES: u32 = 10_080; // 7 days

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTrigger {
    Once {
        /// RFC3339 timestamp with timezone offset
        at: String,
    },
    Interval {
        every_minutes: u32,
    },
    Daily {
        hour: u8,
        minute: u8,
    },
    Weekly {
        /// ISO weekdays: 1 = Mon .. 7 = Sun
        days: Vec<u8>,
        hour: u8,
        minute: u8,
    },
    Cron {
        /// Standard 5-field cron: "min hour dom month dow"
        expression: String,
    },
}

impl ScheduleTrigger {
    pub fn normalize(self) -> Result<Self> {
        match self {
            Self::Once { at } => {
                let dt = parse_local_datetime(&at)?;
                Ok(Self::Once {
                    at: dt.to_rfc3339(),
                })
            }
            Self::Interval { every_minutes } => {
                ensure!(
                    (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(&every_minutes),
                    "{}",
                    crate::tf!(
                        "Interval minutes must be between {MIN_INTERVAL_MINUTES} and {MAX_INTERVAL_MINUTES}",
                        "间隔分钟数需在 {MIN_INTERVAL_MINUTES} 至 {MAX_INTERVAL_MINUTES} 之间"
                    )
                );
                Ok(Self::Interval { every_minutes })
            }
            Self::Daily { hour, minute } => {
                ensure!(
                    hour <= 23 && minute <= 59,
                    "{}",
                    t(
                        "Time must be between 00:00 and 23:59",
                        "时间需在 00:00 至 23:59 之间"
                    )
                );
                Ok(Self::Daily { hour, minute })
            }
            Self::Weekly { days, hour, minute } => {
                ensure!(
                    hour <= 23 && minute <= 59,
                    "{}",
                    t(
                        "Time must be between 00:00 and 23:59",
                        "时间需在 00:00 至 23:59 之间"
                    )
                );
                let mut set = BTreeSet::new();
                for d in days {
                    ensure!(
                        (1..=7).contains(&d),
                        "{}",
                        t(
                            "Weekday must be between 1 (Mon) and 7 (Sun)",
                            "星期几需在 1（周一）至 7（周日）之间"
                        )
                    );
                    set.insert(d);
                }
                ensure!(
                    !set.is_empty(),
                    "{}",
                    t("Please select at least one weekday", "请至少选择一个星期")
                );
                Ok(Self::Weekly {
                    days: set.into_iter().collect(),
                    hour,
                    minute,
                })
            }
            Self::Cron { expression } => {
                let trimmed = expression.split_whitespace().collect::<Vec<_>>().join(" ");
                CronExpr::parse(&trimmed)?;
                Ok(Self::Cron {
                    expression: trimmed,
                })
            }
        }
    }

    pub fn next_after(&self, from: DateTime<Local>) -> Result<Option<DateTime<Local>>> {
        match self {
            Self::Once { at } => {
                let dt = parse_local_datetime(at)?;
                Ok((dt > from).then_some(dt))
            }
            Self::Interval { every_minutes } => {
                ensure!(
                    (MIN_INTERVAL_MINUTES..=MAX_INTERVAL_MINUTES).contains(every_minutes),
                    "{}",
                    t("Invalid interval minutes", "间隔分钟数无效")
                );
                Ok(Some(from + Duration::minutes(i64::from(*every_minutes))))
            }
            Self::Daily { hour, minute } => {
                ensure!(
                    *hour <= 23 && *minute <= 59,
                    "{}",
                    t("Invalid time", "时间无效")
                );
                let today = from.date_naive();
                for offset in 0..=2 {
                    if let Some(date) = today.checked_add_days(chrono::Days::new(offset))
                        && let Some(candidate) = local_datetime(date, *hour, *minute)
                        && candidate > from
                    {
                        return Ok(Some(candidate));
                    }
                }
                Ok(None)
            }
            Self::Weekly { days, hour, minute } => {
                ensure!(
                    *hour <= 23 && *minute <= 59,
                    "{}",
                    t("Invalid time", "时间无效")
                );
                ensure!(
                    !days.is_empty(),
                    "{}",
                    t("No weekdays selected", "未选择星期")
                );
                let today = from.date_naive();
                for offset in 0..=8 {
                    if let Some(date) = today.checked_add_days(chrono::Days::new(offset)) {
                        let iso = date.weekday().number_from_monday() as u8;
                        if days.contains(&iso)
                            && let Some(candidate) = local_datetime(date, *hour, *minute)
                            && candidate > from
                        {
                            return Ok(Some(candidate));
                        }
                    }
                }
                Ok(None)
            }
            Self::Cron { expression } => {
                let expr = CronExpr::parse(expression)?;
                Ok(expr.next_after(from))
            }
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Once { at } => match parse_local_datetime(at) {
                Ok(dt) => {
                    let formatted = dt.format("%Y-%m-%d %H:%M");
                    crate::tf!("Once · {formatted}", "一次性 · {formatted}")
                }
                Err(_) => crate::tf!("Once · {at}", "一次性 · {at}"),
            },
            Self::Interval { every_minutes } => {
                if *every_minutes >= 60 && *every_minutes % 60 == 0 {
                    let hours = every_minutes / 60;
                    if hours >= 24 && hours % 24 == 0 {
                        let days = hours / 24;
                        if is_zh() {
                            format!("每 {days} 天")
                        } else if days == 1 {
                            "Every day".to_owned()
                        } else {
                            format!("Every {days} days")
                        }
                    } else if is_zh() {
                        format!("每 {hours} 小时")
                    } else if hours == 1 {
                        "Every hour".to_owned()
                    } else {
                        format!("Every {hours} hours")
                    }
                } else if is_zh() {
                    format!("每 {every_minutes} 分钟")
                } else if *every_minutes == 1 {
                    "Every minute".to_owned()
                } else {
                    format!("Every {every_minutes} minutes")
                }
            }
            Self::Daily { hour, minute } => {
                crate::tf!("Daily {:02}:{:02}", "每天 {:02}:{:02}", hour, minute)
            }
            Self::Weekly { days, hour, minute } => {
                let label = format_weekdays(days);
                if is_zh() {
                    format!("每{label} {:02}:{:02}", hour, minute)
                } else {
                    format!("{label} {:02}:{:02}", hour, minute)
                }
            }
            Self::Cron { expression } => format!("Cron · {expression}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScheduleTarget {
    Agent {
        workspace_id: String,
        agent: Agent,
        #[serde(default)]
        reuse_session: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    Bot {
        workspace_id: String,
        bot_id: Uuid,
        #[serde(default)]
        reuse_session: bool,
    },
    Session {
        session_id: String,
    },
    Group {
        group_id: Uuid,
    },
}

impl ScheduleTarget {
    pub fn allows_empty_prompt(&self) -> bool {
        matches!(self, Self::Bot { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    Scheduled,
    Manual,
}

impl RunSource {
    pub fn label(self) -> &'static str {
        match self {
            Self::Scheduled => t("Scheduled", "定时触发"),
            Self::Manual => t("Manual", "手动触发"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Launched,
    Skipped,
    Failed,
}

impl RunStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Launched => t("Triggered", "已触发"),
            Self::Skipped => t("Skipped", "已跳过"),
            Self::Failed => t("Failed", "失败"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleRun {
    pub id: Uuid,
    pub started_at: String,
    pub source: RunSource,
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(default)]
    pub detail: String,
}

pub struct Completion {
    pub task_id: Uuid,
    pub name: String,
    pub run: ScheduleRun,
}

impl Completion {
    pub fn title(&self) -> String {
        crate::tf!("Schedule · {}", "定时任务 · {}", self.name)
    }

    pub fn message(&self) -> String {
        crate::tf!("{}: {}", "{}：{}", self.run.source.label(), self.run.detail)
    }

    pub fn failed(&self) -> bool {
        self.run.status == RunStatus::Failed
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub id: Uuid,
    /// 跨机派单标记在创建时确定，编辑任务或重启后仍沿用原权限边界。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delegated: bool,
    pub name: String,
    pub enabled: bool,
    pub trigger: ScheduleTrigger,
    pub target: ScheduleTarget,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub catch_up: bool,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session_id: Option<String>,
    #[serde(default)]
    pub runs: Vec<ScheduleRun>,
}

impl ScheduledTask {
    pub fn last_run(&self) -> Option<&ScheduleRun> {
        self.runs.first()
    }

    pub fn last_failed(&self) -> bool {
        self.last_run()
            .is_some_and(|run| run.status == RunStatus::Failed)
    }

    pub fn recompute_next(&mut self, now: DateTime<Local>) -> Result<()> {
        if !self.enabled {
            self.next_run_at = None;
            return Ok(());
        }
        let next = self.trigger.next_after(now)?;
        self.next_run_at = next.map(|dt| dt.to_rfc3339());
        ensure!(
            self.next_run_at.is_some(),
            "{}",
            t(
                "No upcoming run time for this schedule",
                "该计划没有可用的下次执行时间"
            )
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ScheduleDraft {
    pub id: Option<Uuid>,
    pub delegated: bool,
    pub name: String,
    pub enabled: bool,
    pub trigger: ScheduleTrigger,
    pub target: ScheduleTarget,
    pub prompt: String,
    pub catch_up: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct ScheduleFile {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    tasks: Vec<ScheduledTask>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    pending: VecDeque<PendingRun>,
}

impl ScheduleFile {
    fn next_due(&self) -> Option<DateTime<Local>> {
        self.tasks
            .iter()
            .filter_map(|task| task.next_run_at.as_deref())
            .filter_map(|at| parse_local_datetime(at).ok())
            .min()
    }
}

pub struct ScheduleStore {
    dir: PathBuf,
    file: ScheduleFile,
    load_error: Option<String>,
    first_poll: Option<DateTime<Local>>,
    unwritten_run: Option<ScheduleRun>,
    next_due: Option<DateTime<Local>>,
}

impl ScheduleStore {
    pub fn file_path(dir: &Path) -> PathBuf {
        dir.join(FILE_NAME)
    }

    pub fn load(dir: &Path) -> Self {
        let path = Self::file_path(dir);
        let loaded = match path.try_exists() {
            Ok(true) => crate::storage::read_json(&path),
            Ok(false) => Ok(ScheduleFile::default()),
            Err(err) => Err(err.into()),
        };
        let (file, load_error) = match loaded {
            Ok(file) => (file, None),
            Err(err) => (
                ScheduleFile::default(),
                Some(crate::tf!(
                    "Failed to read schedule file {}: {err:#}",
                    "读取定时任务文件失败：{}：{err:#}",
                    path.display()
                )),
            ),
        };
        Self {
            dir: dir.to_owned(),
            next_due: file.next_due(),
            file,
            load_error,
            first_poll: None,
            unwritten_run: None,
        }
    }

    pub fn ensure_loaded(&self) -> Result<()> {
        if let Some(error) = &self.load_error {
            bail!("{error}");
        }
        Ok(())
    }

    fn save(&self, file: &ScheduleFile) -> Result<()> {
        self.ensure_loaded()?;
        std::fs::create_dir_all(&self.dir).with_context(|| {
            crate::tf!(
                "Failed to create data directory: {}",
                "创建数据目录失败：{}",
                self.dir.display()
            )
        })?;
        crate::storage::save_json(&self.dir, FILE_NAME, file)
            .context(t("Failed to save schedule file", "保存定时任务文件失败"))
    }

    fn commit(&mut self, mut next: ScheduleFile) -> Result<()> {
        next.version = 1;
        self.save(&next)?;
        self.next_due = next.next_due();
        self.file = next;
        Ok(())
    }

    pub fn tasks(&self) -> &[ScheduledTask] {
        &self.file.tasks
    }

    pub fn get(&self, id: Uuid) -> Option<&ScheduledTask> {
        self.tasks().iter().find(|t| t.id == id)
    }

    pub fn has_recent_failure(&self) -> bool {
        self.tasks().iter().any(ScheduledTask::last_failed)
    }

    pub fn upsert(&mut self, draft: ScheduleDraft, now: DateTime<Local>) -> Result<ScheduledTask> {
        let name = draft.name.trim().to_owned();
        ensure!(
            !name.is_empty(),
            "{}",
            t("Task name cannot be empty", "任务名称不能为空")
        );
        ensure!(
            name.chars().count() <= MAX_NAME_CHARS,
            "{}",
            crate::tf!(
                "Task name cannot exceed {MAX_NAME_CHARS} characters",
                "任务名称不能超过 {MAX_NAME_CHARS} 个字符"
            )
        );
        let prompt = draft.prompt.trim().to_owned();
        ensure!(
            prompt.len() <= MAX_PROMPT_BYTES,
            "{}",
            t("Prompt cannot exceed 1 MiB", "提示词不能超过 1 MiB")
        );
        if !draft.target.allows_empty_prompt() {
            ensure!(
                !prompt.is_empty(),
                "{}",
                t("Please enter a task prompt", "请填写任务提示词")
            );
        }
        let trigger = draft.trigger.normalize()?;
        if draft.enabled && matches!(trigger, ScheduleTrigger::Once { .. }) {
            ensure!(
                trigger.next_after(now)?.is_some(),
                "{}",
                t(
                    "A one-time schedule must be set to a future time",
                    "一次性定时任务的触发时间必须晚于当前时间"
                )
            );
        }

        let now_str = now.to_rfc3339();
        let mut next = self.file.clone();
        let saved = if let Some(id) = draft.id {
            let existing = next
                .tasks
                .iter_mut()
                .find(|t| t.id == id)
                .with_context(|| crate::tf!("Schedule {id} not found", "找不到定时任务 {id}"))?;
            let target_changed = existing.target != draft.target;
            existing.name = name;
            existing.enabled = draft.enabled;
            existing.trigger = trigger;
            existing.target = draft.target;
            existing.prompt = prompt;
            existing.catch_up = draft.catch_up;
            existing.updated_at = now_str;
            if target_changed {
                existing.last_session_id = None;
            }
            existing.recompute_next(now)?;
            existing.clone()
        } else {
            let mut task = ScheduledTask {
                id: Uuid::new_v4(),
                delegated: draft.delegated,
                name,
                enabled: draft.enabled,
                trigger,
                target: draft.target,
                prompt,
                catch_up: draft.catch_up,
                created_at: now_str.clone(),
                updated_at: now_str,
                next_run_at: None,
                last_run_at: None,
                last_session_id: None,
                runs: Vec::new(),
            };
            task.recompute_next(now)?;
            next.tasks.insert(0, task.clone());
            task
        };
        self.commit(next)?;
        Ok(saved)
    }

    pub fn set_enabled(
        &mut self,
        id: Uuid,
        enabled: bool,
        now: DateTime<Local>,
    ) -> Result<ScheduledTask> {
        let mut next = self.file.clone();
        let task = next
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .with_context(|| crate::tf!("Schedule {id} not found", "找不到定时任务 {id}"))?;
        if enabled && matches!(task.trigger, ScheduleTrigger::Once { .. }) {
            ensure!(
                task.trigger.next_after(now)?.is_some(),
                "{}",
                t(
                    "This one-time schedule has already passed; edit it to a new time before enabling",
                    "该一次性定时任务的触发时间已过，请编辑新的时间后再启用"
                )
            );
        }
        task.enabled = enabled;
        task.updated_at = now.to_rfc3339();
        task.recompute_next(now)?;
        let saved = task.clone();
        self.commit(next)?;
        Ok(saved)
    }

    pub fn delete(&mut self, id: Uuid) -> Result<ScheduledTask> {
        let index = self
            .tasks()
            .iter()
            .position(|t| t.id == id)
            .with_context(|| crate::tf!("Schedule {id} not found", "找不到定时任务 {id}"))?;
        let mut next = self.file.clone();
        let removed = next.tasks.remove(index);
        let removed_current = self.pending().is_some_and(|run| run.task_id == id);
        next.pending.retain(|run| run.task_id != id);
        self.commit(next)?;
        if removed_current {
            self.unwritten_run = None;
        }
        Ok(removed)
    }

    pub fn enqueue_manual(&mut self, id: Uuid, now: DateTime<Local>) -> Result<Uuid> {
        let task = self
            .get(id)
            .with_context(|| crate::tf!("Schedule {id} not found", "找不到定时任务 {id}"))?;
        let run = PendingRun::new(task, RunSource::Manual, now);
        let id = run.id;
        let mut next = self.file.clone();
        next.pending.push_back(run);
        self.commit(next)?;
        Ok(id)
    }

    pub fn pending(&self) -> Option<&PendingRun> {
        self.file.pending.front()
    }

    pub fn is_pending(&self, id: Uuid) -> bool {
        self.file.pending.iter().any(|run| run.id == id)
    }

    /// 宿主在计划变更后重置计时器，长时间等待时定期校正系统时钟。
    pub fn wake_after(&self, now: DateTime<Local>) -> Option<std::time::Duration> {
        if self.pending().is_some() {
            return Some(std::time::Duration::from_secs(1));
        }
        self.next_due.map(|due| {
            (due - now)
                .to_std()
                .unwrap_or_default()
                .min(std::time::Duration::from_secs(60))
        })
    }

    /// 和下次触发时间一起提交待执行项。首次轮询只补跑允许补跑的任务。
    pub fn poll(&mut self, now: DateTime<Local>) -> Result<Vec<Uuid>> {
        // 写入失败后重试时，仍以第一次轮询为界判断哪些任务属于补跑。
        self.ensure_loaded()?;
        let startup = self.first_poll.is_none();
        let first_poll = *self.first_poll.get_or_insert(now);
        if !startup && self.next_due.is_none_or(|at| at > now) {
            return Ok(Vec::new());
        }
        let mut next = None;
        let mut due_ids = Vec::new();
        for (index, task) in self.tasks().iter().enumerate() {
            if !task.enabled && task.next_run_at.is_none() {
                continue;
            }
            let due = task
                .next_run_at
                .as_deref()
                .and_then(|s| parse_local_datetime(s).ok());
            if task.enabled && due.is_some_and(|at| at > now) {
                continue;
            }
            // 只有需要更新时才复制任务列表。
            let file = next.get_or_insert_with(|| self.file.clone());
            let task = &mut file.tasks[index];
            if !task.enabled {
                task.next_run_at = None;
                continue;
            }
            if due.is_some_and(|at| at > first_poll || task.catch_up) {
                due_ids.push(task.id);
                file.pending
                    .push_back(PendingRun::new(task, RunSource::Scheduled, now));
            }
            advance_after_fire(task, now);
        }
        if let Some(file) = next {
            self.commit(file)?;
        }
        Ok(due_ids)
    }

    /// 先成功保存执行记录，再允许清除消息队列中的分发回执。
    pub fn reconcile(&self, queues: &mut crate::MessageQueues) -> Result<()> {
        self.ensure_loaded()?;
        queues.retain_scheduled(|id| self.is_pending(id))
    }

    pub fn complete(&mut self, run_id: Uuid, outcome: Result<Delivery>) -> Result<Completion> {
        let pending = self
            .pending()
            .context(t("No pending scheduled task", "没有待执行的定时任务"))?;
        ensure!(
            pending.id == run_id,
            "{}",
            t(
                "Scheduled task execution order mismatch",
                "定时任务执行顺序不匹配"
            )
        );
        // 分发已经发生。保留结果和队首，写入成功后一起提交执行记录。
        ensure!(
            self.unwritten_run.is_none(),
            "{}",
            t(
                "Scheduled task already has an unsaved run result",
                "定时任务已有待保存的执行结果"
            )
        );
        self.unwritten_run = Some(pending.finish(outcome));
        self.retry_completion()?.context(t(
            "Missing scheduled task run result",
            "缺少定时任务执行结果",
        ))
    }

    fn retry_completion(&mut self) -> Result<Option<Completion>> {
        let Some(run) = &self.unwritten_run else {
            return Ok(None);
        };
        let mut next = self.file.clone();
        let pending = next
            .pending
            .pop_front()
            .context(t("No pending scheduled task", "没有待执行的定时任务"))?;
        let task_id = pending.task_id;
        let task = next
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .with_context(|| {
                crate::tf!("Schedule {task_id} not found", "找不到定时任务 {task_id}")
            })?;
        task.last_run_at = Some(run.started_at.clone());
        if task.target == pending.target
            && matches!(
                task.target,
                ScheduleTarget::Agent { .. } | ScheduleTarget::Bot { .. }
            )
            && let Some(slug) = &run.session_id
        {
            task.last_session_id = Some(slug.clone());
        }
        task.runs.insert(0, run.clone());
        task.runs.truncate(MAX_RUN_HISTORY);
        self.commit(next).context(t(
            "Failed to write run record; will retry automatically",
            "执行记录写入失败，将自动补写",
        ))?;
        Ok(self.unwritten_run.take().map(|run| Completion {
            task_id,
            name: pending.name,
            run,
        }))
    }
}

fn advance_after_fire(task: &mut ScheduledTask, now: DateTime<Local>) {
    match task.trigger.next_after(now) {
        Ok(Some(next)) => {
            task.next_run_at = Some(next.to_rfc3339());
        }
        Ok(None) | Err(_) => {
            task.next_run_at = None;
            task.enabled = false;
        }
    }
}

/// Parse RFC3339 or local formats like `YYYY-MM-DD HH:MM`, `YYYY-MM-DDTHH:MM`, `YYYY-MM-DD HH:MM:SS`.
pub fn parse_local_datetime(raw: &str) -> Result<DateTime<Local>> {
    let trimmed = raw.trim();
    ensure!(
        !trimmed.is_empty(),
        "{}",
        t("Please enter a trigger time", "请输入触发时间")
    );
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Ok(dt.with_timezone(&Local));
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M",
        "%Y/%m/%d %H:%M:%S",
        "%Y/%m/%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Local.from_local_datetime(&naive).earliest().ok_or_else(|| {
                anyhow!(
                    "{}",
                    crate::tf!(
                        "Unable to parse local time: {trimmed}",
                        "无法解析本地时间：{trimmed}"
                    )
                )
            });
        }
    }
    bail!(
        "{}",
        t(
            "Invalid time format; use YYYY-MM-DD HH:MM or RFC3339",
            "时间格式无效，请使用 YYYY-MM-DD HH:MM 或 RFC3339 格式"
        )
    )
}

/// Parse `HH:MM` (24-hour).
pub fn parse_hhmm(raw: &str) -> Result<(u8, u8)> {
    let trimmed = raw.trim();
    let (h, m) = trimmed.split_once(':').with_context(|| {
        crate::tf!(
            "Invalid time format '{trimmed}'; use HH:MM (e.g. 09:30)",
            "时间格式无效「{trimmed}」，请使用 HH:MM（如 09:30）"
        )
    })?;
    let hour: u8 = h
        .trim()
        .parse()
        .with_context(|| crate::tf!("Invalid hour: '{h}'", "小时无效：「{h}」"))?;
    let minute: u8 = m
        .trim()
        .parse()
        .with_context(|| crate::tf!("Invalid minute: '{m}'", "分钟无效：「{m}」"))?;
    ensure!(
        hour <= 23 && minute <= 59,
        "{}",
        t(
            "Time must be between 00:00 and 23:59",
            "时间需在 00:00 至 23:59 之间"
        )
    );
    Ok((hour, minute))
}

/// Parse comma-separated weekdays (`1..=7`, `mon..sun`, `周一..周日`).
pub fn parse_weekdays(raw: &str) -> Result<Vec<u8>> {
    let mut set = BTreeSet::new();
    for token in raw.split([',', '，', '、', ' ']) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let day = match token.to_ascii_lowercase().as_str() {
            "1" | "mon" | "monday" | "周一" | "星期一" | "一" => 1,
            "2" | "tue" | "tues" | "tuesday" | "周二" | "星期二" | "二" => 2,
            "3" | "wed" | "wednesday" | "周三" | "星期三" | "三" => 3,
            "4" | "thu" | "thur" | "thurs" | "thursday" | "周四" | "星期四" | "四" => 4,
            "5" | "fri" | "friday" | "周五" | "星期五" | "五" => 5,
            "6" | "sat" | "saturday" | "周六" | "星期六" | "六" => 6,
            "7" | "0" | "sun" | "sunday" | "周日" | "周天" | "星期日" | "星期天" | "日" => {
                7
            }
            _ => bail!(
                "{}",
                crate::tf!(
                    "Unrecognized weekday '{token}'; use 1-7 or Mon-Sun",
                    "无法识别的星期：「{token}」，请使用 1-7 或 周一至周日"
                )
            ),
        };
        set.insert(day);
    }
    ensure!(
        !set.is_empty(),
        "{}",
        t("Please select at least one weekday", "请至少选择一个星期")
    );
    Ok(set.into_iter().collect())
}

pub fn format_weekdays(days: &[u8]) -> String {
    let mut sorted: Vec<u8> = days.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    if sorted == [1, 2, 3, 4, 5] {
        return t("Weekdays", "工作日").into();
    }
    if sorted == [6, 7] {
        return t("Weekends", "周末").into();
    }
    if sorted == [1, 2, 3, 4, 5, 6, 7] {
        return t("Daily", "天").into();
    }
    if is_zh() {
        let names = sorted
            .iter()
            .filter_map(|d| match d {
                1 => Some("一"),
                2 => Some("二"),
                3 => Some("三"),
                4 => Some("四"),
                5 => Some("五"),
                6 => Some("六"),
                7 => Some("日"),
                _ => None,
            })
            .collect::<Vec<_>>();
        format!("周{}", names.join("、"))
    } else {
        let names = sorted
            .iter()
            .filter_map(|d| match d {
                1 => Some("Mon"),
                2 => Some("Tue"),
                3 => Some("Wed"),
                4 => Some("Thu"),
                5 => Some("Fri"),
                6 => Some("Sat"),
                7 => Some("Sun"),
                _ => None,
            })
            .collect::<Vec<_>>();
        names.join(", ")
    }
}

pub fn format_local_display(rfc3339: &str) -> String {
    match parse_local_datetime(rfc3339) {
        Ok(dt) => dt.format("%Y-%m-%d %H:%M").to_string(),
        Err(_) => rfc3339.to_owned(),
    }
}

pub fn format_relative_next(next_rfc3339: &str, now: DateTime<Local>) -> String {
    let Ok(dt) = parse_local_datetime(next_rfc3339) else {
        return next_rfc3339.to_owned();
    };
    let diff = dt.signed_duration_since(now);
    let secs = diff.num_seconds();
    if secs <= 0 {
        return t("Due now", "即将执行").into();
    }
    if secs < 60 {
        return crate::tf!("in {secs}s", "{secs} 秒后");
    }
    let mins = (secs + 30) / 60;
    if mins < 60 {
        return crate::tf!("in {mins}m", "{mins} 分钟后");
    }
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours < 24 {
        if rem_mins == 0 {
            return crate::tf!("in {hours}h", "{hours} 小时后");
        }
        return crate::tf!("in {hours}h {rem_mins}m", "{hours} 小时 {rem_mins} 分钟后");
    }
    let today = now.date_naive();
    let date = dt.date_naive();
    if Some(date) == today.succ_opt() {
        let time = dt.format("%H:%M");
        return crate::tf!("Tomorrow {time}", "明天 {time}");
    }
    let days = (date - today).num_days();
    if days <= 7 {
        let time = dt.format("%H:%M");
        return crate::tf!("in {days}d {time}", "{days} 天后 {time}");
    }
    dt.format("%Y-%m-%d %H:%M").to_string()
}

fn local_datetime(date: NaiveDate, hour: u8, minute: u8) -> Option<DateTime<Local>> {
    let naive = date.and_hms_opt(u32::from(hour), u32::from(minute), 0)?;
    Local.from_local_datetime(&naive).earliest()
}

/// Standard 5-field cron expression: `minute hour day-of-month month day-of-week`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CronExpr {
    minutes: u64,
    hours: u32,
    dom: u32,
    dom_wildcard: bool,
    months: u16,
    dow: u8,
    dow_wildcard: bool,
}

impl CronExpr {
    pub fn parse(input: &str) -> Result<Self> {
        let fields: Vec<&str> = input.split_whitespace().collect();
        ensure!(
            fields.len() == 5,
            "{}",
            t(
                "Cron expression requires 5 fields (min hour dom month dow), e.g. '0 9 * * 1-5'",
                "Cron 表达式需要 5 个字段（分 时 日 月 周），例如「0 9 * * 1-5」"
            )
        );
        let (minutes, _) = parse_cron_field(fields[0], 0, 59, false, t("minute", "分钟"))?;
        let (hours, _) = parse_cron_field(fields[1], 0, 23, false, t("hour", "小时"))?;
        let (dom, dom_wildcard) =
            parse_cron_field(fields[2], 1, 31, false, t("day-of-month", "日期"))?;
        let (months, _) = parse_cron_field(fields[3], 1, 12, false, t("month", "月份"))?;
        let (dow, dow_wildcard) =
            parse_cron_field(fields[4], 0, 7, true, t("day-of-week", "星期"))?;

        Ok(Self {
            minutes,
            hours: hours as u32,
            dom: dom as u32,
            dom_wildcard,
            months: months as u16,
            dow: dow as u8,
            dow_wildcard,
        })
    }

    fn matches_day(&self, date: NaiveDate) -> bool {
        let d_bit = 1u32 << date.day();
        let dom_ok = (self.dom & d_bit) != 0;
        let w_bit = 1u8 << date.weekday().num_days_from_sunday();
        let dow_ok = (self.dow & w_bit) != 0;
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (false, true) => dom_ok,
            (true, false) => dow_ok,
            (false, false) => dom_ok || dow_ok,
        }
    }

    pub fn next_after(&self, from: DateTime<Local>) -> Option<DateTime<Local>> {
        let start = (from + Duration::minutes(1))
            .with_second(0)?
            .with_nanosecond(0)?;
        let max_year = start.year() + 5;
        let mut year = start.year();
        let mut month = start.month();
        let mut day = start.day();
        let mut hour = start.hour();
        let mut minute = start.minute();

        while year <= max_year {
            if (self.months & (1u16 << month)) == 0 {
                if month == 12 {
                    year += 1;
                    month = 1;
                } else {
                    month += 1;
                }
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            }
            let Some(date) = NaiveDate::from_ymd_opt(year, month, day) else {
                if month == 12 {
                    year += 1;
                    month = 1;
                } else {
                    month += 1;
                }
                day = 1;
                hour = 0;
                minute = 0;
                continue;
            };
            if !self.matches_day(date) {
                let next_date = date.succ_opt()?;
                year = next_date.year();
                month = next_date.month();
                day = next_date.day();
                hour = 0;
                minute = 0;
                continue;
            }
            let mut found_hour = None;
            for h in hour..=23 {
                if (self.hours & (1u32 << h)) != 0 {
                    let m_start = if h == hour { minute } else { 0 };
                    let mut found_min = None;
                    for m in m_start..=59 {
                        if (self.minutes & (1u64 << m)) != 0 {
                            found_min = Some(m);
                            break;
                        }
                    }
                    if let Some(m) = found_min {
                        found_hour = Some((h, m));
                        break;
                    }
                }
            }
            if let Some((h, m)) = found_hour {
                if let Some(dt) = local_datetime(date, h as u8, m as u8)
                    && dt > from
                {
                    return Some(dt);
                }
                // Handle rare DST gap by advancing 1 minute
                minute = m + 1;
                hour = h;
                if minute >= 60 {
                    minute = 0;
                    hour += 1;
                }
                if hour >= 24 {
                    let next_date = date.succ_opt()?;
                    year = next_date.year();
                    month = next_date.month();
                    day = next_date.day();
                    hour = 0;
                    minute = 0;
                }
                continue;
            }
            let next_date = date.succ_opt()?;
            year = next_date.year();
            month = next_date.month();
            day = next_date.day();
            hour = 0;
            minute = 0;
        }
        None
    }
}

fn parse_cron_field(raw: &str, min: u8, max: u8, is_dow: bool, label: &str) -> Result<(u64, bool)> {
    ensure!(
        !raw.is_empty(),
        "{}",
        crate::tf!("Cron {label} field is empty", "Cron {label}字段为空")
    );
    let wildcard = raw == "*";
    let mut mask = 0u64;
    for part in raw.split(',') {
        ensure!(
            !part.is_empty(),
            "{}",
            crate::tf!(
                "Cron {label} field contains an empty entry",
                "Cron {label}字段包含空项"
            )
        );
        let (range_part, step) = match part.split_once('/') {
            Some((left, right)) => {
                let s: u8 = right.parse().with_context(|| {
                    crate::tf!(
                        "Invalid cron {label} step: '{right}'",
                        "Cron {label}步长无效：「{right}」"
                    )
                })?;
                ensure!(
                    s >= 1,
                    "{}",
                    crate::tf!(
                        "Cron {label} step must be greater than 0",
                        "Cron {label}步长必须大于 0"
                    )
                );
                (left, s)
            }
            None => (part, 1),
        };
        let (start, end) = if range_part == "*" {
            (min, if is_dow { 6 } else { max })
        } else if let Some((a, b)) = range_part.split_once('-') {
            let start = parse_cron_atom(a, min, max, label)?;
            let end = parse_cron_atom(b, min, max, label)?;
            ensure!(
                start <= end,
                "{}",
                crate::tf!(
                    "Cron {label} range start exceeds end: '{range_part}'",
                    "Cron {label}范围起点大于终点：「{range_part}」"
                )
            );
            (start, end)
        } else {
            let val = parse_cron_atom(range_part, min, max, label)?;
            let end = if part.contains('/') {
                if is_dow { 6 } else { max }
            } else {
                val
            };
            (val, end)
        };
        let mut v = start;
        while v <= end {
            let bit = if is_dow && v == 7 { 0 } else { v };
            mask |= 1u64 << bit;
            match v.checked_add(step) {
                Some(next) => v = next,
                None => break,
            }
        }
    }
    ensure!(
        mask != 0,
        "{}",
        crate::tf!(
            "Cron {label} field matched no values",
            "Cron {label}字段未匹配任何值"
        )
    );
    Ok((mask, wildcard))
}

fn parse_cron_atom(raw: &str, min: u8, max: u8, label: &str) -> Result<u8> {
    let val: u8 = raw.parse().with_context(|| {
        crate::tf!(
            "Invalid cron {label} value: '{raw}'",
            "Cron {label}数值无效：「{raw}」"
        )
    })?;
    ensure!(
        (min..=max).contains(&val),
        "{}",
        crate::tf!(
            "Cron {label} must be between {min} and {max}, got {val}",
            "Cron {label}需在 {min} 至 {max} 之间，实际为 {val}"
        )
    );
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dt(y: i32, m: u32, d: u32, hh: u32, mm: u32, ss: u32) -> DateTime<Local> {
        let naive = NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(hh, mm, ss)
            .unwrap();
        Local.from_local_datetime(&naive).earliest().unwrap()
    }

    #[test]
    fn cron_weekday_morning() {
        let expr = CronExpr::parse("0 9 * * 1-5").unwrap();
        // 2026-12-19 is Saturday
        let sat = dt(2026, 12, 19, 10, 0, 0);
        let next = expr.next_after(sat).unwrap();
        assert_eq!(next, dt(2026, 12, 21, 9, 0, 0)); // Monday
    }

    #[test]
    fn cron_step_and_sunday_7() {
        let expr = CronExpr::parse("*/15 8-10 * * 7").unwrap();
        // 2026-12-19 is Saturday -> Sunday 2026-12-20 08:00
        let sat = dt(2026, 12, 19, 23, 50, 0);
        assert_eq!(expr.next_after(sat).unwrap(), dt(2026, 12, 20, 8, 0, 0));
        assert_eq!(
            expr.next_after(dt(2026, 12, 20, 8, 0, 0)).unwrap(),
            dt(2026, 12, 20, 8, 15, 0)
        );
    }

    #[test]
    fn cron_leap_year_feb_29() {
        let expr = CronExpr::parse("30 12 29 2 *").unwrap();
        let now = dt(2026, 12, 19, 0, 0, 0);
        assert_eq!(expr.next_after(now).unwrap(), dt(2028, 2, 29, 12, 30, 0));
    }

    #[test]
    fn cron_invalid_rejected() {
        assert!(CronExpr::parse("0 9 * *").is_err());
        assert!(CronExpr::parse("60 9 * * *").is_err());
        assert!(CronExpr::parse("0 24 * * *").is_err());
        assert!(CronExpr::parse("*/0 * * * *").is_err());
        assert!(CronExpr::parse("10-5 * * * *").is_err());
    }

    #[test]
    fn trigger_daily_and_weekly() {
        let daily = ScheduleTrigger::Daily {
            hour: 9,
            minute: 30,
        };
        assert_eq!(
            daily.next_after(dt(2026, 12, 19, 9, 29, 59)).unwrap(),
            Some(dt(2026, 12, 19, 9, 30, 0))
        );
        assert_eq!(
            daily.next_after(dt(2026, 12, 19, 9, 30, 0)).unwrap(),
            Some(dt(2026, 12, 20, 9, 30, 0))
        );

        let weekly = ScheduleTrigger::Weekly {
            days: vec![1, 3, 5],
            hour: 18,
            minute: 0,
        };
        // Saturday 2026-12-19 -> Monday 2026-12-21
        assert_eq!(
            weekly.next_after(dt(2026, 12, 19, 12, 0, 0)).unwrap(),
            Some(dt(2026, 12, 21, 18, 0, 0))
        );
    }

    fn interval_draft(every_minutes: u32) -> ScheduleDraft {
        ScheduleDraft {
            id: None,
            delegated: false,
            name: "巡检".into(),
            enabled: true,
            trigger: ScheduleTrigger::Interval { every_minutes },
            target: ScheduleTarget::Session {
                session_id: "test".into(),
            },
            prompt: "检查构建".into(),
            catch_up: false,
        }
    }

    #[test]
    fn unreadable_schedule_file_is_protected() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = ScheduleStore::file_path(dir.path());
        std::fs::write(&path, "invalid")?;
        let mut store = ScheduleStore::load(dir.path());
        assert!(store.upsert(interval_draft(30), Local::now()).is_err());
        assert_eq!(std::fs::read_to_string(&path)?, "invalid");
        Ok(())
    }

    #[test]
    fn startup_retry_distinguishes_missed_and_newly_due_tasks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut store = ScheduleStore::load(dir.path());
        let start = dt(2026, 12, 19, 10, 0, 0);
        let path = ScheduleStore::file_path(dir.path());
        store.upsert(interval_draft(30), start)?;
        let later = store.upsert(interval_draft(60), start)?;
        let backup = dir.path().join("saved.json");
        std::fs::rename(&path, &backup)?;
        std::fs::create_dir(&path)?;
        assert!(store.poll(start + Duration::minutes(45)).is_err());
        std::fs::remove_dir(&path)?;
        std::fs::rename(&backup, &path)?;
        assert_eq!(store.poll(start + Duration::hours(1))?, vec![later.id]);
        Ok(())
    }

    #[test]
    fn schedule_write_failures_preserve_tasks_and_retry_runs() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let data = dir.path().join("data");
        let mut store = ScheduleStore::load(&data);
        let now = dt(2026, 12, 19, 10, 0, 0);
        let draft = interval_draft(60);
        let original = store.upsert(draft.clone(), now)?;
        let id = original.id;
        assert!(store.poll(now)?.is_empty());
        let due = now + Duration::hours(1);
        let path = ScheduleStore::file_path(&data);
        let backup = dir.path().join("saved.json");
        std::fs::rename(&path, &backup)?;
        std::fs::create_dir(&path)?;
        let edit = ScheduleDraft {
            id: Some(id),
            name: "修改".into(),
            ..draft
        };
        assert!(store.upsert(edit, now).is_err());
        assert!(store.set_enabled(id, false, now).is_err());
        assert!(store.delete(id).is_err());
        assert!(store.poll(due).is_err());
        assert_eq!(store.get(id), Some(&original));

        std::fs::remove_dir(&path)?;
        std::fs::rename(&backup, &path)?;
        assert_eq!(ScheduleStore::load(&data).get(id), Some(&original));
        assert_eq!(store.poll(due)?, vec![id]);
        assert!(store.poll(due)?.is_empty());

        let run_id = store.pending().unwrap().id;
        std::fs::rename(&path, &backup)?;
        std::fs::create_dir(&path)?;
        assert!(
            store
                .complete(run_id, Ok(Delivery::Session("test".into())))
                .is_err()
        );
        assert!(store.get(id).unwrap().runs.is_empty());
        assert_eq!(store.pending().unwrap().id, run_id);
        std::fs::remove_dir(&path)?;
        std::fs::rename(&backup, &path)?;
        let completion = store.retry_completion()?.unwrap();
        assert_eq!(completion.run.id, run_id);
        assert!(store.retry_completion()?.is_none());
        assert!(store.pending().is_none());
        let loaded = ScheduleStore::load(&data);
        assert_eq!(loaded.get(id).unwrap().runs, [completion.run]);
        Ok(())
    }

    #[test]
    fn store_roundtrip_due_and_catch_up() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ScheduleStore::load(dir.path());
        let t0 = dt(2026, 12, 19, 10, 0, 0);
        let task_once = store
            .upsert(
                ScheduleDraft {
                    id: None,
                    delegated: false,
                    name: "一次性提醒".into(),
                    enabled: true,
                    trigger: ScheduleTrigger::Once {
                        at: "2026-12-19 10:30".into(),
                    },
                    target: ScheduleTarget::Agent {
                        workspace_id: "scratch".into(),
                        agent: Agent::CodexChat,
                        reuse_session: false,
                        model: None,
                    },
                    prompt: "汇总进度".into(),
                    catch_up: false,
                },
                t0,
            )
            .unwrap();
        let task_repeat = store
            .upsert(
                ScheduleDraft {
                    id: None,
                    delegated: false,
                    name: "每小时巡检".into(),
                    enabled: true,
                    trigger: ScheduleTrigger::Interval { every_minutes: 60 },
                    target: ScheduleTarget::Agent {
                        workspace_id: "scratch".into(),
                        agent: Agent::AntigravityChat,
                        reuse_session: true,
                        model: None,
                    },
                    prompt: "检查构建状态".into(),
                    catch_up: true,
                },
                t0,
            )
            .unwrap();

        let mut loaded = ScheduleStore::load(dir.path());
        assert_eq!(loaded.tasks().len(), 2);

        // Simulate restart 3 hours later: once (catch_up=false) skips & disables; repeat (catch_up=true) runs once and advances.
        let t1 = dt(2026, 12, 19, 13, 0, 0);
        let catch_up_ids = loaded.poll(t1).unwrap();
        assert_eq!(catch_up_ids, vec![task_repeat.id]);
        assert!(!loaded.get(task_once.id).unwrap().enabled);
        assert_eq!(
            loaded.get(task_repeat.id).unwrap().next_run_at.as_deref(),
            Some(dt(2026, 12, 19, 14, 0, 0).to_rfc3339().as_str())
        );

        // At 14:00, poll returns task_repeat and advances to 15:00
        let due = loaded.poll(dt(2026, 12, 19, 14, 0, 0)).unwrap();
        assert_eq!(due, vec![task_repeat.id]);
        assert_eq!(
            loaded.get(task_repeat.id).unwrap().next_run_at.as_deref(),
            Some(dt(2026, 12, 19, 15, 0, 0).to_rfc3339().as_str())
        );
    }

    #[test]
    fn parse_weekdays_variants() {
        assert_eq!(parse_weekdays("1,3,5").unwrap(), vec![1, 3, 5]);
        assert_eq!(parse_weekdays("周一、周三、周日").unwrap(), vec![1, 3, 7]);
        assert_eq!(parse_weekdays("mon,fri,sun").unwrap(), vec![1, 5, 7]);
        assert_eq!(format_weekdays(&[1, 2, 3, 4, 5]), "Weekdays");
        assert_eq!(format_weekdays(&[6, 7]), "Weekends");
    }
}
