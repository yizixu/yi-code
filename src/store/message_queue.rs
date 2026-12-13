use super::*;
use std::collections::{HashMap, VecDeque};

const QUEUES_FILE: &str = "queued-messages.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: Uuid,
    pub text: String,
    #[serde(flatten)]
    pub attachments: crate::attachment::Attachments,
}

pub struct MessageQueues {
    dir: PathBuf,
    by_session: HashMap<String, VecDeque<QueuedMessage>>,
}

impl MessageQueues {
    pub(super) fn load(dir: &Path, library: &Library) -> Result<Self> {
        let path = dir.join(QUEUES_FILE);
        let mut by_session: HashMap<String, VecDeque<QueuedMessage>> = if path.try_exists()? {
            command::read_json(&path).context("无法读取待发消息队列")?
        } else {
            HashMap::new()
        };
        by_session.retain(|slug, queue| {
            !queue.is_empty() && library.sessions().any(|task| task.slug == *slug)
        });
        Ok(Self {
            dir: dir.to_path_buf(),
            by_session,
        })
    }

    pub fn get(&self, slug: &str) -> Option<&VecDeque<QueuedMessage>> {
        self.by_session.get(slug)
    }

    pub fn replace(&mut self, slug: &str, queue: VecDeque<QueuedMessage>) -> Result<()> {
        let mut next = self.by_session.clone();
        if queue.is_empty() {
            next.remove(slug);
        } else {
            next.insert(slug.to_owned(), queue);
        }
        self.save(next)
    }

    pub fn remove_sessions(&mut self, slugs: &[&str]) -> Result<()> {
        if !slugs.iter().any(|slug| self.by_session.contains_key(*slug)) {
            return Ok(());
        }
        let mut next = self.by_session.clone();
        for slug in slugs {
            next.remove(*slug);
        }
        self.save(next)
    }

    fn save(&mut self, next: HashMap<String, VecDeque<QueuedMessage>>) -> Result<()> {
        save_json(&self.dir, QUEUES_FILE, &next).context("无法保存待发消息队列")?;
        self.by_session = next;
        Ok(())
    }
}
