use super::{Branch, Entry, Kind, Step};
use crate::ui::{t, tf};
use std::collections::HashMap;
use tree_sitter::Node;
use yi_session::short;

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    std::iter::successors(node.named_child(0), Node::next_named_sibling).filter(|n| !n.is_extra())
}

fn text<'s>(node: Node<'_>, source: &'s str) -> &'s str {
    &source[node.byte_range()]
}

fn title(raw: &str) -> String {
    short(
        &raw.split_whitespace()
            .take(37)
            .collect::<Vec<_>>()
            .join(" "),
        36,
    )
}

fn declaration(node: Node<'_>) -> bool {
    matches!(
        node.kind(),
        "function_item"
            | "function_declaration"
            | "method_declaration"
            | "function_definition"
            | "method_definition"
            | "arrow_function"
            | "function_expression"
    )
}

fn name(node: Node<'_>) -> Option<Node<'_>> {
    if let Some(named) = node.child_by_field_name("name") {
        return Some(named);
    }
    let parent = node.parent()?;
    match parent.kind() {
        "variable_declarator" => parent.child_by_field_name("name"),
        "assignment_expression" => parent.child_by_field_name("left"),
        "pair" => parent.child_by_field_name("key"),
        _ => None,
    }
}

fn action(
    attribute: Node<'_>,
    event: &str,
    handler: Node<'_>,
    source: &str,
) -> Option<(String, String)> {
    let verb = match event {
        "onClick" | "onPress" => t("Click", "点击"),
        "onSubmit" => t("Submit", "提交"),
        _ => return None,
    };
    let tag = attribute.parent()?;
    let caption = children(tag)
        .find_map(|item| {
            if item.kind() == "jsx_attribute"
                && matches!(
                    text(item.named_child(0)?, source),
                    "aria-label" | "label" | "title" | "accessibilityLabel"
                )
            {
                let value = item.named_child(1)?;
                return (value.kind() == "string")
                    .then(|| text(value, source).trim_matches(['"', '\'']));
            }
            None
        })
        .or_else(|| {
            let element = tag.parent()?;
            if element.kind() != "jsx_element" || tag.kind() != "jsx_opening_element" {
                return None;
            }
            children(element)
                .find(|item| item.kind() == "jsx_text")
                .map(|item| text(item, source).trim())
        });
    let caption = match caption.filter(|s| !s.is_empty()) {
        Some(value) => title(value),
        None if handler.kind() == "identifier" => title(text(handler, source)),
        None => return Some((event.into(), event.into())),
    };
    let label = tf!("{verb} {caption}", "{verb}「{caption}」");
    Some((caption, label))
}

pub(super) fn entries(root: Node<'_>, source: &str) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut events = HashMap::new();
    let mut pending = vec![root];
    while let Some(node) = pending.pop() {
        if node.kind() == "mod_item"
            && node
                .child_by_field_name("name")
                .is_some_and(|n| text(n, source) == "tests")
        {
            continue;
        }
        if node.kind() == "jsx_attribute"
            && let Some(key) = node.named_child(0)
            && let Some(handler) = node.named_child(1).and_then(|value| value.named_child(0))
            && let Some((caption, label)) = action(node, text(key, source), handler, source)
        {
            if handler.kind() == "identifier" {
                events.insert(text(handler, source), (caption, label));
            } else if let Some(body) = handler.child_by_field_name("body")
                && let Some(mut entry) = build_entry(
                    body,
                    source,
                    text(key, source),
                    handler.start_position().row + 1,
                )
            {
                entry.event = Some(caption);
                entry.nodes[0].label = label;
                entries.push(entry);
            }
        }
        if declaration(node)
            && let Some(id) = name(node)
            && let Some(body) = node.child_by_field_name("body")
            && let Some(entry) =
                build_entry(body, source, text(id, source), id.start_position().row + 1)
        {
            entries.push(entry);
        }
        pending.extend(
            node.named_children(&mut node.walk())
                .filter(|n| n.named_child_count() > 0 && !n.is_extra()),
        );
    }
    for entry in &mut entries {
        if let Some((caption, label)) = events.get(entry.name.as_str()) {
            entry.event = Some(caption.clone());
            entry.nodes[0].label = label.clone();
        }
    }
    entries
}

fn build_entry(body: Node<'_>, source: &str, name: &str, line: usize) -> Option<Entry> {
    if body.has_error() {
        return None;
    }
    let mut flow = Flow {
        source,
        nodes: Vec::new(),
        calls: Vec::new(),
        pending: Vec::new(),
    };
    let name = title(name);
    flow.emit(Kind::Terminal, name.clone());
    flow.visit(body, 0);
    if flow.nodes.len() == 1 {
        return None;
    }
    if !flow.pending.is_empty() {
        flow.emit(Kind::Terminal, t("End", "结束").into());
    }
    Some(Entry {
        name,
        line,
        nodes: flow.nodes,
        calls: flow.calls,
        event: None,
    })
}

// Pending exits connect to the next statement. A return clears only its own path.
struct Flow<'s> {
    source: &'s str,
    nodes: Vec<Step>,
    calls: Vec<String>,
    pending: Vec<(usize, String)>,
}

