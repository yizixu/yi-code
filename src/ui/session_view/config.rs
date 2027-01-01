use super::*;
use crate::session_config::{Config, SelectConfig};
use agent_client_protocol::v1::schema::{SessionConfigOptionCategory, SessionConfigSelectOption};

#[derive(Default)]
pub(in crate::ui) struct SessionConfig {
    pub slots: Config,
    loading: Option<Task<()>>,
    pub error: Option<String>,
}

#[derive(Deserialize)]
struct Slot {
    key: String,
    category: SessionConfigOptionCategory,
    current: String,
    options: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    value: String,
    label: String,
}

fn decode_config(value: Value) -> anyhow::Result<Config> {
    let mut config = Config::default();
    for slot in serde_json::from_value::<Vec<Slot>>(value)? {
        let target = match slot.category {
            SessionConfigOptionCategory::Model => &mut config.models,
            SessionConfigOptionCategory::ThoughtLevel => &mut config.thoughts,
            SessionConfigOptionCategory::Speed => &mut config.speeds,
            SessionConfigOptionCategory::Mode => &mut config.modes,
            _ => continue,
        };
        *target = Some(Arc::new(SelectConfig {
            id: slot.key.into(),
            category: slot.category,
            current: slot.current.into(),
            choices: slot
                .options
                .into_iter()
                .map(|choice| SessionConfigSelectOption::new(choice.value, choice.label))
                .collect(),
        }));
    }
    Ok(config)
}

impl SessionView {
    pub(super) fn cancel_config_load(&mut self) {
        self.config.loading = None;
    }

    pub(super) fn load_config(&mut self, cx: &mut Context<Self>) {
        self.config = SessionConfig::default();
        if self.snapshot.config_revision == 0 {
            return;
        }
        let client = self.client.clone();
        let id = self.snapshot.session_id.clone();
        let query = cx.background_executor().spawn(async move {
            let action = Session::Show { id };
            let mut details = client.call_connected(cli::Command::Session { action })?;
            decode_config(details["config"].take())
        });
        // 替换任务会取消旧目录的回写，切换模型后以新目录为准。
        self.config.loading = Some(cx.spawn(async move |this, cx| {
            let result = query.await;
            let _ = this.update(cx, |view, cx| {
                view.config.loading = None;
                match result {
                    Ok(slots) => view.config.slots = slots,
                    Err(error) => {
                        view.config.error = Some(tf!(
                            "Failed to load session config: {error:#}",
                            "读取会话配置失败：{error:#}"
                        ));
                    }
                }
                cx.emit(SessionUpdated {
                    refresh_list: false,
                });
                cx.notify();
            });
        }));
    }
}
