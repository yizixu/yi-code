use crate::i18n::{is_zh, t};
use anyhow::{Context, Result, bail, ensure};
use chrono::Local;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};
use tempfile::NamedTempFile;
use uuid::Uuid;

pub const MAX_MEMORY_LINES: usize = 200;
const MEMORY_HEADER: &str = "# Memory";

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MemoryScope {
    Global,
    Bot(Uuid),
    Project(String),
}

pub fn project_memory_key(dir: &Path) -> String {
    let normalized = dunce::simplified(dir)
        .to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase();
    let digest = Sha256::digest(normalized.as_bytes());
    let mut hex = String::with_capacity(21);
    hex.push_str("proj-");
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    /// 1-based display and CLI index.
    pub index: usize,
    pub content: String,
    /// Optional ISO date (`YYYY-MM-DD`).
    pub date: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDoc {
    pub scope: MemoryScope,
    pub file_path: PathBuf,
    pub entries: Vec<MemoryEntry>,
    pub line_count: usize,
    pub max_lines: usize,
    pub raw_markdown: String,
}

impl MemoryDoc {
    pub fn locate_entry(&self, snapshot: &MemoryEntry) -> Result<usize> {
        let mut matches =
            self.entries.iter().enumerate().filter(|(_, entry)| {
                entry.content == snapshot.content && entry.date == snapshot.date
            });
        let (position, _) = matches.next().context(t(
            "This memory entry has changed; please refresh and try again",
            "该条记忆已变更，请刷新后重试",
        ))?;
        ensure!(
            matches.next().is_none(),
            t(
                "Multiple identical memory entries exist; please refresh and try again",
                "存在多条相同的记忆，请刷新后重试"
            )
        );
        Ok(position)
    }
}

pub enum MemoryEntryTarget<'a> {
    Index(usize),
    Snapshot(&'a MemoryEntry),
}

impl From<usize> for MemoryEntryTarget<'_> {
    fn from(index: usize) -> Self {
        Self::Index(index)
    }
}

impl<'a> From<&'a MemoryEntry> for MemoryEntryTarget<'a> {
    fn from(entry: &'a MemoryEntry) -> Self {
        Self::Snapshot(entry)
    }
}

