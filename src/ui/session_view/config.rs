use super::*;
use gpui::assets::IconName as Asset;

#[derive(Default)]
pub(super) struct SessionConfig {
    slots: Vec<Arc<Slot>>,
    loading: Option<Task<()>>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct Slot {
    key: String,
    category: String,
    current: String,
    options: Vec<Choice>,
}

#[derive(Deserialize)]
struct Choice {
    value: String,
    label: String,
}

impl SessionView {
    pub(super) fn cancel_config_load(&mut self) {
        self.config.loading = None;
    }

    pub(super) fn load_config(&mut self, cx: &mut Context<Self>) {
        if self.snapshot.config_revision == 0 {
            self.config = SessionConfig::default();
            return;
        }
        let client = self.client.clone();
        let id = self.snapshot.session_id.clone();
        let query = cx.background_executor().spawn(async move {
            let action = Session::Show { id };
            let mut details = client.call_connected(cli::Command::Session { action })?;
            let slots: Vec<Slot> = serde_json::from_value(details["config"].take())?;
            anyhow::Ok(slots.into_iter().map(Arc::new).collect())
        });
        self.config.error = None;
        // 替换任务会取消旧目录的回写，切换模型后以新目录为准。
        self.config.loading = Some(cx.spawn(async move |this, cx| {
            let result = query.await;
            let _ = this.update(cx, |view, cx| {
                view.config.loading = None;
                match result {
                    Ok(slots) => view.config.slots = slots,
                    Err(error) => {
                        view.config.slots.clear();
                        view.config.error = Some(tf!(
                            "Failed to load session config: {error:#}",
                            "读取会话配置失败：{error:#}"
                        ));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn can_edit_config(&self) -> bool {
        self.connected && !self.busy && self.snapshot.configurable && self.config.loading.is_none()
    }

    pub(super) fn config_buttons(&self, cx: &Context<Self>) -> Vec<AnyElement> {
        if let Some(error) = &self.config.error {
            return vec![
                Button::new("retry-config")
                    .small()
                    .label(t("Reload config", "重新读取配置"))
                    .tooltip(error.clone())
                    .disabled(!self.connected)
                    .on_click(cx.listener(|view, _, _, cx| view.load_config(cx)))
                    .into_any_element(),
            ];
        }
        self.config
            .slots
            .iter()
            .filter_map(|slot| self.config_menu(slot, cx))
            .collect()
    }

    fn config_menu(&self, slot: &Arc<Slot>, cx: &Context<Self>) -> Option<AnyElement> {
        let (title, icon, width) = match slot.category.as_str() {
            "model" => (t("Model", "模型"), Asset::Bot, 180.),
            "thought_level" => (t("Reasoning", "思考强度"), Asset::Brain, 100.),
            "speed" => (t("Speed", "速度"), Asset::Zap, 100.),
            _ => return None,
        };
        let current = slot
            .options
            .iter()
            .find(|c| c.value == slot.current)
            .map_or(slot.current.as_str(), |c| c.label.as_str());
        let current = if current.is_empty() { title } else { current };
        let label = tf!("{title}: {current}", "{title}：{current}");
        let button = Button::new(title)
            .small()
            .ghost()
            .icon(icon)
            .child(div().max_w(px(width)).truncate().child(current.to_owned()))
            .accessibility_label(label.clone())
            .tooltip(label)
            .dropdown_caret(true);
        if !self.can_edit_config() || slot.options.is_empty() {
            return Some(button.disabled(true).into_any_element());
        }
        let weak = cx.weak_entity();
        let slot = slot.clone();
        Some(
            button
                .dropdown_menu_with_anchor(Anchor::BottomLeft, move |mut menu, _, _| {
                    menu = menu.scrollable(true).max_h(px(320.));
                    for choice in &slot.options {
                        let weak = weak.clone();
                        let value = choice.value.clone();
                        let slot = slot.clone();
                        menu = menu.item(
                            PopupMenuItem::new(choice.label.clone())
                                .checked(value == slot.current)
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |view, cx| {
                                        view.select_config(title, &slot, &value, window, cx);
                                    });
                                }),
                        );
                    }
                    menu
                })
                .into_any_element(),
        )
    }

    fn select_config(
        &mut self,
        title: &str,
        slot: &Arc<Slot>,
        value: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        // 菜单打开期间，其他前端可能已切换模型并替换整组选项。
        if !self.can_edit_config()
            || value == slot.current
            || !self.config.slots.iter().any(|s| Arc::ptr_eq(s, slot))
        {
            return;
        }
        let action = Session::Config {
            id: self.snapshot.session_id.clone(),
            options: cli::ConfigOptions::single(slot.key.clone(), value.to_owned()),
        };
        self.execute(
            tf!("Switch {title}", "切换{title}").into(),
            action,
            window,
            cx,
        );
    }
}
