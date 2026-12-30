use super::*;
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_CACHE_ENTRIES: usize = 64;
const MAX_CACHE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
const STAGING_PREFIX: &str = ".snapshot-";
const MAX_HISTORY_ENTRIES: usize = 8;
const MAX_HISTORY_VALUE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Snapshot {
    pub revision: String,
    pub value: Value,
}

impl Snapshot {
    pub(super) fn apply(previous: Option<&Self>, packet: &Value) -> Result<Self> {
        let revision = packet
            .get("revision")
            .and_then(Value::as_str)
            .context(t("Missing snapshot revision", "缺少快照版本"))?;
        let mut value = match (
            packet.get("result"),
            packet.get("base"),
            packet.get("patch"),
        ) {
            (Some(result), None, None) => result.clone(),
            (None, Some(base), Some(patch)) => {
                let previous = previous.context(t("Missing patch base", "缺少补丁基线"))?;
                ensure!(
                    base.as_str() == Some(previous.revision.as_str()) && previous.is_valid()?,
                    t("Snapshot base revision mismatch", "快照基线版本不匹配")
                );
                let patch: json_patch::Patch = serde_json::from_value(patch.clone())?;
                let mut value = previous.value.clone();
                json_patch::patch(&mut value, &patch.0)?;
                value
            }
            _ => bail!(t("Malformed snapshot response", "快照响应格式错误")),
        };
        value.sort_all_objects();
        let snapshot = Self {
            revision: revision.to_owned(),
            value,
        };
        ensure!(
            snapshot.is_valid()?,
            t("Snapshot revision mismatch", "快照版本不匹配")
        );
        Ok(snapshot)
    }

    fn is_valid(&self) -> Result<bool> {
        Ok(self.revision == digest(&serde_json::to_vec(&self.value)?))
    }
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[derive(Serialize, Deserialize)]
struct StoredSnapshot<T> {
    started_at: u64,
    snapshot: T,
}

/// 每次请求或订阅创建一个句柄。订阅中的连续快照复用同一个句柄。
pub(super) struct Cache {
    dir: PathBuf,
    host: String,
    started_at: u64,
}

impl Cache {
    pub(super) fn new(dir: &Path, host: &str) -> Self {
        static LAST_START: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        let next = |last: u64| now.max(last.saturating_add(1));
        let last = LAST_START
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
                Some(next(last))
            })
            .expect("start time update always supplies a value");
        Self {
            dir: dir.join("cloud-snapshots"),
            host: digest(host.as_bytes()),
            started_at: next(last),
        }
    }

    pub(super) fn get(&self, command: &Command) -> Option<Snapshot> {
        let path = self.path(command).ok()??;
        let entry = read_snapshot(&path).ok()??;
        Some(entry.snapshot)
    }

    pub(super) fn put(&self, command: &Command, snapshot: &Snapshot) -> Result<()> {
        let Some(path) = self.path(command)? else {
            return Ok(());
        };
        ensure!(
            snapshot.is_valid()?,
            t("Snapshot revision mismatch", "快照版本不匹配")
        );
        let bytes = serde_json::to_vec(&StoredSnapshot {
            started_at: self.started_at,
            snapshot,
        })?;
        if bytes.len() as u64 > MAX_ENTRY_BYTES {
            return Ok(());
        }

        fs::create_dir_all(&self.dir)?;
        let _lock = self.lock()?;
        if let Some(current) = read_snapshot(&path)?
            && (current.started_at > self.started_at
                || (current.started_at == self.started_at
                    && current.snapshot.revision == snapshot.revision))
        {
            return Ok(());
        }

        self.prune(&path, bytes.len() as u64)?;
        let mut staged = tempfile::Builder::new()
            .prefix(STAGING_PREFIX)
            .tempfile_in(&self.dir)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        staged.persist(path)?;
        Ok(())
    }

    pub(super) fn clear(&self) -> Result<()> {
        if !self.dir.try_exists()? {
            return Ok(());
        }
        let _lock = self.lock()?;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && entry_host(&entry.file_name().to_string_lossy()) == Some(self.host.as_str())
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    pub(super) fn supports(command: &Command) -> bool {
        matches!(
            command,
            Command::Catalog { refresh: false }
                | Command::Session {
                    action: Session::List { .. }
                        | Session::Watch { .. }
                        | Session::WatchList { .. },
                }
                | Command::Workspace {
                    action: Workspace::List
                }
        )
    }

    fn path(&self, command: &Command) -> Result<Option<PathBuf>> {
        if !Self::supports(command) {
            return Ok(None);
        }
        let key = digest(&serde_json::to_vec(command)?);
        Ok(Some(self.dir.join(format!("{}-{key}.json", self.host))))
    }

    fn lock(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("lock"))?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(file)
    }

    fn prune(&self, replacing: &Path, new_bytes: u64) -> Result<()> {
        let mut entries = Vec::new();
        let mut total_bytes = new_bytes;
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if name.starts_with(STAGING_PREFIX) {
                fs::remove_file(path)?;
            } else if path != replacing && entry_host(&name).is_some() {
                let metadata = entry.metadata()?;
                let size = metadata.len();
                total_bytes = total_bytes.saturating_add(size);
                entries.push((metadata.modified().unwrap_or(UNIX_EPOCH), path, size));
            }
        }
        let mut count = entries.len() + 1;
        if count > MAX_CACHE_ENTRIES || total_bytes > MAX_CACHE_BYTES {
            entries.sort_unstable();
            for (_, path, size) in entries {
                if count <= MAX_CACHE_ENTRIES && total_bytes <= MAX_CACHE_BYTES {
                    break;
                }
                fs::remove_file(path)?;
                count -= 1;
                total_bytes -= size;
            }
        }
        Ok(())
    }
}