impl MemoryEntryTarget<'_> {
    fn position(self, doc: &MemoryDoc) -> Result<usize> {
        match self {
            Self::Index(index) => {
                ensure!(
                    index >= 1 && index <= doc.entries.len(),
                    crate::tf!(
                        "Memory index out of range ({} total)",
                        "记忆序号超出范围（共 {} 条）",
                        doc.entries.len()
                    )
                );
                Ok(index - 1)
            }
            Self::Snapshot(entry) => doc.locate_entry(entry),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryAction {
    Add,
    Update,
    Delete,
    Restore,
    MoveOut,
    MoveIn,
}

impl HistoryAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::Add => t("Add", "新增"),
            Self::Update => t("Edit", "修改"),
            Self::Delete => t("Delete", "删除"),
            Self::Restore => t("Restore", "恢复"),
            Self::MoveOut => t("Move Out", "移出"),
            Self::MoveIn => t("Move In", "移入"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistorySource {
    Manual,
    Agent,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryHistoryItem {
    pub id: Uuid,
    pub timestamp: String,
    pub action: HistoryAction,
    pub source: HistorySource,
    pub actor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
}

impl MemoryHistoryItem {
    fn new(
        action: HistoryAction,
        source: HistorySource,
        actor: &str,
        before: Option<String>,
        after: Option<String>,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            timestamp: Local::now().to_rfc3339(),
            action,
            source,
            actor: actor.to_owned(),
            before,
            after,
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum MemoryFile {
    Markdown,
    History,
}

impl MemoryFile {
    fn name(self) -> &'static str {
        match self {
            Self::Markdown => "MEMORY.md",
            Self::History => "history.jsonl",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct MemoryFileBackup {
    scope: MemoryScope,
    file: MemoryFile,
    contents: Option<String>,
}

struct PendingMemoryWrite {
    backup: MemoryFileBackup,
    temp: NamedTempFile,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MemoryStore {
    root: PathBuf,
}

impl MemoryStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            root: data_dir.join("memory"),
        }
    }

    fn scope_dir(&self, scope: &MemoryScope) -> PathBuf {
        match scope {
            MemoryScope::Global => self.root.join("global"),
            MemoryScope::Bot(id) => self.root.join("bots").join(id.to_string()),
            MemoryScope::Project(key) => self.root.join("projects").join(key),
        }
    }

    pub fn file_path(&self, scope: &MemoryScope) -> PathBuf {
        self.scope_dir(scope).join(MemoryFile::Markdown.name())
    }

    fn history_path(&self, scope: &MemoryScope) -> PathBuf {
        self.scope_dir(scope).join(MemoryFile::History.name())
    }

    pub fn ensure_file(&self, scope: &MemoryScope) -> Result<PathBuf> {
        let _lock = self.lock()?;
        let path = self.file_path(scope);
        if read_memory_file(&path)?.is_none() {
            let markdown = format_memory_markdown(&[]);
            stage_memory_file(&path, markdown.as_bytes())?
                .persist_noclobber(&path)
                .context(t("Failed to initialize MEMORY.md", "无法初始化 MEMORY.md"))?;
        }
        Ok(path)
    }

    pub fn load(&self, scope: &MemoryScope) -> Result<MemoryDoc> {
        let _lock = self.lock()?;
        self.read_doc(scope)
    }

    fn read_doc(&self, scope: &MemoryScope) -> Result<MemoryDoc> {
        let path = self.file_path(scope);
        let raw_markdown = read_memory_file(&path)?.unwrap_or_default();
        let entries = parse_memory_markdown(&raw_markdown);
        let line_count = raw_markdown.lines().count();
        Ok(MemoryDoc {
            scope: scope.clone(),
            file_path: path,
            entries,
            line_count,
            max_lines: MAX_MEMORY_LINES,
            raw_markdown,
        })
    }

    pub fn count(&self, scope: &MemoryScope) -> usize {
        self.load(scope).map_or(0, |doc| doc.entries.len())
    }

    pub fn load_history(&self, scope: &MemoryScope) -> Result<Vec<MemoryHistoryItem>> {
        let _lock = self.lock()?;
        self.read_history(scope)
    }

    fn read_history(&self, scope: &MemoryScope) -> Result<Vec<MemoryHistoryItem>> {
        let raw = read_memory_file(&self.history_path(scope))?.unwrap_or_default();
        let mut items: Vec<MemoryHistoryItem> = raw
            .lines()
            .filter(|line| !line.trim().is_empty())
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        items.reverse();
        Ok(items)
    }

    pub fn add(
        &self,
        scope: &MemoryScope,
        content: &str,
        source: HistorySource,
        actor: &str,
    ) -> Result<MemoryEntry> {
        let normalized = normalize_memory_content(content)?;
        let _lock = self.lock()?;
        let mut doc = self.read_doc(scope)?;
        if let Some(existing) = doc
            .entries
            .iter()
            .find(|entry| entry.content.eq_ignore_ascii_case(&normalized))
        {
            return Ok(existing.clone());
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        doc.entries.insert(
            0,
            MemoryEntry {
                index: 1,
                content: normalized.clone(),
                date: Some(today),
            },
        );
        reindex(&mut doc.entries);
        self.save(
            &doc,
            MemoryHistoryItem::new(HistoryAction::Add, source, actor, None, Some(normalized)),
        )?;
        Ok(doc.entries[0].clone())
    }

    pub fn update<'a>(
        &self,
        scope: &MemoryScope,
        target: impl Into<MemoryEntryTarget<'a>>,
        content: &str,
        source: HistorySource,
        actor: &str,
    ) -> Result<MemoryEntry> {
        let normalized = normalize_memory_content(content)?;
        let _lock = self.lock()?;
        let mut doc = self.read_doc(scope)?;
        let position = target.into().position(&doc)?;
        if doc.entries[position].content == normalized {
            return Ok(doc.entries[position].clone());
        }
        ensure!(
            !doc.entries.iter().enumerate().any(|(index, entry)| {
                index != position && entry.content.eq_ignore_ascii_case(&normalized)
            }),
            t(
                "A memory entry with the same content already exists",
                "已存在相同内容的记忆"
            )
        );
        let slot = &mut doc.entries[position];
        let before = std::mem::replace(&mut slot.content, normalized.clone());
        if slot.date.is_none() {
            slot.date = Some(Local::now().format("%Y-%m-%d").to_string());
        }
        let updated = slot.clone();
        self.save(
            &doc,
            MemoryHistoryItem::new(
                HistoryAction::Update,
                source,
                actor,
                Some(before),
                Some(normalized),
            ),
        )?;
        Ok(updated)
    }

    pub fn delete<'a>(
        &self,
        scope: &MemoryScope,
        target: impl Into<MemoryEntryTarget<'a>>,
        source: HistorySource,
        actor: &str,
    ) -> Result<MemoryEntry> {
        let _lock = self.lock()?;
        let mut doc = self.read_doc(scope)?;
        let position = target.into().position(&doc)?;
        let removed = doc.entries.remove(position);
        reindex(&mut doc.entries);
        self.save(
            &doc,
            MemoryHistoryItem::new(
                HistoryAction::Delete,
                source,
                actor,
                Some(removed.content.clone()),
                None,
            ),
        )?;
        Ok(removed)
    }

    pub fn move_entry<'a>(
        &self,
        from: &MemoryScope,
        target: impl Into<MemoryEntryTarget<'a>>,
        to: &MemoryScope,
        source: HistorySource,
        actor: &str,
    ) -> Result<MemoryEntry> {
        ensure!(
            from != to,
            t(
                "Target memory scope is the same as the current scope",
                "目标记忆与当前位置相同"
            )
        );
        let _lock = self.lock()?;
        let mut src_doc = self.read_doc(from)?;
        let position = target.into().position(&src_doc)?;
        let removed = src_doc.entries.remove(position);
        reindex(&mut src_doc.entries);

        let mut dst_doc = self.read_doc(to)?;
        let source_body = self.stage_entries(&src_doc, HistoryAction::MoveOut)?;
        let mut target_body = None;
        let moved = if let Some(existing) = dst_doc
            .entries
            .iter()
            .find(|entry| entry.content.eq_ignore_ascii_case(&removed.content))
        {
            existing.clone()
        } else {
            let entry = MemoryEntry {
                index: 1,
                content: removed.content.clone(),
                date: removed
                    .date
                    .clone()
                    .or_else(|| Some(Local::now().format("%Y-%m-%d").to_string())),
            };
            dst_doc.entries.insert(0, entry);
            reindex(&mut dst_doc.entries);
            target_body = Some(self.stage_entries(&dst_doc, HistoryAction::MoveIn)?);
            dst_doc.entries[0].clone()
        };

        let source_history = self.stage_history(
            from,
            MemoryHistoryItem::new(
                HistoryAction::MoveOut,
                source,
                actor,
                Some(removed.content),
                None,
            ),
        )?;
        let target_history = self.stage_history(
            to,
            MemoryHistoryItem::new(
                HistoryAction::MoveIn,
                source,
                actor,
                None,
                Some(moved.content.clone()),
            ),
        )?;
        let mut writes = vec![source_history, target_history];
        writes.extend(target_body);
        writes.push(source_body);
        self.commit(writes)?;
        Ok(moved)
    }

    pub fn reorder<'a>(
        &self,
        scope: &MemoryScope,
        target: impl Into<MemoryEntryTarget<'a>>,
        to_index: usize,
    ) -> Result<()> {
        let _lock = self.lock()?;
        let mut doc = self.read_doc(scope)?;
        let from = target.into().position(&doc)?;
        ensure!(
            to_index < doc.entries.len(),
            crate::tf!(
                "Target position out of range ({} total)",
                "目标位置超出范围（共 {} 条）",
                doc.entries.len()
            )
        );
        if from == to_index {
            return Ok(());
        }
        let entry = doc.entries.remove(from);
        doc.entries.insert(to_index, entry);
        reindex(&mut doc.entries);
        let markdown = format_memory_markdown(&doc.entries);
        let contents = read_memory_file(&doc.file_path)?;
        ensure!(
            contents.as_deref().unwrap_or_default() == doc.raw_markdown,
            t(
                "MEMORY.md was modified externally; please refresh and try again",
                "MEMORY.md 已被外部修改，请刷新后重试"
            )
        );
        let body = self.stage_write(&doc.scope, MemoryFile::Markdown, contents, &markdown)?;
        self.commit(vec![body])
    }

    pub fn restore_from_history(
        &self,
        scope: &MemoryScope,
        history_id: Uuid,
        actor: &str,
    ) -> Result<MemoryEntry> {
        let _lock = self.lock()?;
        let history = self.read_history(scope)?;
        let position = history
            .iter()
            .position(|item| item.id == history_id)
            .context(t(
                "Matching history entry not found",
                "找不到对应的历史记录",
            ))?;
        let item = &history[position];
        let mut doc = self.read_doc(scope)?;
        if item.action == HistoryAction::Update {
            return self.undo_update(&mut doc, item, &history[..position], actor);
        }
        let text = match item.action {
            HistoryAction::Delete | HistoryAction::MoveOut => item.before.as_deref(),
            _ => item.after.as_deref(),
        }
        .context(t(
            "This history entry has no restorable text content",
            "该历史记录没有可恢复的文本内容",
        ))?;

        let normalized = normalize_memory_content(text)?;
        if let Some(existing) = doc
            .entries
            .iter()
            .find(|entry| entry.content.eq_ignore_ascii_case(&normalized))
        {
            return Ok(existing.clone());
        }
        let today = Local::now().format("%Y-%m-%d").to_string();
        doc.entries.insert(
            0,
            MemoryEntry {
                index: 1,
                content: normalized.clone(),
                date: Some(today),
            },
        );
        reindex(&mut doc.entries);
        self.save(
            &doc,
            MemoryHistoryItem::new(
                HistoryAction::Restore,
                HistorySource::Manual,
                actor,
                None,
                Some(normalized),
            ),
        )?;
        Ok(doc.entries[0].clone())
    }

    fn undo_update(
        &self,
        doc: &mut MemoryDoc,
        item: &MemoryHistoryItem,
        newer: &[MemoryHistoryItem],
        actor: &str,
    ) -> Result<MemoryEntry> {
        let before = item.before.as_deref().context(t(
            "Edit history entry is missing original content",
            "修改记录缺少原内容",
        ))?;
        let after = item.after.as_deref().context(t(
            "Edit history entry is missing updated content",
            "修改记录缺少修改后内容",
        ))?;
        let mut previous_versions = vec![before];
        let mut content = after;
        // 历史按时间倒序读取，逐条向前追踪这条记忆的内容及尚未撤回的修改。
        for change in newer.iter().rev() {
            let from = change.before.as_deref();
            let to = change.after.as_deref();
            let touches_entry = from == Some(content) || to == Some(content);
            let reuses_undone_content =
                previous_versions.is_empty() && (from == Some(after) || to == Some(after));
            if !touches_entry && !reuses_undone_content {
                continue;
            }
            match (change.action, from, to) {
                (HistoryAction::Update, Some(from), Some(to))
                    if from == content && !previous_versions.is_empty() =>
                {
                    previous_versions.push(from);
                    content = to;
                }
                (HistoryAction::Restore, Some(from), Some(to))
                    if from == content && previous_versions.last() == Some(&to) =>
                {
                    previous_versions.pop();
                    content = to;
                }
                _ => bail!(t(
                    "The edited memory entry has other subsequent changes and cannot be undone",
                    "修改后的记忆已发生其他变更，无法撤回这次修改"
                )),
            }
        }
        ensure!(
            previous_versions.len() <= 1,
            t(
                "This memory entry has newer edits; undo the newer edits first",
                "该条记忆还有后续修改，请先撤回较新的修改"
            )
        );
        let mut matches = doc.entries.iter().filter(|entry| entry.content == content);
        let current = matches.next().context(t(
            "This memory entry has changed or been moved out; cannot undo this edit",
            "该条记忆已变更或移出，无法撤回这次修改",
        ))?;
        ensure!(
            matches.next().is_none(),
            t(
                "Multiple memory entries share this content; cannot undo this edit",
                "存在多条相同内容的记忆，无法撤回这次修改"
            )
        );
        if previous_versions.is_empty() {
            return Ok(current.clone());
        }
        let position = current.index - 1;
        ensure!(
            !doc.entries.iter().any(|entry| {
                entry.index != current.index && entry.content.eq_ignore_ascii_case(before)
            }),
            t(
                "Original content already exists; cannot undo this edit",
                "原内容已存在，无法撤回这次修改"
            )
        );
        doc.entries[position].content = normalize_memory_content(before)?;
        self.save(
            doc,
            MemoryHistoryItem::new(
                HistoryAction::Restore,
                HistorySource::Manual,
                actor,
                Some(after.to_owned()),
                Some(doc.entries[position].content.clone()),
            ),
        )?;
        Ok(doc.entries[position].clone())
    }

    pub fn delete_scope_files(&self, scope: &MemoryScope) {
        if *scope == MemoryScope::Global {
            return;
        }
        let Ok(_lock) = self.lock() else {
            return;
        };
        let dir = self.scope_dir(scope);
        if dir.exists() {
            let _ = fs::remove_dir_all(dir);
        }
    }

    fn lock(&self) -> Result<File> {
        fs::create_dir_all(&self.root)
            .context(t("Failed to create memory directory", "无法创建记忆目录"))?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.root.join("memory.lock"))
            .context(t("Failed to open memory lock file", "无法打开记忆锁文件"))?;
        fs2::FileExt::lock_exclusive(&lock)
            .context(t("Failed to lock memory directory", "无法锁定记忆目录"))?;
        self.recover_transaction()?;
        Ok(lock)
    }

    fn save(&self, doc: &MemoryDoc, item: MemoryHistoryItem) -> Result<()> {
        let body = self.stage_entries(doc, item.action)?;
        let history = self.stage_history(&doc.scope, item)?;
        self.commit(vec![history, body])
    }

    fn stage_entries(&self, doc: &MemoryDoc, action: HistoryAction) -> Result<PendingMemoryWrite> {
        let markdown = format_memory_markdown(&doc.entries);
        let lines = markdown.lines().count();
        let reducing = match action {
            HistoryAction::Update | HistoryAction::Restore => lines < doc.line_count,
            HistoryAction::Delete | HistoryAction::MoveOut => lines <= doc.line_count,
            _ => false,
        };
        ensure!(
            lines <= MAX_MEMORY_LINES || reducing,
            crate::tf!(
                "Memory would reach {lines} lines (limit is {MAX_MEMORY_LINES} lines); please trim memory first",
                "记忆将达到 {lines} 行，上限为 {MAX_MEMORY_LINES} 行，请先精简记忆"
            )
        );
        let contents = read_memory_file(&doc.file_path)?;
        ensure!(
            contents.as_deref().unwrap_or_default() == doc.raw_markdown,
            t(
                "MEMORY.md was modified externally; please refresh and try again",
                "MEMORY.md 已被外部修改，请刷新后重试"
            )
        );
        self.stage_write(&doc.scope, MemoryFile::Markdown, contents, &markdown)
    }

    fn stage_history(
        &self,
        scope: &MemoryScope,
        item: MemoryHistoryItem,
    ) -> Result<PendingMemoryWrite> {
        let contents = read_memory_file(&self.history_path(scope))?;
        let mut updated = contents.clone().unwrap_or_default();
        if !updated.is_empty() && !updated.ends_with('\n') {
            updated.push('\n');
        }
        updated.push_str(&serde_json::to_string(&item).context(t(
            "Failed to serialize memory history",
            "无法序列化记忆历史",
        ))?);
        updated.push('\n');
        self.stage_write(scope, MemoryFile::History, contents, &updated)
    }

    fn stage_write(
        &self,
        scope: &MemoryScope,
        file: MemoryFile,
        contents: Option<String>,
        updated: &str,
    ) -> Result<PendingMemoryWrite> {
        let path = self.scope_dir(scope).join(file.name());
        if contents.is_some() {
            OpenOptions::new()
                .write(true)
                .open(&path)
                .with_context(|| {
                    crate::tf!(
                        "Memory file is not writable: {}",
                        "记忆文件不可写 {}",
                        path.display()
                    )
                })?;
        }
        Ok(PendingMemoryWrite {
            backup: MemoryFileBackup {
                scope: scope.clone(),
                file,
                contents,
            },
            temp: stage_memory_file(&path, updated.as_bytes())?,
        })
    }

    fn transaction_path(&self) -> PathBuf {
        self.root.join("transaction.json")
    }

    fn commit(&self, writes: Vec<PendingMemoryWrite>) -> Result<()> {
        let journal = self.transaction_path();
        let backups: Vec<_> = writes.iter().map(|write| &write.backup).collect();
        let contents = serde_json::to_vec(&backups).context(t(
            "Failed to serialize memory rollback journal",
            "无法序列化记忆回滚记录",
        ))?;
        stage_memory_file(&journal, &contents)?
            .persist_noclobber(&journal)
            .context(t(
                "Failed to save memory rollback journal",
                "无法保存记忆回滚记录",
            ))?;

        // 保留回滚记录直到所有文件替换完成。进程中断后，下次加锁会恢复旧内容。
        let result = (|| {
            for write in writes {
                let path = self
                    .scope_dir(&write.backup.scope)
                    .join(write.backup.file.name());
                replace_memory_file(write.temp, &path)?;
            }
            fs::remove_file(&journal)
                .context(t("Failed to commit memory transaction", "无法提交记忆事务"))
        })();
        if let Err(error) = result {
            if let Err(recovery) = self.recover_transaction() {
                return Err(error.context(crate::tf!(
                    "Failed to roll back memory transaction; will retry on next access: {recovery:#}",
                    "回滚记忆事务失败，下次访问将重试：{recovery:#}"
                )));
            }
            return Err(error);
        }
        Ok(())
    }

    fn recover_transaction(&self) -> Result<()> {
        let journal = self.transaction_path();
        let Some(contents) = read_memory_file(&journal)? else {
            return Ok(());
        };
        let backups: Vec<MemoryFileBackup> = serde_json::from_str(&contents).context(t(
            "Failed to read memory rollback journal",
            "无法读取记忆回滚记录",
        ))?;
        for backup in backups.into_iter().rev() {
            let path = self.scope_dir(&backup.scope).join(backup.file.name());
            if read_memory_file(&path)? == backup.contents {
                continue;
            }
            if let Some(original) = backup.contents {
                replace_memory_file(stage_memory_file(&path, original.as_bytes())?, &path)?;
            } else {
                fs::remove_file(&path).with_context(|| {
                    crate::tf!(
                        "Failed to roll back new memory file {}",
                        "无法回滚新建记忆文件 {}",
                        path.display()
                    )
                })?;
            }
        }
        fs::remove_file(&journal).context(t(
            "Failed to clear memory rollback journal",
            "无法清除记忆回滚记录",
        ))
    }
}

fn read_memory_file(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| {
            crate::tf!(
                "Failed to read memory file {}",
                "无法读取记忆文件 {}",
                path.display()
            )
        }),
    }
}

