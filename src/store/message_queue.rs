use super::*;
use std::collections::{HashMap, VecDeque};
mod callbacks;
pub use callbacks::{CallbackRequest, Completion, TaskState};

const QUEUES_FILE: &str = "queued-messages.json";

#[derive(Clone, Serialize, Deserialize)]
pub struct QueuedMessage {
    pub id: Uuid,
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub notification: bool,
    #[serde(flatten)]
    pub attachments: crate::attachment::Attachments,
}

pub struct MessageQueues {
    dir: PathBuf,
    state: QueueState,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct QueueState {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    callbacks: Vec<callbacks::Batch>,
    #[serde(flatten)]
    by_session: HashMap<String, VecDeque<QueuedMessage>>,
}

impl MessageQueues {
    pub(super) fn load(dir: &Path, library: &Library) -> Result<Self> {
        let path = dir.join(QUEUES_FILE);
        let mut state: QueueState = if path.try_exists()? {
            command::read_json(&path).context("无法读取待发消息队列")?
        } else {
            QueueState::default()
        };
        state.by_session.retain(|slug, queue| {
            !queue.is_empty() && library.sessions().any(|task| task.slug == *slug)
        });
        state
            .callbacks
            .retain(|batch| library.session_workspace(&batch.source).is_some());
        Ok(Self {
            dir: dir.to_path_buf(),
            state,
        })
    }

    pub fn get(&self, slug: &str) -> Option<&VecDeque<QueuedMessage>> {
        self.state.by_session.get(slug)
    }

    pub fn replace(&mut self, slug: &str, queue: VecDeque<QueuedMessage>) -> Result<()> {
        let mut next = self.state.clone();
        if queue.is_empty() {
            next.by_session.remove(slug);
        } else {
            next.by_session.insert(slug.to_owned(), queue);
        }
        self.save(next)
    }

    pub fn remove_sessions(&mut self, slugs: &[&str]) -> Result<()> {
        if !slugs.iter().any(|slug| {
            self.get(slug).is_some() || self.awaiting_callbacks(slug) || self.has_target(slug)
        }) {
            return Ok(());
        }
        let mut next = self.state.clone();
        for slug in slugs {
            next.by_session.remove(*slug);
            next.callbacks.retain(|batch| batch.source != *slug);
            next.cancel_target(slug);
        }
        next.publish_ready();
        self.save(next)
    }

    fn save(&mut self, next: QueueState) -> Result<()> {
        save_json(&self.dir, QUEUES_FILE, &next).context("无法保存待发消息队列")?;
        self.state = next;
        Ok(())
    }
}