impl Flow<'_> {
    fn record_call(&mut self, mut node: Node<'_>) {
        while matches!(
            node.kind(),
            "parenthesized_expression"
                | "unary_expression"
                | "not_operator"
                | "await_expression"
                | "await"
                | "try_expression"
                | "expression_list"
                | "let_condition"
        ) {
            let Some(child) = node
                .child_by_field_name("value")
                .or_else(|| node.named_child(0))
            else {
                return;
            };
            node = child;
        }
        let target = match node.kind() {
            "call_expression" | "call" => node.child_by_field_name("function"),
            "method_invocation" => node.child_by_field_name("name"),
            _ => None,
        };
        let Some(target) = target else { return };
        let callee = text(target, self.source);
        let symbol = callee.rsplit(['.', ':']).next().unwrap_or(callee);
        if symbol.chars().all(|c| c == '_' || c.is_alphanumeric())
            && !self.calls.iter().any(|name| name == symbol)
        {
            self.calls.push(symbol.to_owned());
        }
    }

    fn emit(&mut self, kind: Kind, label: String) -> usize {
        let index = self.nodes.len();
        let id = format!("N{}", index + 1);
        for (from, condition) in self.pending.drain(..) {
            self.nodes[from].branches.push(Branch {
                condition,
                to: id.clone(),
            });
        }
        self.nodes.push(Step {
            id,
            label,
            kind,
            branches: Vec::new(),
            offset: (0., 0.),
        });
        self.pending.push((index, String::new()));
        index
    }

    fn visit(&mut self, node: Node<'_>, depth: usize) {
        if self.pending.is_empty() || declaration(node) {
            return;
        }
        if self.nodes.len() >= 22 || depth > 48 {
            self.emit(Kind::Terminal, t("More in source…", "后续见源码…").into());
            self.pending.clear();
            return;
        }
        let field = |key: &str| node.child_by_field_name(key);
        match node.kind() {
            "if_expression" | "if_statement" | "ternary_expression" | "elif_clause" => {
                let (Some(test), Some(yes)) = (field("condition"), field("consequence")) else {
                    return;
                };
                let test = if test.kind() == "parenthesized_expression" {
                    test.named_child(0).unwrap_or(test)
                } else {
                    test
                };
                // Display “ok?” with the failure path marked No for early guards like if (!ok).
                let negated = (test.kind() == "not_operator"
                    || (test.kind() == "unary_expression"
                        && text(test, self.source).starts_with('!')))
                .then(|| test.named_child(0))
                .flatten();
                let condition = title(text(negated.unwrap_or(test), self.source));
                let (mut yes_label, mut no_label) = (t("Yes", "是"), t("No", "否"));
                if negated.is_some() {
                    std::mem::swap(&mut yes_label, &mut no_label);
                }
                self.record_call(test);
                let decision = self.emit(Kind::Decision, tf!("{condition}?", "{condition}？"));
                self.pending[0].1 = yes_label.into();
                self.visit(yes, depth + 1);
                let success =
                    std::mem::replace(&mut self.pending, vec![(decision, no_label.into())]);
                if let Some(no) = field("alternative").or_else(|| {
                    node.next_named_sibling().filter(|n| {
                        node.kind() == "elif_clause"
                            && matches!(n.kind(), "elif_clause" | "else_clause")
                    })
                }) {
                    self.visit(no, depth + 1);
                }
                self.pending.extend(success);
            }
            "return_statement" | "return_expression" | "throw_statement" | "raise_statement" => {
                if let Some(value) = node.named_child(0) {
                    if value.kind() == "ternary_expression" {
                        self.visit(value, depth + 1);
                        if !self.pending.is_empty() {
                            self.emit(Kind::Terminal, t("Return", "返回").into());
                            self.pending.clear();
                        }
                        return;
                    }
                    self.record_call(value);
                }
                let raw = text(node, self.source).trim_end_matches(';');
                let label = if raw == "return" {
                    t("Return", "返回").into()
                } else {
                    title(raw)
                };
                self.emit(Kind::Terminal, label);
                self.pending.clear();
            }
            "try_statement" => {
                let Some(body) = field("body") else { return };
                let catch =
                    children(node).find(|n| matches!(n.kind(), "catch_clause" | "except_clause"));
                if let Some(handler) = catch {
                    let attempt = self.emit(Kind::Decision, t("Try block", "尝试执行").into());
                    self.pending[0].1 = t("Normal", "正常").into();
                    self.visit(body, depth + 1);
                    let success = std::mem::replace(
                        &mut self.pending,
                        vec![(attempt, t("Error", "异常").into())],
                    );
                    self.visit(handler, depth + 1);
                    self.pending.extend(success);
                } else {
                    self.visit(body, depth + 1);
                }
                if let Some(finally) = children(node).find(|n| n.kind() == "finally_clause") {
                    self.visit(finally, depth + 1);
                }
            }
            "match_expression" => {
                let (Some(value), Some(body)) = (field("value"), field("body")) else {
                    return;
                };
                let arms: Vec<_> = children(body).filter(|n| n.kind() == "match_arm").collect();
                if arms.len() < 2 || arms.len() > 8 {
                    self.emit(
                        Kind::Step,
                        tf!("Match {}", "匹配 {}", title(text(value, self.source))),
                    );
                    return;
                }
                let decision = self.emit(Kind::Decision, title(text(value, self.source)));
                self.record_call(value);
                self.pending.clear();
                let mut exits = Vec::new();
                for arm in arms {
                    let (Some(pattern), Some(value)) = (
                        arm.child_by_field_name("pattern"),
                        arm.child_by_field_name("value"),
                    ) else {
                        continue;
                    };
                    self.pending
                        .push((decision, title(text(pattern, self.source))));
                    self.visit(value, depth + 1);
                    exits.append(&mut self.pending);
                }
                self.pending = exits;
            }
            "call_expression" | "call" | "method_invocation" | "macro_invocation" => {
                if let Some(target) = field("function")
                    .or_else(|| field("name"))
                    .or_else(|| field("macro"))
                {
                    let callee = text(target, self.source);
                    let symbol = callee.rsplit(['.', ':']).next().unwrap_or(callee);
                    self.record_call(node);
                    let literal = field("arguments")
                        .and_then(|args| args.named_child(0))
                        .filter(|a| matches!(a.kind(), "string" | "string_literal"))
                        .map(|a| title(text(a, self.source).trim_matches(['"', '\''])));
                    let label = match (symbol, literal) {
                        ("showError" | "setError", Some(message)) => {
                            tf!("Show error “{message}”", "提示错误「{message}」")
                        }
                        ("alert" | "toast" | "showMessage", Some(message)) => {
                            tf!("Show “{message}”", "提示「{message}」")
                        }
                        ("navigate" | "redirect", Some(path)) => {
                            tf!("Go to {path}", "跳转到 {path}")
                        }
                        (
                            "push" | "print" | "alert" | "setError" | "toast" | "showMessage"
                            | "showError" | "navigate" | "redirect",
                            _,
                        ) => title(text(node, self.source)),
                        _ => format!("{}()", title(callee)),
                    };
                    self.emit(Kind::Step, label);
                }
            }
            "assignment"
            | "assignment_statement"
            | "assignment_expression"
            | "short_var_declaration"
            | "variable_declarator"
            | "let_declaration" => {
                let Some(value) = field("value").or_else(|| field("right")) else {
                    return;
                };
                if declaration(value) {
                    return;
                }
                let start = self.nodes.len();
                self.visit(value, depth + 1);
                // Keep the binding when a later decision tests the result of a call.
                if self.nodes.len() == start + 1 && self.nodes[start].kind == Kind::Step {
                    self.nodes[start].label = title(text(node, self.source).trim_end_matches(';'));
                } else if self.nodes.len() == start
                    && matches!(
                        node.kind(),
                        "assignment" | "assignment_statement" | "assignment_expression"
                    )
                {
                    self.emit(Kind::Step, title(text(node, self.source)));
                }
            }
            "block"
            | "statement_block"
            | "statement_list"
            | "expression_statement"
            | "else_clause"
            | "await_expression"
            | "await"
            | "unary_expression"
            | "try_expression"
            | "parenthesized_expression"
            | "lexical_declaration"
            | "variable_declaration"
            | "local_variable_declaration"
            | "expression_list"
            | "except_clause"
            | "catch_clause"
            | "finally_clause" => {
                for child in children(node) {
                    if self.pending.is_empty() {
                        break;
                    }
                    self.visit(child, depth + 1);
                }
            }
            "string_literal" | "string" | "boolean_literal" | "true" | "false"
            | "integer_literal" | "number"
                if node.parent().is_some_and(|p| {
                    matches!(p.kind(), "block" | "match_arm" | "ternary_expression")
                }) =>
            {
                self.emit(Kind::Step, title(text(node, self.source)));
            }
            _ => {}
        }
    }
}
