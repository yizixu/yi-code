use super::{Group, PopupAction, PopupItem, Workspace, composer, history, notices};
use crate::ui::{t, tf};
use gpui::{
    Context, EntityInputHandler as _, Window,
    assets::IconName,
    component::input::{InlineToken, InlineTokenError, InputContent, TextareaState},
};
use std::ops::Range;

fn broadcast(name: &str) -> bool {
    matches!(name, "全体" | "所有人" | "讨论")
        || name.eq_ignore_ascii_case("all")
        || name.eq_ignore_ascii_case("everyone")
        || name.eq_ignore_ascii_case("discuss")
}

fn match_mention<'a>(group: &'a Group, body: &str) -> Option<&'a str> {
    if let Some(name) = history::mention(group, body) {
        return Some(name);
    }
    let rest = body.strip_prefix('@')?;
    ["all", "everyone", "discuss"]
        .into_iter()
        .filter(|name| {
            rest.get(..name.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(name))
                && rest[name.len()..]
                    .chars()
                    .next()
                    .is_none_or(char::is_whitespace)
        })
        .max_by_key(|name| name.len())
}

fn prefix<'a>(group: &'a Group, text: &str) -> impl Iterator<Item = (&'a str, Range<usize>)> {
    let mut rest = text.trim_start();
    std::iter::from_fn(move || {
        let name = match_mention(group, rest)?;
        let start = text.len() - rest.len();
        let tail = &rest[1 + name.len()..];
        let end = text.len() - tail.len() + usize::from(tail.starts_with(' '));
        rest = if broadcast(name) {
            ""
        } else {
            tail.trim_start()
        };
        Some((name, start..end))
    })
}

fn token(name: &str) -> InlineToken {
    InlineToken::new(name.to_owned(), format!("@{name} ")).with_label(format!("@{name}"))
}

pub(super) fn draft(group: &Group, text: &str) -> Result<InputContent, InlineTokenError> {
    let mut content = InputContent::new(text);
    for (name, range) in prefix(group, text) {
        if text[range.clone()].ends_with(' ') {
            content = content.with_token(range, token(name))?;
        }
    }
    Ok(content)
}

pub(super) fn mention_trigger(
    input: &TextareaState,
    w: &mut Window,
    cx: &mut Context<TextareaState>,
) -> Option<composer::Trigger> {
    if !input.selected_range().is_empty() || input.marked_text_range(w, cx).is_some() {
        return None;
    }
    let text = input.value();
    let before = &text[..input.cursor()];
    let (head, query) = before.rsplit_once('@')?;
    if query.contains(char::is_whitespace)
        || (!head.is_empty() && !head.ends_with(char::is_whitespace))
    {
        return None;
    }
    Some(composer::Trigger {
        kind: composer::TriggerKind::Mention,
        range: head.len()..before.len(),
        query: query.to_owned(),
    })
}

pub(in crate::ui::acp_chat) fn mention_items(
    group: &Group,
    text: &str,
    trigger: &composer::Trigger,
) -> Vec<PopupItem> {
    let Some(before) = text.get(..trigger.range.start) else {
        return Vec::new();
    };
    let selected = prefix(group, before)
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    let query = trigger.query.to_lowercase();
    let all_label = t("all", "全体");
    let discuss_label = t("discuss", "讨论");
    group
        .members
        .iter()
        .map(|m| {
            let badge = (group.host.as_ref() == Some(&m.slug)).then(|| t("Host", "主持人"));
            (m.name.as_str(), "", IconName::Bot, badge, &[][..])
        })
        .chain([
            (
                all_label,
                t("All members reply in parallel", "所有成员并行回复"),
                IconName::MessageSquare,
                None,
                &["all", "everyone", "全体", "所有人"][..],
            ),
            (
                discuss_label,
                t("Members reply sequentially", "成员按顺序回复"),
                IconName::MessageSquare,
                None,
                &["discuss", "讨论"][..],
            ),
        ])
        .filter(|(name, _, _, _, aliases)| {
            let already_selected = selected.contains(name)
                || aliases
                    .iter()
                    .any(|alias| selected.iter().any(|sel| sel.eq_ignore_ascii_case(alias)));
            let matches_query = name.to_lowercase().contains(&query)
                || aliases
                    .iter()
                    .any(|alias| alias.to_lowercase().contains(&query));
            !already_selected && matches_query
        })
        .map(|(name, detail, icon, badge, _)| PopupItem {
            label: format!("@{name}"),
            detail: detail.into(),
            badge,
            icon,
            action: PopupAction::GroupMention(name.into()),
        })
        .collect()
}