fn stage_memory_file(path: &Path, contents: &[u8]) -> Result<NamedTempFile> {
    let parent = path.parent().context(t(
        "Memory file path is missing a parent directory",
        "记忆文件路径缺少父目录",
    ))?;
    let stage = || -> std::io::Result<NamedTempFile> {
        fs::create_dir_all(parent)?;
        let mut temp = NamedTempFile::new_in(parent)?;
        temp.write_all(contents)?;
        temp.as_file().sync_all()?;
        Ok(temp)
    };
    stage().with_context(|| {
        crate::tf!(
            "Failed to stage memory file {}",
            "无法暂存记忆文件 {}",
            path.display()
        )
    })
}

fn replace_memory_file(temp: NamedTempFile, path: &Path) -> Result<()> {
    temp.persist(path).with_context(|| {
        crate::tf!(
            "Failed to replace memory file {}",
            "无法替换记忆文件 {}",
            path.display()
        )
    })?;
    Ok(())
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SessionMemory {
    pub store: MemoryStore,
    pub project: Option<(String, String)>,
    pub bot: Option<(Uuid, String)>,
}

impl SessionMemory {
    pub fn prompt_section(&self) -> Result<String> {
        let _lock = self.store.lock()?;
        let global = self.store.read_doc(&MemoryScope::Global)?;
        let project_doc;
        let project = if let Some((key, name)) = &self.project {
            project_doc = self.store.read_doc(&MemoryScope::Project(key.clone()))?;
            Some(ProjectPromptContext {
                key,
                name,
                doc: &project_doc,
            })
        } else {
            None
        };
        let bot_doc;
        let bot = if let Some((id, name)) = &self.bot {
            bot_doc = self.store.read_doc(&MemoryScope::Bot(*id))?;
            Some(BotPromptContext {
                id: *id,
                name,
                doc: &bot_doc,
            })
        } else {
            None
        };
        Ok(build_memory_prompt_section(&global, project, bot))
    }
}

struct BotPromptContext<'a> {
    pub id: Uuid,
    pub name: &'a str,
    pub doc: &'a MemoryDoc,
}

