use super::*;
use agent_client_protocol::v1::schema::SessionId;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::ErrorKind, time::Duration};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub struct ReplyTiming {
    pub completed_at_ms: i64,
    pub elapsed: Duration,
}

#[derive(Serialize, Deserialize)]
struct SavedTimings {
    session: SessionId,
    replies: HashMap<String, ReplyTiming>,
}

pub struct ReplyTimings {
    dir: PathBuf,
    name: String,
    saved: SavedTimings,
}

impl ReplyTimings {
    pub fn load(dir: &Path, slug: &str, session: &SessionId) -> Result<Self> {
        let name = file_name(slug);
        let path = dir.join(&name);
        let saved: SavedTimings = if path.try_exists()? {
            command::read_json(&path).context("无法读取回复计时")?
        } else {
            SavedTimings {
                session: session.clone(),
                replies: HashMap::new(),
            }
        };
        let saved = if saved.session == *session {
            saved
        } else {
            SavedTimings {
                session: session.clone(),
                replies: HashMap::new(),
            }
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            name,
            saved,
        })
    }

    pub fn get(&self, key: &str) -> Option<ReplyTiming> {
        self.saved.replies.get(key).copied()
    }

    pub fn record(&mut self, key: String, timing: ReplyTiming) -> Result<()> {
        self.saved.replies.insert(key, timing);
        fs::create_dir_all(&self.dir).context("无法创建回复计时目录")?;
        save_json(&self.dir, &self.name, &self.saved).context("无法保存回复计时")
    }

    pub fn remove(dir: &Path, slug: &str) -> Result<()> {
        match fs::remove_file(dir.join(file_name(slug))) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("无法删除回复计时"),
        }
    }
}

fn file_name(slug: &str) -> String {
    format!("{:x}.json", Sha256::digest(slug.as_bytes()))
}
