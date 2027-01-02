//! One replaceable snapshot per subscriber. A slow frontend never blocks the host.
use async_channel::Sender;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc, time::Duration};

pub const UPDATE_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Default)]
pub struct Subscriptions {
    feeds: HashMap<Topic, Feed>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Topic {
    Session { slug: String, history: bool },
    Group { id: uuid::Uuid },
    List(ListScope),
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum ListScope {
    Directory,
    Workspace { id: String, archived: bool },
    All,
}

struct Feed {
    latest: Arc<Value>,
    clients: Vec<Sender<Arc<Value>>>,
}

impl Feed {
    fn publish(&mut self, snapshot: Value) {
        if *self.latest == snapshot {
            return;
        }
        self.latest = Arc::new(snapshot);
        self.clients
            .retain(|client| client.force_send(self.latest.clone()).is_ok());
    }
}

impl Subscriptions {
    /// Register in the same host turn that reads the initial snapshot. Existing
    /// subscribers may still be waiting for a scheduled update of this session.
    pub fn subscribe(&mut self, topic: Topic, client: Sender<Arc<Value>>, initial: Value) -> Value {
        let feed = self.feeds.entry(topic).or_insert_with(|| Feed {
            latest: Arc::new(Value::Null),
            clients: Vec::new(),
        });
        feed.publish(initial);
        feed.clients.retain(|client| !client.is_closed());
        feed.clients.push(client);
        (*feed.latest).clone()
    }

    pub fn is_empty(&self) -> bool {
        self.feeds.is_empty()
    }

    pub fn prune(&mut self) {
        self.feeds.retain(|_, feed| {
            feed.clients.retain(|client| !client.is_closed());
            !feed.clients.is_empty()
        });
    }

    pub fn publish(&mut self, snapshot: impl Fn(&Topic) -> Option<Value>) {
        self.prune();
        self.feeds.retain(|topic, feed| {
            let Some(next) = snapshot(topic) else {
                return false;
            };
            feed.publish(next);
            !feed.clients.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn joining_during_an_update_keeps_both_clients_current() {
        let mut watches = Subscriptions::default();
        let topic = Topic::Session {
            slug: "a".into(),
            history: false,
        };
        let (a, slow) = async_channel::bounded(1);
        let (b, fast) = async_channel::bounded(1);
        assert_eq!(watches.subscribe(topic.clone(), a, json!(1)), 1);
        assert_eq!(watches.subscribe(topic, b, json!(2)), 2);
        assert_eq!(*slow.try_recv().unwrap(), 2);
        watches.publish(|_| Some(json!(2)));
        assert!(fast.is_empty() && slow.is_empty());
        for version in 3..=10 {
            watches.publish(|_| Some(json!(version)));
            assert_eq!(*fast.try_recv().unwrap(), version);
        }
        assert_eq!(*slow.try_recv().unwrap(), 10);
        drop(slow);
        assert!(!watches.is_empty());
        watches.publish(|_| None);
        assert!(fast.is_closed() && watches.is_empty());
    }
}