struct ProjectPromptContext<'a> {
    pub key: &'a str,
    pub name: &'a str,
    pub doc: &'a MemoryDoc,
}

pub(crate) fn prompt_heading() -> &'static str {
    t("[Memory System]\n", "[记忆系统]\n")
}

fn build_memory_prompt_section(
    global_doc: &MemoryDoc,
    project: Option<ProjectPromptContext<'_>>,
    bot: Option<BotPromptContext<'_>>,
) -> String {
    let mut out = String::new();
    out.push_str(prompt_heading());

    if !global_doc.entries.is_empty() {
        out.push_str(&crate::tf!(
            "Global memory (target=global, {} entries / {}/{} lines):\n",
            "全局记忆（target=global，{} 条 / {}/{} 行）：\n",
            global_doc.entries.len(),
            global_doc.line_count,
            global_doc.max_lines
        ));
        for entry in &global_doc.entries {
            out.push_str(&format_entry_for_prompt(entry));
        }
    } else {
        out.push_str(t(
            "Global memory (target=global): no entries yet.\n",
            "全局记忆（target=global）：暂无条目。\n",
        ));
    }

    if let Some(project) = &project {
        if !project.doc.entries.is_empty() {
            out.push_str(&crate::tf!(
                "\nCurrent project memory (target=project / project:{}, project: {}, {} entries / {}/{} lines):\n",
                "\n当前项目记忆（target=project / project:{}，项目：{}，{} 条 / {}/{} 行）：\n",
                project.key,
                project.name,
                project.doc.entries.len(),
                project.doc.line_count,
                project.doc.max_lines
            ));
            for entry in &project.doc.entries {
                out.push_str(&format_entry_for_prompt(entry));
            }
        } else {
            out.push_str(&crate::tf!(
                "\nCurrent project memory (target=project / project:{}, project: {}): no entries yet.\n",
                "\n当前项目记忆（target=project / project:{}，项目：{}）：暂无条目。\n",
                project.key,
                project.name
            ));
        }
    }

    if let Some(bot) = &bot {
        if !bot.doc.entries.is_empty() {
            out.push_str(&crate::tf!(
                "\nCurrent Bot memory (target=self / {}, name: {}, {} entries / {}/{} lines):\n",
                "\n当前 Bot 对话记忆（target=self / {}，名称：{}，{} 条 / {}/{} 行）：\n",
                bot.id,
                bot.name,
                bot.doc.entries.len(),
                bot.doc.line_count,
                bot.doc.max_lines
            ));
            for entry in &bot.doc.entries {
                out.push_str(&format_entry_for_prompt(entry));
            }
        } else {
            out.push_str(&crate::tf!(
                "\nCurrent Bot memory (target=self / {}, name: {}): no entries yet.\n",
                "\n当前 Bot 对话记忆（target=self / {}，名称：{}）：暂无条目。\n",
                bot.id,
                bot.name
            ));
        }
    }

    out.push_str(t(
        "\nMaintain long-term memory by scope (up to 200 lines each). Use global for cross-project preferences and environment.",
        "\n按归属维护长期记忆，每份上限 200 行。跨项目偏好与环境用 global。",
    ));
    if project.is_some() {
        out.push_str(t(
            " Use project for current project conventions and decisions.",
            "当前项目规范和决策用 project。",
        ));
    }
    if bot.is_some() {
        out.push_str(t(
            " Use self for this Bot's role and dedicated preferences.",
            "当前 Bot 的职责和专属偏好用 self。",
        ));
    }
    out
}

