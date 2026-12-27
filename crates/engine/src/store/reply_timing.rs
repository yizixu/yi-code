use super::*;
use agent_client_protocol::v1::schema::SessionId;
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io::ErrorKind};

#[derive(Serialize, Deserialize)]
struct SavedTimings {
    session: SessionId,
    replies: HashMap<String, ReplyTiming>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    user_images: HashMap<String, Vec<String>>,
}

pub struct ReplyTimings {
    dir: PathBuf,
    name: String,
    saved: SavedTimings,
}

impl ReplyTimings {
    pub fn load(dir: &Path, slug: &str, session: &SessionId) -> Result<Self> {
        let name = session_file_name(slug);
        let path = dir.join(&name);
        let saved: SavedTimings = if path.try_exists()? {
            command::read_json(&path)
                .context(t("Failed to read reply timings", "无法读取回复计时"))?
        } else {
            SavedTimings {
                session: session.clone(),
                replies: HashMap::new(),
                user_images: HashMap::new(),
            }
        };
        let saved = if saved.session == *session {
            saved
        } else {
            SavedTimings {
                session: session.clone(),
                replies: HashMap::new(),
                user_images: HashMap::new(),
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
        fs::create_dir_all(&self.dir).context(t(
            "Failed to create reply timings directory",
            "无法创建回复计时目录",
        ))?;
        save_json(&self.dir, &self.name, &self.saved)
            .context(t("Failed to save reply timings", "无法保存回复计时"))
    }

    fn images_dir(&self) -> PathBuf {
        self.dir
            .join(format!("{}.images", self.name.trim_end_matches(".json")))
    }

    pub fn record_user_images(&mut self, key: String, images: &[(&str, Vec<u8>)]) -> Result<()> {
        if images.is_empty() {
            return Ok(());
        }
        let images_dir = self.images_dir();
        fs::create_dir_all(&images_dir).context(t(
            "Failed to create history images directory",
            "无法创建历史图片目录",
        ))?;
        let mut names = Vec::with_capacity(images.len());
        for (ext, bytes) in images {
            let safe_ext = ext
                .trim_start_matches('.')
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .collect::<String>();
            let ext = if safe_ext.is_empty() {
                "png".to_owned()
            } else {
                safe_ext.to_ascii_lowercase()
            };
            let name = format!("{:x}.{ext}", Sha256::digest(bytes));
            let path = images_dir.join(&name);
            if !path.is_file() {
                fs::write(&path, bytes).context(t(
                    "Failed to write history image file",
                    "无法写入历史图片文件",
                ))?;
            }
            names.push(name);
        }
        self.saved.user_images.insert(key, names);
        fs::create_dir_all(&self.dir).context(t(
            "Failed to create reply timings directory",
            "无法创建回复计时目录",
        ))?;
        save_json(&self.dir, &self.name, &self.saved).context(t(
            "Failed to save history images index",
            "无法保存历史图片索引",
        ))
    }

    pub fn user_image_paths(&self, key: &str) -> Vec<PathBuf> {
        let Some(names) = self.saved.user_images.get(key) else {
            return Vec::new();
        };
        let images_dir = self.images_dir();
        names
            .iter()
            .filter(|name| {
                !name.is_empty()
                    && !name.contains('/')
                    && !name.contains('\\')
                    && !name.contains("..")
            })
            .map(|name| images_dir.join(name))
            .filter(|path| path.is_file())
            .collect()
    }

    pub fn remove(dir: &Path, slug: &str) -> Result<()> {
        let stem = format!("{:x}", Sha256::digest(slug.as_bytes()));
        let images_dir = dir.join(format!("{stem}.images"));
        if let Err(error) = fs::remove_dir_all(&images_dir)
            && error.kind() != ErrorKind::NotFound
        {
            return Err(error).context(t(
                "Failed to delete history images directory",
                "无法删除历史图片目录",
            ));
        }
        match fs::remove_file(dir.join(session_file_name(slug))) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).context(t("Failed to delete reply timings", "无法删除回复计时"))
            }
        }
    }
}
