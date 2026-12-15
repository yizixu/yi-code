use super::*;
use gpui::{assets::IconName as Asset, component::popover::Popover};
use std::collections::VecDeque;

const MAX_NOTICES: usize = 50;
const TOAST_DURATION: Duration = Duration::from_millis(3500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NoticeLevel {
    Success,
    Error,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NoticeFilter {
    #[default]
    All,
    Unread,
}

#[derive(Clone, Debug)]
pub(super) struct OperationNotice {
    pub(super) id: u64,
    pub(super) level: NoticeLevel,
    pub(super) message: String,
    pub(super) created_at: chrono::DateTime<chrono::Local>,
    pub(super) read: bool,
}

#[derive(Default)]
pub(super) struct NoticeCenter {
    next_id: u64,
    items: VecDeque<OperationNotice>,
    active_toast_id: Option<u64>,
    filter: NoticeFilter,
}

impl NoticeCenter {
    pub(super) fn push(&mut self, level: NoticeLevel, message: impl Into<String>) -> Option<u64> {
        let message = message.into().trim().to_owned();
        if message.is_empty() {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = self.next_id;
        self.items.push_front(OperationNotice {
            id,
            level,
            message,
            created_at: chrono::Local::now(),
            read: false,
        });
        while self.items.len() > MAX_NOTICES {
            self.items.pop_back();
        }
        self.active_toast_id = Some(id);
        Some(id)
    }

    pub(super) fn unread_count(&self) -> usize {
        self.items.iter().filter(|item| !item.read).count()
    }

    pub(super) fn has_unread_error(&self) -> bool {
        self.items
            .iter()
            .any(|item| !item.read && item.level == NoticeLevel::Error)
    }

    pub(super) fn mark_read(&mut self, id: u64) -> bool {
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        if item.read {
            return false;
        }
        item.read = true;
        if self.active_toast_id == Some(id) {
            self.active_toast_id = None;
        }
        true
    }

    pub(super) fn mark_all_read(&mut self) -> bool {
        let mut changed = false;
        for item in &mut self.items {
            if !item.read {
                item.read = true;
                changed = true;
            }
        }
        if self.active_toast_id.is_some() {
            self.active_toast_id = None;
            changed = true;
        }
        changed
    }

    pub(super) fn remove(&mut self, id: u64) -> bool {
        let Some(index) = self.items.iter().position(|item| item.id == id) else {
            return false;
        };
        self.items.remove(index);
        if self.active_toast_id == Some(id) {
            self.active_toast_id = None;
        }
        true
    }

    pub(super) fn clear(&mut self) -> bool {
        if self.items.is_empty() && self.active_toast_id.is_none() {
            return false;
        }
        self.items.clear();
        self.active_toast_id = None;
        true
    }

    pub(super) fn active_toast(&self) -> Option<&OperationNotice> {
        let id = self.active_toast_id?;
        self.items.iter().find(|item| item.id == id)
    }

    pub(super) fn dismiss_toast(&mut self, expected_id: Option<u64>) -> bool {
        let should_clear = match (self.active_toast_id, expected_id) {
            (Some(current), Some(expected)) => current == expected,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if should_clear {
            self.active_toast_id = None;
        }
        should_clear
    }

    pub(super) fn set_filter(&mut self, filter: NoticeFilter) -> bool {
        if self.filter == filter {
            return false;
        }
        self.filter = filter;
        true
    }

    fn visible_items(&self) -> Vec<OperationNotice> {
        self.items
            .iter()
            .filter(|item| match self.filter {
                NoticeFilter::All => true,
                NoticeFilter::Unread => !item.read,
            })
            .cloned()
            .collect()
    }
}

fn format_notice_time(time: chrono::DateTime<chrono::Local>) -> String {
    let today = chrono::Local::now().date_naive();
    if time.date_naive() == today {
        time.format("%H:%M:%S").to_string()
    } else {
        time.format("%m-%d %H:%M").to_string()
    }
}

fn level_visual(level: NoticeLevel, surfaces: &Surfaces, cx: &App) -> (Asset, Hsla) {
    match level {
        NoticeLevel::Success => (Asset::CircleCheck, surfaces.positive_badge_fg),
        NoticeLevel::Error => (Asset::CircleAlert, cx.theme().danger),
    }
}

impl Workspace {
    pub(super) fn push_notice(
        &mut self,
        level: NoticeLevel,
        message: impl Into<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.notices.push(level, message) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_DURATION).await;
            let _ = this.update(cx, |s, cx| {
                if s.notices.dismiss_toast(Some(id)) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn titlebar_notices_button(&self, surfaces: &Surfaces, cx: &Context<Self>) -> Div {
        let unread = self.notices.unread_count();
        let has_unread = unread > 0;
        let dot_color = if self.notices.has_unread_error() {
            cx.theme().danger
        } else {
            cx.theme().ring
        };
        let theme = cx.theme();
        let popover_bg = theme.popover;
        let line = surfaces.line;
        let shadow = Surfaces::pane_shadow(cx);
        let weak_open = cx.weak_entity();
        let weak_content = cx.weak_entity();

        let trigger = Button::new("operation-notices-trigger")
            .ghost()
            .size(px(32.))
            .rounded(px(9.))
            .icon(Asset::Bell)
            .accessibility_label(if has_unread {
                format!("操作通知（{unread} 条未读）")
            } else {
                "操作通知".into()
            })
            .tooltip(if has_unread {
                format!("操作通知（{unread} 条未读）")
            } else {
                "操作通知".into()
            });

        let popover = Popover::new("operation-notices-popover")
            .anchor(Anchor::TopRight)
            .offset(px(6.))
            .p_0()
            .w(px(356.))
            .bg(popover_bg)
            .rounded(px(14.))
            .border_1()
            .border_color(line)
            .shadow(shadow)
            .on_open_change(move |open, _, cx| {
                if *open {
                    let _ = weak_open.update(cx, |s, cx| {
                        if s.notices.dismiss_toast(None) {
                            cx.notify();
                        }
                    });
                }
            })
            .trigger(trigger)
            .content(move |_, window, cx| {
                if let Some(workspace) = weak_content.upgrade() {
                    let max_body_h =
                        (f32::from(window.viewport_size().height) - 180.).clamp(160., 380.);
                    workspace
                        .read(cx)
                        .notices_popover_panel(weak_content.clone(), max_body_h, cx)
                } else {
                    div()
                }
            });

        div()
            .relative()
            .flex_shrink_0()
            .child(popover)
            .when(has_unread, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(4.))
                        .right(px(4.))
                        .size(px(6.))
                        .rounded_full()
                        .bg(dot_color),
                )
            })
    }

    pub(super) fn notification_toast(
        &self,
        surfaces: &Surfaces,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let item = self.notices.active_toast()?;
        let theme = cx.theme();
        let (icon, icon_color) = level_visual(item.level, surfaces, cx);
        let border = match item.level {
            NoticeLevel::Error => theme.danger.opacity(0.45),
            NoticeLevel::Success => surfaces.accent_edge,
        };
        let toast_id = item.id;
        let message = item.message.clone();
        let tip = item.message.clone();
        Some(
            row()
                .id(("operation-notice-toast", toast_id))
                .role(Role::Group)
                .aria_label(message.clone())
                .absolute()
                .top(px(10.))
                .right(px(14.))
                .max_w(px(300.))
                .h(px(34.))
                .px_2p5()
                .gap_2()
                .rounded(px(10.))
                .bg(surfaces.floating)
                .border_1()
                .border_color(border)
                .shadow(Surfaces::pane_shadow(cx))
                .cursor_pointer()
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .on_click(cx.listener(move |s, _, _, cx| {
                    let changed =
                        s.notices.mark_read(toast_id) | s.notices.dismiss_toast(Some(toast_id));
                    if changed {
                        cx.notify();
                    }
                }))
                .child(
                    Icon::new(icon)
                        .with_size(px(14.))
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme.foreground)
                        .truncate()
                        .child(message),
                )
                .child(
                    Button::new(("dismiss-notice-toast", toast_id))
                        .ghost()
                        .xsmall()
                        .size(px(18.))
                        .p_0()
                        .rounded(px(5.))
                        .flex_shrink_0()
                        .icon(
                            Icon::new(Asset::Close)
                                .with_size(px(11.))
                                .text_color(surfaces.sub),
                        )
                        .accessibility_label("关闭提示")
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            if s.notices.dismiss_toast(Some(toast_id)) {
                                cx.notify();
                            }
                        })),
                )
                .with_animation(
                    ("operation-notice-toast-enter", toast_id),
                    Animation::new(Duration::from_millis(200)),
                    |el, t| {
                        let ease = 1. - (1. - t).powi(3);
                        el.top(px(2. + 8. * ease)).opacity(ease)
                    },
                )
                .into_any_element(),
        )
    }

    fn notices_popover_panel(&self, weak: WeakEntity<Self>, max_body_h: f32, cx: &App) -> Div {
        let surfaces = Surfaces::for_mode(self.settings.appearance.frosted_glass, cx);
        let theme = cx.theme();
        let total = self.notices.items.len();
        let unread = self.notices.unread_count();
        let filter = self.notices.filter;
        let visible = self.notices.visible_items();

        let weak_mark_all = weak.clone();
        let weak_clear = weak.clone();
        let header = row()
            .w_full()
            .px_3()
            .py_2p5()
            .justify_between()
            .gap_2()
            .child(
                row()
                    .gap_1p5()
                    .min_w_0()
                    .child(
                        Icon::new(Asset::Bell)
                            .with_size(px(14.))
                            .text_color(theme.ring)
                            .flex_shrink_0(),
                    )
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.foreground)
                            .child("操作通知"),
                    )
                    .when(unread > 0, |r| {
                        r.child(
                            div()
                                .px_1p5()
                                .py(px(1.))
                                .rounded_full()
                                .bg(surfaces.tint)
                                .border_1()
                                .border_color(surfaces.accent_edge)
                                .text_size(px(10.))
                                .line_height(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme.ring)
                                .child(format!("{unread} 未读")),
                        )
                    }),
            )
            .child(
                row()
                    .gap_1()
                    .flex_shrink_0()
                    .when(unread > 0, |r| {
                        r.child(
                            Button::new("notices-mark-all-read")
                                .ghost()
                                .xsmall()
                                .rounded(px(7.))
                                .label("全部已读")
                                .accessibility_label("全部标记为已读")
                                .tooltip("全部标记为已读")
                                .on_click(move |_, _, cx| {
                                    let _ = weak_mark_all.update(cx, |s, cx| {
                                        if s.notices.mark_all_read() {
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    })
                    .when(total > 0, |r| {
                        r.child(
                            Button::new("notices-clear-all")
                                .ghost()
                                .xsmall()
                                .rounded(px(7.))
                                .label("清空")
                                .accessibility_label("清空全部通知")
                                .tooltip("清空全部通知")
                                .on_click(move |_, _, cx| {
                                    let _ = weak_clear.update(cx, |s, cx| {
                                        if s.notices.clear() {
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                    }),
            );

        let filter_tab = |id: &'static str, label: String, target: NoticeFilter| {
            let active = filter == target;
            let weak_tab = weak.clone();
            Button::new(id)
                .ghost()
                .xsmall()
                .h(px(24.))
                .px_2()
                .rounded(px(7.))
                .border_1()
                .border_color(if active {
                    surfaces.accent_edge
                } else {
                    transparent_black()
                })
                .when(active, |b| b.bg(surfaces.tint))
                .child(
                    div()
                        .text_xs()
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            theme.foreground
                        } else {
                            surfaces.sub
                        })
                        .child(label),
                )
                .on_click(move |_, _, cx| {
                    let _ = weak_tab.update(cx, |s, cx| {
                        if s.notices.set_filter(target) {
                            cx.notify();
                        }
                    });
                })
        };

        let body = if visible.is_empty() {
            let (empty_icon, empty_text) = if total > 0 && filter == NoticeFilter::Unread {
                (Asset::CircleCheck, "暂无未读通知")
            } else {
                (Asset::Bell, "暂无操作通知")
            };
            col()
                .w_full()
                .py_8()
                .px_4()
                .items_center()
                .justify_center()
                .gap_2()
                .child(
                    Icon::new(empty_icon)
                        .with_size(px(20.))
                        .text_color(surfaces.mut_fg),
                )
                .child(div().text_xs().text_color(surfaces.sub).child(empty_text))
        } else {
            col()
                .w_full()
                .p_2()
                .gap_1p5()
                .children(visible.into_iter().map(|item| {
                    let (icon, icon_color) = level_visual(item.level, &surfaces, cx);
                    let id = item.id;
                    let is_unread = !item.read;
                    let time_text = format_notice_time(item.created_at);
                    let weak_read = weak.clone();
                    let weak_remove = weak.clone();
                    let card_bg = if is_unread {
                        if item.level == NoticeLevel::Error {
                            theme.danger.opacity(0.10)
                        } else {
                            surfaces.tint
                        }
                    } else {
                        surfaces.over.opacity(0.35)
                    };
                    let card_border = if is_unread {
                        if item.level == NoticeLevel::Error {
                            theme.danger.opacity(0.35)
                        } else {
                            surfaces.accent_edge
                        }
                    } else {
                        surfaces.line.opacity(0.65)
                    };
                    let hover_bg = if is_unread {
                        card_bg.blend(surfaces.over.opacity(0.35))
                    } else {
                        surfaces.over.opacity(0.55)
                    };

                    row()
                        .id(("operation-notice-item", id))
                        .role(Role::Group)
                        .aria_label(item.message.clone())
                        .w_full()
                        .items_start()
                        .gap_2()
                        .px_2p5()
                        .py_2()
                        .rounded(px(10.))
                        .bg(card_bg)
                        .border_1()
                        .border_color(card_border)
                        .hover(move |s| s.bg(hover_bg))
                        .when(is_unread, |r| {
                            r.cursor_pointer()
                                .tooltip(|w, cx| Tooltip::new("点击标记已读").build(w, cx))
                                .on_click(move |_, _, cx| {
                                    let _ = weak_read.update(cx, |s, cx| {
                                        if s.notices.mark_read(id) {
                                            cx.notify();
                                        }
                                    });
                                })
                        })
                        .child(div().pt(px(2.)).flex_shrink_0().child(
                            Icon::new(icon).with_size(px(14.)).text_color(if is_unread {
                                icon_color
                            } else {
                                icon_color.opacity(0.6)
                            }),
                        ))
                        .child(
                            col()
                                .flex_1()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    div()
                                        .w_full()
                                        .text_xs()
                                        .line_height(px(17.))
                                        .whitespace_normal()
                                        .font_weight(if is_unread {
                                            FontWeight::MEDIUM
                                        } else {
                                            FontWeight::NORMAL
                                        })
                                        .text_color(if is_unread {
                                            theme.foreground
                                        } else {
                                            surfaces.sub
                                        })
                                        .child(item.message),
                                )
                                .child(
                                    row()
                                        .gap_2()
                                        .items_center()
                                        .child(
                                            div()
                                                .text_size(px(10.))
                                                .font_weight(if is_unread {
                                                    FontWeight::SEMIBOLD
                                                } else {
                                                    FontWeight::NORMAL
                                                })
                                                .text_color(if is_unread {
                                                    if item.level == NoticeLevel::Error {
                                                        theme.danger
                                                    } else {
                                                        theme.ring
                                                    }
                                                } else {
                                                    surfaces.mut_fg
                                                })
                                                .child(if is_unread { "未读" } else { "已读" }),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(10.))
                                                .text_color(surfaces.mut_fg)
                                                .child(time_text),
                                        ),
                                ),
                        )
                        .child(
                            Button::new(("remove-notice-item", id))
                                .ghost()
                                .xsmall()
                                .size(px(20.))
                                .p_0()
                                .rounded(px(6.))
                                .flex_shrink_0()
                                .icon(
                                    Icon::new(Asset::Close)
                                        .with_size(px(11.))
                                        .text_color(surfaces.mut_fg),
                                )
                                .accessibility_label("删除此通知")
                                .tooltip("删除此通知")
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let _ = weak_remove.update(cx, |s, cx| {
                                        if s.notices.remove(id) {
                                            cx.notify();
                                        }
                                    });
                                }),
                        )
                }))
        };

        col()
            .w_full()
            .child(header)
            .when(total > 0, |c| {
                c.child(
                    row()
                        .w_full()
                        .px_3()
                        .pb_2()
                        .gap_1()
                        .child(filter_tab(
                            "notices-filter-all",
                            format!("全部 ({total})"),
                            NoticeFilter::All,
                        ))
                        .child(filter_tab(
                            "notices-filter-unread",
                            format!("未读 ({unread})"),
                            NoticeFilter::Unread,
                        )),
                )
            })
            .child(div().h(px(1.)).bg(surfaces.line))
            .child(
                scroll_edges::VerticalScroll::new(body.id("operation-notices-scroll"))
                    .max_h(px(max_body_h))
                    .scrollbar(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn notice_center_tracks_unread_read_and_cap() {
        let mut center = NoticeCenter::default();
        assert_eq!(center.push(NoticeLevel::Success, "   "), None);
        assert_eq!(center.unread_count(), 0);

        let first = center.push(NoticeLevel::Success, "会话已删除").unwrap();
        let second = center.push(NoticeLevel::Error, "推送失败").unwrap();
        assert_eq!(center.unread_count(), 2);
        assert_eq!(center.active_toast().map(|n| n.id), Some(second));

        assert!(center.mark_read(first));
        assert!(!center.mark_read(first));
        assert_eq!(center.unread_count(), 1);
        assert_eq!(center.active_toast().map(|n| n.id), Some(second));

        assert!(!center.dismiss_toast(Some(first)));
        assert!(center.dismiss_toast(Some(second)));
        assert!(center.active_toast().is_none());

        assert!(center.mark_all_read());
        assert_eq!(center.unread_count(), 0);

        for i in 0..(MAX_NOTICES + 10) {
            center.push(NoticeLevel::Success, format!("notice-{i}"));
        }
        assert_eq!(center.items.len(), MAX_NOTICES);
        assert_eq!(center.items.front().unwrap().message, "notice-59");

        assert!(center.clear());
        assert!(center.items.is_empty());
        assert_eq!(center.unread_count(), 0);
    }

    #[::core::prelude::v1::test]
    fn notice_center_filters_unread_items() {
        let mut center = NoticeCenter::default();
        let a = center.push(NoticeLevel::Success, "工作区已更新").unwrap();
        let b = center.push(NoticeLevel::Success, "已提交").unwrap();
        center.mark_read(a);

        assert_eq!(center.visible_items().len(), 2);
        assert!(center.set_filter(NoticeFilter::Unread));
        let unread_only = center.visible_items();
        assert_eq!(unread_only.len(), 1);
        assert_eq!(unread_only[0].id, b);
    }
}