fn format_entry_for_prompt(entry: &MemoryEntry) -> String {
    let safe = entry.content.replace("[/yi-code CLI]", "[yi-code CLI]");
    match &entry.date {
        Some(date) => format!("  {}. [{}] {}\n", entry.index, date, safe),
        None => format!("  {}. {}\n", entry.index, safe),
    }
}

pub fn format_date_cn(iso: Option<&str>) -> String {
    let Some(raw) = iso.map(str::trim).filter(|s| !s.is_empty()) else {
        return String::new();
    };
    if let Ok(date) = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let today = Local::now().date_naive();
        if date.format("%Y").to_string() == today.format("%Y").to_string() {
            return if is_zh() {
                format!("{}月{}日", date.format("%-m"), date.format("%-d"))
            } else {
                date.format("%b %-d").to_string()
            };
        }
        return if is_zh() {
            format!(
                "{}年{}月{}日",
                date.format("%Y"),
                date.format("%-m"),
                date.format("%-d")
            )
        } else {
            date.format("%b %-d, %Y").to_string()
        };
    }
    raw.to_owned()
}

pub fn format_history_time(rfc3339: &str) -> String {
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(rfc3339) {
        let local = dt.with_timezone(&Local);
        let today = Local::now().date_naive();
        if local.date_naive() == today {
            return local.format("%H:%M").to_string();
        }
        return local.format("%m/%d %H:%M").to_string();
    }
    rfc3339.to_owned()
}

fn normalize_memory_content(content: &str) -> Result<String> {
    let lines: Vec<&str> = content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let joined = lines.join(" ");
    let trimmed = joined.trim();
    ensure!(
        !trimmed.is_empty(),
        t("Memory content cannot be empty", "记忆内容不能为空")
    );
    ensure!(
        trimmed.chars().count() <= 2000,
        t(
            "A single memory entry cannot exceed 2000 characters",
            "单条记忆内容不能超过 2000 个字符"
        )
    );
    Ok(trimmed.to_owned())
}

fn reindex(entries: &mut [MemoryEntry]) {
    for (idx, entry) in entries.iter_mut().enumerate() {
        entry.index = idx + 1;
    }
}

pub fn parse_memory_markdown(raw: &str) -> Vec<MemoryEntry> {
    let mut entries = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed
            .strip_prefix("- ")
            .or_else(|| trimmed.strip_prefix("* "))
            .or_else(|| trimmed.strip_prefix("+ "))
            .unwrap_or(trimmed)
            .trim();
        if body.is_empty() {
            continue;
        }
        let (date, content) = extract_leading_date(body);
        if content.is_empty() {
            continue;
        }
        entries.push(MemoryEntry {
            index: entries.len() + 1,
            content: content.to_owned(),
            date,
        });
    }
    entries
}

fn extract_leading_date(body: &str) -> (Option<String>, &str) {
    if let Some(rest) = body.strip_prefix('[')
        && let Some((maybe_date, after)) = rest.split_once(']')
        && chrono::NaiveDate::parse_from_str(maybe_date.trim(), "%Y-%m-%d").is_ok()
    {
        return (Some(maybe_date.trim().to_owned()), after.trim());
    }
    (None, body)
}