impl Workspace {
    pub(in crate::ui::acp_chat) fn apply_group_mention(
        &mut self,
        trigger: composer::Trigger,
        name: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, group)) = self
            .view
            .library
            .active_group()
            .and_then(|id| self.view.library.group(id))
        else {
            return;
        };
        let result = self.groups.input.update(cx, |input, cx| {
            if mention_trigger(input, w, cx).as_ref() != Some(&trigger) {
                return Ok(());
            }
            let text = input.value();
            let before = &text[..trigger.range.start];
            let last = prefix(group, before).last();
            let end = last.as_ref().map_or(0, |(_, range)| range.end);
            let replace_all =
                broadcast(name) || last.as_ref().is_some_and(|(name, _)| broadcast(name));
            input.focus(w, cx);
            if before[end..].trim().is_empty() {
                let tail = &text[trigger.range.end..];
                let mut range = trigger.range;
                if replace_all {
                    range.start = 0;
                }
                if let Some((next, rest)) = prefix(group, tail).last()
                    && (broadcast(name) || broadcast(next))
                {
                    range.end += rest.end;
                }
                if !replace_all
                    && !before.ends_with(char::is_whitespace)
                    && let Some((previous, span)) = last
                {
                    input.replace_range_with_token(span, token(previous), w, cx)?;
                    range = range.start + 1..range.end + 1;
                }
                return input.replace_range_with_token(range, token(name), w, cx);
            }
            let end = before.len() - before[end..].trim_start().len();
            let start = if replace_all { 0 } else { end };
            input.set_selected_range(trigger.range, cx);
            input.replace_text_in_range(None, "", w, cx);
            input.replace_range_with_token(start..end, token(name), w, cx)?;
            let cursor = input.cursor() + before.len() - end;
            input.set_selected_range(cursor..cursor, cx);
            Ok(())
        });
        if let Err(error) = result {
            self.push_notice(
                notices::NoticeLevel::Error,
                tf!("Mention failed: {error}", "点名失败：{error}"),
                cx,
            );
        }
    }

    pub(super) fn select_mention_for_delete(
        &self,
        backward: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, group)) = self
            .view
            .library
            .active_group()
            .and_then(|id| self.view.library.group(id))
        else {
            return;
        };
        self.groups.input.update(cx, |input, cx| {
            if input.marked_text_range(w, cx).is_some() {
                return;
            }
            let selected = input.selected_range();
            let deletion = match (selected.is_empty(), backward) {
                (true, true) => selected.start.saturating_sub(1)..selected.start,
                (true, false) => selected.start..selected.start + 1,
                (false, _) => selected.clone(),
            };
            let mut expanded = selected.clone();
            for (_, range) in prefix(group, &input.value()) {
                if range.start < deletion.end
                    && range.end > deletion.start
                    && !input.tokens().iter().any(|span| span.range() == range)
                {
                    expanded.start = expanded.start.min(range.start);
                    expanded.end = expanded.end.max(range.end);
                }
            }
            if expanded != selected {
                input.set_selected_range(expanded, cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{GroupMember, Store};
    use gpui::ClipboardItem;
    use uuid::Uuid;

    #[gpui::test]
    fn mentions_are_single_editing_units(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui::init(cx);
            crate::ui::init(cx);
        });
        let root = tempfile::tempdir().unwrap();
        let unavailable = root.path().join("no-backend");
        std::fs::write(&unavailable, []).unwrap();
        let group = Group {
            id: Uuid::new_v4(),
            name: "协作".into(),
            members: ["秘书", "开发", "开发 助手"]
                .map(|name| GroupMember {
                    slug: GroupMember::new_slug(),
                    name: name.into(),
                })
                .into(),
            host: None,
        };
        let mut store = Store::open(root.path().join("library")).unwrap();
        store.library.projects[0].workspaces[0]
            .groups
            .push(group.clone());
        store.select_group(Some(group.id)).unwrap();
        let (workspace, cx) = cx.add_window_view(|w, cx| {
            let mut ws = Workspace::new(unavailable, w, cx);
            ws.error = None;
            ws.view.library = store.library;
            ws.restore_group_input(w, cx);
            ws
        });
        let input = workspace.read_with(cx, |ws, _| ws.groups.input.clone());
        let choose = |query: &str, keys: &str, cx: &mut gpui::VisualTestContext| {
            cx.simulate_input(query);
            cx.run_until_parked();
            workspace.read_with(cx, |ws, _| assert!(ws.chats.popup.is_open()));
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            workspace.read_with(cx, |ws, _| assert!(!ws.chats.popup.is_open()));
        };
        choose("@", "escape", cx);
        assert_eq!(input.read_with(cx, |input, _| input.value()), "@");
        choose("秘", "enter", cx);
        choose("@开", "down tab", cx);
        input.read_with(cx, |input, _| {
            assert_eq!(input.value(), "@秘书 @开发 助手 ");
            assert_eq!(input.cursor(), input.value().len());
            assert_eq!(input.tokens().len(), 2);
        });
        cx.simulate_keystrokes("backspace");
        workspace.read_with(cx, |ws, _| {
            assert_eq!(ws.ui_state.group_drafts[&group.id], "@秘书 ")
        });
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(input.read_with(cx, |input, _| input.tokens().len()), 2);
        cx.simulate_keystrokes("home delete end");
        cx.simulate_input("核对");
        assert_eq!(
            input.read_with(cx, |input, _| input.value()),
            "@开发 助手 核对"
        );
        cx.simulate_input("@讨");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| assert!(!ws.chats.popup.is_open()));
        cx.simulate_keystrokes("backspace backspace");
        choose(" @讨", "enter", cx);
        assert_eq!(
            input.read_with(cx, |input, _| input.value()),
            "@discuss 核对 "
        );
        choose("@全", "tab", cx);
        assert_eq!(input.read_with(cx, |input, _| input.value()), "@all 核对 ");
        cx.simulate_keystrokes("backspace home delete end");
        assert_eq!(input.read_with(cx, |input, _| input.value()), "核对");
        choose(" @秘", "tab", cx);
        assert_eq!(input.read_with(cx, |input, _| input.value()), "@秘书 核对 ");
        cx.simulate_keystrokes("home");
        choose("@讨", "enter", cx);
        assert_eq!(
            input.read_with(cx, |input, _| input.value()),
            "@discuss 核对 "
        );
        cx.simulate_keystrokes("ctrl-a");
        cx.simulate_input("@秘书@开");
        cx.run_until_parked();
        workspace.read_with(cx, |ws, _| assert!(!ws.chats.popup.is_open()));
        cx.simulate_keystrokes("ctrl-a");
        choose("@秘书 @开", "tab", cx);
        assert_eq!(
            input.read_with(cx, |input, _| input.value()),
            "@秘书 @开发 "
        );
        cx.simulate_input(" abc@example.com");
        workspace.read_with(cx, |ws, _| assert!(!ws.chats.popup.is_open()));
        cx.write_to_clipboard(ClipboardItem::new_string(
            "@开发 助手 @秘书 正文 @秘书".into(),
        ));
        cx.simulate_keystrokes("ctrl-a ctrl-v backspace");
        assert_eq!(
            input.read_with(cx, |input, _| input.value()),
            "@开发 助手 @秘书 正文 @秘"
        );
        cx.simulate_keystrokes("home delete delete");
        assert_eq!(input.read_with(cx, |input, _| input.value()), "正文 @秘");
    }
}