fn entry_host(filename: &str) -> Option<&str> {
    let (host, key) = filename.strip_suffix(".json")?.split_once('-')?;
    (host.len() == 64
        && key.len() == 64
        && host
            .bytes()
            .chain(key.bytes())
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then_some(host)
}

fn read_snapshot(path: &Path) -> Result<Option<StoredSnapshot<Snapshot>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    Read::take(file, MAX_ENTRY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_ENTRY_BYTES {
        return Ok(None);
    }
    let Ok(entry) = serde_json::from_slice::<StoredSnapshot<Snapshot>>(&bytes) else {
        return Ok(None);
    };
    Ok(entry.snapshot.is_valid()?.then_some(entry))
}

#[derive(Default)]
pub(super) struct History {
    entries: VecDeque<(String, Option<Value>)>,
}

impl History {
    pub(super) fn reply(&mut self, id: u32, base: Option<&str>, mut value: Value) -> Value {
        value.sort_all_objects();
        let bytes = serde_json::to_vec(&value).expect("a JSON value is serializable");
        let revision = digest(&bytes);
        let retain_value = bytes.len() <= MAX_HISTORY_VALUE_BYTES;
        let delta = self
            .entries
            .iter()
            .find(|(known, _)| Some(known.as_str()) == base)
            .and_then(|(base, previous)| {
                if *base == revision {
                    return Some(
                        json!({"id": id, "base": base, "revision": revision, "patch": []}),
                    );
                }
                let previous = previous.as_ref().filter(|_| retain_value)?;
                let patch = json_patch::diff(previous, &value);
                // 两种包共用 id 和 revision，差量包额外携带 base。
                let patch_bytes = serde_json::to_vec(&patch).expect("a JSON patch is serializable");
                let overhead = r#","base":"""#.len() + base.len() + "patch".len() - "result".len();
                if patch_bytes.len() + overhead >= bytes.len() {
                    return None;
                }
                // JSON 值的相等比较会把 0.0 和 -0.0 视为相等，摘要仍区分两者。
                let mut applied = previous.clone();
                json_patch::patch(&mut applied, &patch.0).ok()?;
                applied.sort_all_objects();
                (serde_json::to_vec(&applied).ok()? == bytes)
                    .then(|| json!({"id": id, "base": base, "revision": revision, "patch": patch}))
            });

        if let Some(index) = self
            .entries
            .iter()
            .position(|(known, _)| *known == revision)
        {
            self.entries.remove(index);
        }
        self.entries
            .push_back((revision.clone(), retain_value.then(|| value.clone())));
        if self.entries.len() > MAX_HISTORY_ENTRIES {
            self.entries.pop_front();
        }

        delta.unwrap_or_else(|| {
            let mut packet = json!({"id": id, "revision": revision});
            packet["result"] = value;
            packet
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const OTHER_HOST: &str = "aAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn snapshot(value: Value) -> Snapshot {
        Snapshot::apply(None, &History::default().reply(1, None, value)).unwrap()
    }

    fn watch(id: &str, history: bool) -> Command {
        Command::Session {
            action: Session::Watch {
                id: id.to_owned(),
                history,
            },
        }
    }

    #[test]
    fn cache_isolates_hosts_and_commands_and_recovers_from_corruption() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache::new(dir.path(), HOST);
        let other = Cache::new(dir.path(), OTHER_HOST);
        let command = watch("synthetic-session-id", false);
        let refreshed = Command::Catalog { refresh: true };
        let first = snapshot(json!({"state":"ready"}));
        cache.put(&refreshed, &first)?;
        assert!(!cache.dir.exists());
        cache.put(&command, &first)?;

        assert!(cache.get(&watch("synthetic-session-id", true)).is_none());
        assert!(other.get(&command).is_none());
        let path = cache.path(&command)?.unwrap();
        let bytes = fs::read_to_string(&path)?;
        assert!(!bytes.contains("synthetic-session-id"));
        assert!(!bytes.contains(HOST));
        assert!(!path.to_string_lossy().contains("synthetic-session-id"));
        assert!(!path.to_string_lossy().contains(HOST));
        let reopened = Cache::new(dir.path(), HOST);
        assert_eq!(reopened.get(&command).unwrap().value, first.value);

        fs::write(&path, bytes.replace("ready", "stale"))?;
        assert!(reopened.get(&command).is_none());
        reopened.put(&command, &first)?;
        assert_eq!(reopened.get(&command).unwrap().value, first.value);
        let invalid = Snapshot {
            revision: first.revision.clone(),
            value: json!(null),
        };
        assert!(reopened.put(&command, &invalid).is_err());
        assert_eq!(reopened.get(&command).unwrap().value, first.value);

        other.put(&command, &first)?;
        reopened.clear()?;
        assert!(reopened.get(&command).is_none());
        assert_eq!(other.get(&command).unwrap().value, first.value);
        Ok(())
    }

    #[test]
    fn newer_request_wins_even_if_it_keeps_the_same_revision() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let command = Command::Workspace {
            action: Workspace::List,
        };
        let initial = Cache::new(dir.path(), HOST);
        let current = snapshot(json!(["workspace"]));
        initial.put(&command, &current)?;
        let older = Cache::new(dir.path(), HOST);
        let newer = Cache::new(dir.path(), HOST);
        let stale = snapshot(json!([]));
        std::thread::scope(|scope| -> Result<()> {
            let late_write = scope.spawn(|| older.put(&command, &stale));
            newer.put(&command, &current)?;
            late_write.join().unwrap()?;
            Ok(())
        })?;
        assert_eq!(newer.get(&command).unwrap().revision, current.revision);
        newer.put(&command, &stale)?;
        assert_eq!(newer.get(&command).unwrap().revision, stale.revision);
        Ok(())
    }

    #[test]
    fn cache_bounds_disk_usage_and_removes_abandoned_staging_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cache = Cache::new(dir.path(), HOST);
        let other = Cache::new(dir.path(), OTHER_HOST);
        let command = Command::Catalog { refresh: false };
        let current = snapshot(json!([]));
        fs::create_dir_all(&cache.dir)?;
        for i in 0..MAX_CACHE_ENTRIES {
            let path = other.path(&watch(&i.to_string(), false))?.unwrap();
            let file = File::create(path)?;
            if i < (MAX_CACHE_BYTES / MAX_ENTRY_BYTES) as usize {
                file.set_len(MAX_ENTRY_BYTES)?;
            }
        }
        let abandoned = cache.dir.join(format!("{STAGING_PREFIX}abandoned"));
        fs::write(&abandoned, b"partial write")?;
        cache.put(&command, &current)?;
        assert!(!abandoned.exists());
        let mut count = 0;
        let mut total = 0;
        for entry in fs::read_dir(&cache.dir)? {
            let entry = entry?;
            if entry_host(&entry.file_name().to_string_lossy()).is_some() {
                count += 1;
                total += entry.metadata()?.len();
            }
        }
        assert!(count <= MAX_CACHE_ENTRIES);
        assert!(total <= MAX_CACHE_BYTES);
        assert_eq!(cache.get(&command).unwrap().revision, current.revision);
        Ok(())
    }

    #[test]
    fn history_uses_known_bases_and_only_smaller_patches() -> Result<()> {
        let mut history = History::default();
        let padding = "a".repeat(256);
        let v1 = json!({"a/b~c": [1], "padding": padding});
        let v2 = json!({"a/b~c": [1, 2], "padding": padding});
        let full = history.reply(3, None, v1.clone());
        assert_eq!(full["id"], 3);
        assert_eq!(full["result"], v1);
        let first = Snapshot::apply(None, &full)?;
        let delta = history.reply(4, Some(&first.revision), v2.clone());
        assert_eq!(delta["base"], first.revision);
        assert_eq!(delta["patch"][0]["path"], "/a~1b~0c/1");
        let second = Snapshot::apply(Some(&first), &delta)?;
        assert_eq!(second.value, v2);
        let unchanged = history.reply(5, Some(&second.revision), v2);
        assert_eq!(unchanged["patch"], json!([]));
        assert_eq!(
            Snapshot::apply(Some(&second), &unchanged)?.revision,
            second.revision
        );

        let small = history.reply(6, Some(&second.revision), json!(null));
        assert_eq!(Snapshot::apply(None, &small)?.value, Value::Null);
        for index in 0..MAX_HISTORY_ENTRIES {
            history.reply(7, None, json!(index));
        }
        assert_eq!(history.entries.len(), MAX_HISTORY_ENTRIES);
        let expired = history.reply(8, Some(&first.revision), v1.clone());
        assert_eq!(expired["result"], v1);
        Ok(())
    }

    #[test]
    fn history_sends_full_snapshot_when_patch_would_lose_signed_zero() -> Result<()> {
        let mut history = History::default();
        let padding = "a".repeat(256);
        let first = Snapshot::apply(
            None,
            &history.reply(1, None, json!({"zero": 0.0, "padding": padding})),
        )?;
        let packet = history.reply(
            2,
            Some(&first.revision),
            json!({"zero": -0.0, "padding": padding}),
        );
        let next = Snapshot::apply(None, &packet)?;
        assert!(next.value["zero"].as_f64().unwrap().is_sign_negative());
        assert_ne!(first.revision, next.revision);
        Ok(())
    }

    #[test]
    fn snapshot_rejects_invalid_packets_without_changing_the_base() {
        let first = snapshot(json!({"n": 1}));
        let revision = snapshot(json!({"n": 2})).revision;
        let mut packet = json!({
            "id": 1, "base": first.revision, "revision": revision,
            "patch": [{"op": "replace", "path": "/n", "value": 2}]
        });
        assert!(Snapshot::apply(None, &packet).is_err());
        packet["base"] = json!("wrong base");
        assert!(Snapshot::apply(Some(&first), &packet).is_err());
        packet["base"] = json!(first.revision);
        packet["revision"] = json!(first.revision);
        assert!(Snapshot::apply(Some(&first), &packet).is_err());
        packet["revision"] = json!(revision);
        packet["patch"]
            .as_array_mut()
            .unwrap()
            .push(json!({"op": "remove", "path": "/missing"}));
        assert!(Snapshot::apply(Some(&first), &packet).is_err());
        assert_eq!(first.value, json!({"n": 1}));
        assert!(Snapshot::apply(None, &json!({"result": 2, "revision": revision})).is_err());
    }
}