pub fn format_memory_markdown(entries: &[MemoryEntry]) -> String {
    let mut out = String::from(MEMORY_HEADER);
    out.push('\n');
    if !entries.is_empty() {
        out.push('\n');
        for entry in entries {
            let clean = entry.content.replace(['\r', '\n'], " ");
            match &entry.date {
                Some(date) if !date.trim().is_empty() => {
                    out.push_str(&format!("- [{}] {}\n", date.trim(), clean.trim()));
                }
                _ => {
                    out.push_str(&format!("- {}\n", clean.trim()));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_mutations_follow_reindexing_and_reject_missing_entries() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let global = MemoryScope::Global;
        let project = MemoryScope::Project("验收".into());
        let manual = HistorySource::Manual;
        let selected = store.add(&global, "选中", manual, "测试").unwrap();
        let other = store.add(&global, "新增", manual, "测试").unwrap();
        let updated = store
            .update(&global, &selected, "保存选中", manual, "测试")
            .unwrap();
        assert_eq!(updated.index, 2);
        let before = store.load_history(&global).unwrap();
        assert!(
            store
                .update(&global, &updated, "新增", manual, "测试")
                .is_err()
        );
        assert_eq!(store.load(&global).unwrap().entries[1], updated);
        assert!(store.delete(&global, &selected, manual, "测试").is_err());
        assert!(
            store
                .move_entry(&global, &selected, &project, manual, "测试")
                .is_err()
        );
        assert_eq!(store.load_history(&global).unwrap(), before);
        assert!(store.load_history(&project).unwrap().is_empty());

        store.add(&global, "菜单期间新增", manual, "测试").unwrap();
        store
            .move_entry(&global, &updated, &project, manual, "测试")
            .unwrap();
        assert_eq!(
            store.load(&global).unwrap().entries[1].content,
            other.content
        );
        assert_eq!(
            store.load(&project).unwrap().entries[0].content,
            updated.content
        );
    }

    #[test]
    fn undo_update_preserves_position_date_and_other_scopes() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let global = MemoryScope::Global;
        let bot = MemoryScope::Bot(Uuid::new_v4());
        let manual = HistorySource::Manual;
        store.add(&bot, "修改后", manual, "测试").unwrap();
        let original = store.add(&global, "原内容", manual, "测试").unwrap();
        store.update(&global, 1, "修改后", manual, "测试").unwrap();
        let change = store.load_history(&global).unwrap()[0].id;
        let newer = store.add(&global, "稍后添加", manual, "测试").unwrap();
        let bot_before = store.load(&bot).unwrap();
        let bot_history = store.load_history(&bot).unwrap();
        let restored = store.restore_from_history(&global, change, "测试").unwrap();
        assert_eq!(
            restored,
            MemoryEntry {
                index: 2,
                ..original
            }
        );
        assert_eq!(
            store.load(&global).unwrap().entries,
            vec![newer, restored.clone()]
        );
        let history = store.load_history(&global).unwrap();
        assert_eq!(history[0].action, HistoryAction::Restore);
        assert_eq!(history[0].before.as_deref(), Some("修改后"));
        assert_eq!(history[0].after.as_deref(), Some("原内容"));
        assert_eq!(
            store.restore_from_history(&global, change, "测试").unwrap(),
            restored
        );
        assert_eq!(store.load_history(&global).unwrap(), history);
        assert_eq!(store.load(&bot).unwrap(), bot_before);
        assert_eq!(store.load_history(&bot).unwrap(), bot_history);
    }

    #[test]
    fn undo_updates_in_reverse_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let scope = MemoryScope::Global;
        let manual = HistorySource::Manual;
        let original = store.add(&scope, "A", manual, "测试").unwrap();
        store.update(&scope, 1, "B", manual, "测试").unwrap();
        let first = store.load_history(&scope).unwrap()[0].id;
        let updated = store.update(&scope, 1, "C", manual, "测试").unwrap();
        let second = store.load_history(&scope).unwrap()[0].id;
        let unrelated = store.add(&scope, "其他条目", manual, "测试").unwrap();

        assert!(store.restore_from_history(&scope, first, "测试").is_err());
        let restored = store.restore_from_history(&scope, second, "测试").unwrap();
        assert_eq!(restored.content, "B");
        assert_eq!(restored.index, 2);
        assert_eq!(restored.date, updated.date);
        let restored = store.restore_from_history(&scope, first, "测试").unwrap();
        assert_eq!(
            restored,
            MemoryEntry {
                index: 2,
                ..original
            }
        );
        assert_eq!(
            store.load(&scope).unwrap().entries,
            vec![unrelated, restored.clone()]
        );

        let history = store.load_history(&scope).unwrap();
        assert_eq!(
            history[..2]
                .iter()
                .map(|item| (item.action, item.before.as_deref(), item.after.as_deref()))
                .collect::<Vec<_>>(),
            vec![
                (HistoryAction::Restore, Some("B"), Some("A")),
                (HistoryAction::Restore, Some("C"), Some("B"))
            ]
        );
        assert_eq!(
            store.restore_from_history(&scope, first, "测试").unwrap(),
            restored
        );
        assert_eq!(store.load_history(&scope).unwrap(), history);
    }

    #[test]
    fn undo_update_rejects_deleted_and_recreated_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let scope = MemoryScope::Global;
        let manual = HistorySource::Manual;
        store.add(&scope, "A", manual, "测试").unwrap();
        store.update(&scope, 1, "B", manual, "测试").unwrap();
        let first = store.load_history(&scope).unwrap()[0].id;
        store.delete(&scope, 1, manual, "测试").unwrap();
        store.add(&scope, "B", manual, "测试").unwrap();
        store.update(&scope, 1, "C", manual, "测试").unwrap();
        let second = store.load_history(&scope).unwrap()[0].id;
        store.restore_from_history(&scope, second, "测试").unwrap();
        let doc = store.load(&scope).unwrap();
        let history = store.load_history(&scope).unwrap();
        assert!(store.restore_from_history(&scope, first, "测试").is_err());
        assert_eq!(store.load(&scope).unwrap(), doc);
        assert_eq!(store.load_history(&scope).unwrap(), history);
    }

    #[test]
    fn undo_update_rejects_reused_content_and_conflicting_original() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let scope = MemoryScope::Global;
        let manual = HistorySource::Manual;
        store.add(&scope, "原内容", manual, "测试").unwrap();
        store.update(&scope, 1, "修改后", manual, "测试").unwrap();
        let change = store.load_history(&scope).unwrap()[0].id;
        store.add(&scope, "原内容", manual, "测试").unwrap();
        let before = store.load(&scope).unwrap();
        let history = store.load_history(&scope).unwrap();
        assert!(store.restore_from_history(&scope, change, "测试").is_err());
        assert_eq!(store.load(&scope).unwrap(), before);
        assert_eq!(store.load_history(&scope).unwrap(), history);

        store.delete(&scope, 1, manual, "测试").unwrap();
        store.update(&scope, 1, "继续修改", manual, "测试").unwrap();
        store.add(&scope, "修改后", manual, "测试").unwrap();
        let before = store.load(&scope).unwrap();
        let history = store.load_history(&scope).unwrap();
        assert!(store.restore_from_history(&scope, change, "测试").is_err());
        assert_eq!(store.load(&scope).unwrap(), before);
        assert_eq!(store.load_history(&scope).unwrap(), history);
    }

    #[test]
    fn memory_store_crud_dedup_move_and_restore() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = MemoryStore::new(dir.path());
        let bot_id = Uuid::new_v4();
        let global = MemoryScope::Global;
        let bot = MemoryScope::Bot(bot_id);

        // Add & prepend order
        let first = store
            .add(
                &global,
                "本机仓库位于 D:\\code",
                HistorySource::Manual,
                "手动",
            )
            .unwrap();
        assert_eq!(first.index, 1);
        let second = store
            .add(
                &global,
                "清理仓库前先运行 git worktree list",
                HistorySource::Agent,
                "秘书",
            )
            .unwrap();
        assert_eq!(second.index, 1);

        // Deduplicate exact match
        let dup = store
            .add(
                &global,
                "本机仓库位于 D:\\code",
                HistorySource::Agent,
                "秘书",
            )
            .unwrap();
        assert_eq!(dup.index, 2);

        let doc = store.load(&global).unwrap();
        assert_eq!(doc.entries.len(), 2);
        assert_eq!(doc.entries[0].content, "清理仓库前先运行 git worktree list");
        assert_eq!(doc.entries[1].content, "本机仓库位于 D:\\code");
        assert!(doc.line_count >= 4);

        // Update
        store
            .update(
                &global,
                2,
                "本机代码位于 D:\\code",
                HistorySource::Manual,
                "手动",
            )
            .unwrap();
        assert_eq!(
            store.load(&global).unwrap().entries[1].content,
            "本机代码位于 D:\\code"
        );

        // Move from global to bot
        store
            .move_entry(&global, 1, &bot, HistorySource::Manual, "手动")
            .unwrap();
        assert_eq!(store.load(&global).unwrap().entries.len(), 1);
        assert_eq!(store.load(&bot).unwrap().entries.len(), 1);

        // Delete & restore from history
        store
            .delete(&bot, 1, HistorySource::Manual, "手动")
            .unwrap();
        assert!(store.load(&bot).unwrap().entries.is_empty());
        let history = store.load_history(&bot).unwrap();
        assert_eq!(history[0].action, HistoryAction::Delete);
        store
            .restore_from_history(&bot, history[0].id, "手动")
            .unwrap();
        assert_eq!(
            store.load(&bot).unwrap().entries[0].content,
            "清理仓库前先运行 git worktree list"
        );
    }

    #[cfg(windows)]
    fn deny_file_replacement(path: &Path) -> File {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn history_replacement_failure_preserves_crud_and_restore_before_retry() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let scope = MemoryScope::Global;
        let manual = HistorySource::Manual;
        store.add(&scope, "待恢复", manual, "测试").unwrap();
        store.delete(&scope, 1, manual, "测试").unwrap();
        let deleted = store.load_history(&scope).unwrap()[0].id;
        store.add(&scope, "B", manual, "测试").unwrap();
        store.add(&scope, "A", manual, "测试").unwrap();

        let before_doc = store.load(&scope).unwrap();
        let history_path = store.history_path(&scope);
        let before_history = fs::read(&history_path).unwrap();
        let blocked = deny_file_replacement(&history_path);
        let assert_unchanged = |result: Result<MemoryEntry>| {
            let error = result.unwrap_err();
            assert!(
                error.to_string().contains("Failed to replace memory file"),
                "{error:#}"
            );
            assert_eq!(store.load(&scope).unwrap(), before_doc);
            assert_eq!(fs::read(&history_path).unwrap(), before_history);
            assert!(!store.transaction_path().exists());
        };
        assert_unchanged(store.add(&scope, "新增", manual, "测试"));
        assert_unchanged(store.update(&scope, 1, "修改", manual, "测试"));
        assert_unchanged(store.delete(&scope, 1, manual, "测试"));
        assert_unchanged(store.delete(&scope, 1, manual, "测试"));
        assert_unchanged(store.restore_from_history(&scope, deleted, "测试"));

        drop(blocked);
        assert_eq!(
            store.delete(&scope, 1, manual, "测试").unwrap().content,
            "A"
        );
        let remaining = store.load(&scope).unwrap().entries;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].content, "B");
        let history = store.load_history(&scope).unwrap();
        assert_eq!(history[0].action, HistoryAction::Delete);
        assert_eq!(history[0].before.as_deref(), Some("A"));
        assert_eq!(history.len(), 5);
    }

    #[cfg(windows)]
    #[test]
    fn move_rolls_back_both_scopes_when_a_file_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let from = MemoryScope::Global;
        let to = MemoryScope::Bot(Uuid::new_v4());
        let manual = HistorySource::Manual;
        store.add(&from, "B", manual, "测试").unwrap();
        store.add(&from, "A", manual, "测试").unwrap();
        let before_from = store.load(&from).unwrap();
        let from_history = store.load_history(&from).unwrap();

        let blocked = deny_file_replacement(&store.history_path(&from));
        assert!(store.move_entry(&from, 1, &to, manual, "测试").is_err());
        assert_eq!(store.load(&from).unwrap(), before_from);
        assert_eq!(store.load_history(&from).unwrap(), from_history);
        assert!(!store.file_path(&to).exists());
        assert!(!store.history_path(&to).exists());
        drop(blocked);

        let blocked = deny_file_replacement(&store.file_path(&from));
        assert!(store.move_entry(&from, 1, &to, manual, "测试").is_err());
        assert_eq!(store.load(&from).unwrap(), before_from);
        assert_eq!(store.load_history(&from).unwrap(), from_history);
        assert!(!store.file_path(&to).exists());
        assert!(!store.history_path(&to).exists());
        drop(blocked);

        store.add(&to, "目标原有记忆", manual, "测试").unwrap();
        let before_to = store.load(&to).unwrap();
        let to_history = store.load_history(&to).unwrap();
        let blocked = deny_file_replacement(&store.history_path(&to));
        for _ in 0..2 {
            assert!(store.move_entry(&from, 1, &to, manual, "测试").is_err());
            assert_eq!(store.load(&from).unwrap(), before_from);
            assert_eq!(store.load(&to).unwrap(), before_to);
            assert_eq!(store.load_history(&from).unwrap(), from_history);
            assert_eq!(store.load_history(&to).unwrap(), to_history);
        }
        drop(blocked);

        assert_eq!(
            store
                .move_entry(&from, 1, &to, manual, "测试")
                .unwrap()
                .content,
            "A"
        );
        assert_eq!(store.load(&from).unwrap().entries[0].content, "B");
        assert_eq!(
            store.load_history(&from).unwrap()[0].action,
            HistoryAction::MoveOut
        );
        assert_eq!(
            store.load_history(&to).unwrap()[0].action,
            HistoryAction::MoveIn
        );
    }

    #[test]
    fn next_access_recovers_a_partially_applied_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let from = MemoryScope::Global;
        let to = MemoryScope::Bot(Uuid::new_v4());
        let manual = HistorySource::Manual;
        store.add(&from, "A", manual, "测试").unwrap();
        let before = store.load(&from).unwrap();
        let history_before = store.load_history(&from).unwrap();

        let _lock = store.lock().unwrap();
        let from_body = store
            .stage_write(
                &from,
                MemoryFile::Markdown,
                Some(before.raw_markdown.clone()),
                "# Memory\n",
            )
            .unwrap();
        let to_body = store
            .stage_write(&to, MemoryFile::Markdown, None, &before.raw_markdown)
            .unwrap();
        let from_history = store
            .stage_history(
                &from,
                MemoryHistoryItem::new(
                    HistoryAction::MoveOut,
                    manual,
                    "测试",
                    Some("A".into()),
                    None,
                ),
            )
            .unwrap();
        let backups = [&from_body.backup, &to_body.backup, &from_history.backup];
        fs::write(
            store.transaction_path(),
            serde_json::to_vec(&backups).unwrap(),
        )
        .unwrap();
        replace_memory_file(from_body.temp, &store.file_path(&from)).unwrap();
        replace_memory_file(to_body.temp, &store.file_path(&to)).unwrap();
        drop(_lock);

        let reopened = MemoryStore::new(dir.path());
        assert_eq!(reopened.load(&from).unwrap(), before);
        assert!(!reopened.file_path(&to).exists());
        assert_eq!(reopened.load_history(&from).unwrap(), history_before);
        assert!(!reopened.transaction_path().exists());
    }

    fn populate_markdown(store: &MemoryStore, scope: &MemoryScope, header: &str, entries: usize) {
        let mut markdown = header.to_owned();
        for index in 1..=entries {
            markdown.push_str(&format!("- 条目 {index}\n"));
        }
        fs::write(store.ensure_file(scope).unwrap(), markdown).unwrap();
    }

    #[test]
    fn rendered_markdown_limits_add_restore_and_move_in_at_two_hundred_lines() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let to = MemoryScope::Global;
        let from = MemoryScope::Bot(Uuid::new_v4());
        let manual = HistorySource::Manual;
        store.add(&to, "待恢复", manual, "测试").unwrap();
        store.delete(&to, 1, manual, "测试").unwrap();
        let deleted = store.load_history(&to).unwrap()[0].id;

        populate_markdown(&store, &to, "# Memory\n\n", MAX_MEMORY_LINES - 3);
        store.add(&to, "刚好达到上限", manual, "测试").unwrap();
        store
            .update(&to, 1, "上限内可编辑", manual, "测试")
            .unwrap();
        let before_to = store.load(&to).unwrap();
        assert_eq!(before_to.line_count, MAX_MEMORY_LINES);
        let to_history = store.load_history(&to).unwrap();

        store.add(&from, "待移入", manual, "测试").unwrap();
        let before_from = store.load(&from).unwrap();
        let from_history = store.load_history(&from).unwrap();
        for result in [
            store.add(&to, "超限新增", manual, "测试"),
            store.restore_from_history(&to, deleted, "测试"),
            store.move_entry(&from, 1, &to, manual, "测试"),
        ] {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("limit is 200 lines")
            );
        }
        store.add(&to, "上限内可编辑", manual, "测试").unwrap();
        assert_eq!(store.load(&to).unwrap(), before_to);
        assert_eq!(store.load_history(&to).unwrap(), to_history);
        assert_eq!(store.load(&from).unwrap(), before_from);
        assert_eq!(store.load_history(&from).unwrap(), from_history);

        store.add(&from, "条目 1", manual, "测试").unwrap();
        store.move_entry(&from, 1, &to, manual, "测试").unwrap();
        assert_eq!(store.load(&to).unwrap(), before_to);
        store.delete(&to, 1, manual, "测试").unwrap();
        store.restore_from_history(&to, deleted, "测试").unwrap();
        assert_eq!(store.load(&to).unwrap().line_count, MAX_MEMORY_LINES);
    }

    #[test]
    fn oversized_hand_edited_markdown_can_be_reduced_by_deleting_and_moving_out() {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(dir.path());
        let from = MemoryScope::Global;
        let to = MemoryScope::Bot(Uuid::new_v4());
        let manual = HistorySource::Manual;
        populate_markdown(&store, &from, "# Memory\n", MAX_MEMORY_LINES);
        assert_eq!(store.load(&from).unwrap().line_count, MAX_MEMORY_LINES + 1);
        assert!(store.update(&from, 1, "修改", manual, "测试").is_err());
        assert_eq!(
            store.delete(&from, 1, manual, "测试").unwrap().content,
            "条目 1"
        );
        assert_eq!(store.load(&from).unwrap().line_count, MAX_MEMORY_LINES + 1);
        store.move_entry(&from, 1, &to, manual, "测试").unwrap();
        assert_eq!(store.load(&from).unwrap().line_count, MAX_MEMORY_LINES);
        assert_eq!(store.load(&to).unwrap().entries[0].content, "条目 2");
    }

    #[test]
    fn parses_hand_edited_markdown_entries() {
        let md = "# Memory\n\n- [2026-12-12] 第一条带日期\n* 第二条无日期\n纯文本行\n";
        let entries = parse_memory_markdown(md);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].date.as_deref(), Some("2026-12-12"));
        assert_eq!(entries[0].content, "第一条带日期");
        assert_eq!(entries[1].date, None);
        assert_eq!(entries[1].content, "第二条无日期");
        assert_eq!(entries[2].content, "纯文本行");
    }

    #[test]
    fn builds_role_aware_and_project_isolated_prompt_sections() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = MemoryStore::new(dir.path());
        let bot_id = Uuid::new_v4();
        let proj_key = project_memory_key(Path::new(r"D:\code\yi-code"));
        let proj_scope = MemoryScope::Project(proj_key.clone());

        store
            .add(
                &MemoryScope::Global,
                "偏好简洁中文回复",
                HistorySource::Manual,
                "手动",
            )
            .unwrap();
        store
            .add(
                &MemoryScope::Bot(bot_id),
                "周报采用纯文本编号格式",
                HistorySource::Agent,
                "秘书",
            )
            .unwrap();
        store
            .add(
                &proj_scope,
                "yi-code 构建必须携带 --locked",
                HistorySource::Agent,
                "秘书",
            )
            .unwrap();

        let global_doc = store.load(&MemoryScope::Global).unwrap();
        let bot_doc = store.load(&MemoryScope::Bot(bot_id)).unwrap();
        let proj_doc = store.load(&proj_scope).unwrap();

        // Global chat (scratch): MUST NOT include any project memory
        let scratch_section = build_memory_prompt_section(
            &global_doc,
            None,
            Some(BotPromptContext {
                id: bot_id,
                name: "秘书",
                doc: &bot_doc,
            }),
        );
        assert!(scratch_section.contains("偏好简洁中文回复"));
        assert!(scratch_section.contains("周报采用纯文本编号格式"));
        assert!(!scratch_section.contains("yi-code 构建必须携带 --locked"));
        assert!(!scratch_section.contains("target=project"));

        // Inside a project: includes Global + Current Project + Bot memory
        let project_section = build_memory_prompt_section(
            &global_doc,
            Some(ProjectPromptContext {
                key: &proj_key,
                name: "yi-code",
                doc: &proj_doc,
            }),
            Some(BotPromptContext {
                id: bot_id,
                name: "秘书",
                doc: &bot_doc,
            }),
        );
        assert!(project_section.contains("偏好简洁中文回复"));
        assert!(project_section.contains("周报采用纯文本编号格式"));
        assert!(project_section.contains("yi-code 构建必须携带 --locked"));
        assert!(project_section.contains("target=project"));
    }

    #[test]
    fn reorders_entries_and_allows_reorder_at_line_limit() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = MemoryStore::new(dir.path());
        let scope = MemoryScope::Global;
        let manual = HistorySource::Manual;

        store.add(&scope, "第一条", manual, "测试").unwrap();
        store.add(&scope, "第二条", manual, "测试").unwrap();
        store.add(&scope, "第三条", manual, "测试").unwrap();
        // add prepends: [第三条, 第二条, 第一条]
        let doc = store.load(&scope).unwrap();
        assert_eq!(
            doc.entries
                .iter()
                .map(|e| e.content.as_str())
                .collect::<Vec<_>>(),
            vec!["第三条", "第二条", "第一条"]
        );

        // Move index 0 (第三条) to index 2 -> [第二条, 第一条, 第三条]
        store.reorder(&scope, &doc.entries[0], 2).unwrap();
        let after = store.load(&scope).unwrap();
        assert_eq!(
            after
                .entries
                .iter()
                .map(|e| e.content.as_str())
                .collect::<Vec<_>>(),
            vec!["第二条", "第一条", "第三条"]
        );
        assert_eq!(
            after.entries.iter().map(|e| e.index).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );

        // Move index 2 (第三条) back to index 0 -> [第三条, 第二条, 第一条]
        store.reorder(&scope, &after.entries[2], 0).unwrap();
        let back = store.load(&scope).unwrap();
        assert_eq!(
            back.entries
                .iter()
                .map(|e| e.content.as_str())
                .collect::<Vec<_>>(),
            vec!["第三条", "第二条", "第一条"]
        );
    }
}
