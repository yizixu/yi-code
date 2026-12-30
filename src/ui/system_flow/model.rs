use crate::ui::{diagram, t, tf};
use anyhow::{Result, ensure};
use mermaid_rs_renderer::{DiagramKind, Edge, EdgeStyle, Graph, NodeShape, parse_mermaid_strict};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fmt::Write};

const LOGIN_EN: &str = r#"flowchart TD
    %% Sign in
    A([Click Sign in]) --> B{Valid credentials?}
    B -->|Yes| C[Start session]
    C --> D([Open home page])
    B -->|No| E[Show sign-in error]
    E -->|Retry| A"#;
const LOGIN: &str = r#"flowchart TD
    %% 登录
    A([点击登录]) --> B{账号和密码正确吗？}
    B -->|是| C[建立登录会话]
    C --> D([进入首页])
    B -->|否| E[提示账号或密码错误]
    E -->|重新输入| A"#;

pub(super) fn generation_prompt(scope: &str) -> String {
    let target = if scope.is_empty() {
        t("Map the whole system. Title the first chart %% System Overview. Connect entry points and transitions between major modules. Then give each major module a chart named exactly like its overview node.",
          "梳理整个系统。第一张图的图名行写成 %% 系统总览，串起主要入口和各业务模块的跳转。随后每个主要模块各画一张细化图，名称与总览中对应节点的文字一致。" ).to_owned()
    } else {
        tf!(
            "Draw only the requested module {scope:?} in a single flowchart.",
            "聚焦用户指定的模块 {scope:?}，只画这一张模块流程图。"
        )
    };
    tf!(
        r#"{target}
Read the current workspace without modifying files. Trace entry points, routes, UI events and service calls through decisions, state changes, success, errors and retries. Describe user actions and observable behavior in English. Only diagram paths supported by code. Explain uncertainty outside the charts and report missing implementations directly.
Include all charts in the final reply. Use a separate ```mermaid code block per chart. Start with flowchart TD, then %% and the chart title on line two, then %% and relevant relative source paths with line numbers on line three. Use short labels, ASCII alphanumeric IDs, A([Start or end]), B[Step], C{{Decision?}}. Use one directed edge A --> B per line. Label each decision exit like C -->|Yes| D or C -->|No| E. Omit subgraphs, styles and links."#,
        r#"{target}
请只读查看当前工作区代码，先查入口、路由、界面事件和服务调用，再追踪实际条件分支、状态改变、成功结果、失败提示及重试去向。用简体中文描述用户操作和可观察行为。只画有代码依据的路径，不能确认的在图外说明。不要修改文件。找不到对应实现就直接说明。
在最终回复中一次给出全部图。每张图用独立的 ```mermaid 代码块，第一行 flowchart TD，第二行用 %% 加图名，第三行用 %% 加关键源码相对路径及行号。用短标签和英文字母数字 ID。开始或结束用 A([文字])，步骤用 B[文字]，判断用 C{{问题}}。每行一条有向连线 A --> B，判断的所有出口都写条件，如 C -->|是| D 和 C -->|否| E。不要使用 subgraph、样式指令或链接。"#
    )
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Kind {
    Step,
    Decision,
    Terminal,
}

impl Kind {
    pub(super) fn next_condition(
        self,
        mut existing: impl ExactSizeIterator<Item = impl AsRef<str>>,
    ) -> &'static str {
        if self != Self::Decision || existing.len() >= 2 {
            return "";
        }
        match existing.next().as_ref().map(|s| s.as_ref().trim()) {
            Some("是") => "否",
            Some("否") => "是",
            Some("Yes") => "No",
            _ => t("Yes", "是"),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Step => t("Step", "步骤"),
            Self::Decision => t("Decision", "判断"),
            Self::Terminal => t("Start/end", "起止"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Branch {
    pub condition: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Step {
    pub id: String,
    pub label: String,
    pub kind: Kind,
    pub branches: Vec<Branch>,
    pub offset: (f32, f32),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Page {
    pub name: String,
    pub source: String,
    pub nodes: Vec<Step>,
    original: String,
}

impl Page {
    pub(super) fn is_overview(&self) -> bool {
        matches!(self.name.as_str(), "System Overview" | "系统总览")
    }

    pub(super) fn example() -> Self {
        Self::parse(t(LOGIN_EN, LOGIN), None).expect("valid sign-in example")
    }

    pub(super) fn blank(name: String) -> Self {
        let mut page = Self {
            name,
            source: String::new(),
            nodes: Vec::new(),
            original: String::new(),
        };
        page.add(None, Kind::Terminal, t("Start", "开始"));
        page
    }

    fn parse(source: &str, title: Option<&str>) -> Result<Self> {
        let mut comments = source
            .lines()
            .filter_map(|line| line.trim().strip_prefix("%%").map(str::trim));
        let heading = comments.next().unwrap_or_default();
        let name = title.unwrap_or(heading).trim().to_owned();
        ensure!(
            !name.is_empty(),
            t(
                "Missing title. Add %% and the module name below flowchart TD.",
                "缺少图名，请在 flowchart TD 下一行用 %% 标明模块名"
            )
        );
        let graph = parse_mermaid_strict(source)
            .map_err(|err| {
                anyhow::anyhow!(tf!(
                    "Could not parse {name}. {err}",
                    "「{name}」解析失败，{err}"
                ))
            })?
            .graph;
        ensure!(
            graph.kind == DiagramKind::Flowchart && graph.subgraphs.is_empty(),
            tf!(
                "{name} needs a standalone flowchart",
                "「{name}」需要独立的流程图"
            )
        );
        ensure!(
            !graph.edges.is_empty(),
            tf!("{name} has no connections", "「{name}」缺少流程连线")
        );
        ensure!(
            graph.edges.iter().all(|e| e.arrow_end && !e.arrow_start),
            tf!(
                "Use one-way arrows in {name}",
                "「{name}」请使用单向箭头连接步骤"
            )
        );
        let mut nodes = Vec::new();
        for node in graph.nodes.values() {
            let kind = match node.shape {
                NodeShape::Diamond => Kind::Decision,
                NodeShape::Stadium | NodeShape::Circle | NodeShape::DoubleCircle => Kind::Terminal,
                _ => Kind::Step,
            };
            let branches = graph
                .edges
                .iter()
                .filter(|edge| edge.from == node.id)
                .map(|edge| Branch {
                    to: edge.to.clone(),
                    condition: edge.label.clone().unwrap_or_default(),
                })
                .collect();
            nodes.push(Step {
                id: node.id.clone(),
                label: node.label.clone(),
                kind,
                branches,
                offset: (0., 0.),
            });
        }
        nodes.sort_by_key(|node| graph.node_order.get(&node.id));
        Self::generated(name, comments.collect::<Vec<_>>().join(" · "), nodes)
    }

    pub(super) fn generated(name: String, source: String, nodes: Vec<Step>) -> Result<Self> {
        let mut page = Self {
            name,
            source,
            nodes,
            original: String::new(),
        };
        page.validate()?;
        page.original = page.description();
        Ok(page)
    }

    pub(super) fn validate(&self) -> Result<()> {
        let ids: HashSet<_> = self.nodes.iter().map(|node| node.id.as_str()).collect();
        ensure!(
            !self.name.trim().is_empty() && !ids.is_empty() && ids.len() == self.nodes.len(),
            t("Invalid flow name or nodes", "流程图名称或节点无效")
        );
        for node in &self.nodes {
            ensure!(
                !node.id.trim().is_empty() && !node.label.trim().is_empty(),
                tf!("{} has an empty node", "「{}」有空白节点", self.name)
            );
            ensure!(
                node.branches
                    .iter()
                    .all(|edge| ids.contains(edge.to.as_str())),
                tf!(
                    "{} has a missing destination",
                    "「{}」有缺失的目标节点",
                    node.label
                )
            );
        }
        Ok(())
    }

    pub(super) fn add(&mut self, from: Option<usize>, kind: Kind, label: &str) -> usize {
        let mut number = self.nodes.len() + 1;
        while self
            .nodes
            .iter()
            .any(|node| node.id == format!("N{number}"))
        {
            number += 1;
        }
        let id = format!("N{number}");
        if let Some(index) = from {
            let step = &mut self.nodes[index];
            let condition = step
                .kind
                .next_condition(step.branches.iter().map(|b| &b.condition));
            step.branches.push(Branch {
                condition: condition.into(),
                to: id.clone(),
            });
        }
        self.nodes.push(Step {
            id,
            label: label.into(),
            kind,
            branches: Vec::new(),
            offset: (0., 0.),
        });
        self.nodes.len() - 1
    }

    pub(super) fn remove(&mut self, index: usize) {
        let removed = self.nodes.remove(index);
        for node in &mut self.nodes {
            node.branches.retain(|edge| edge.to != removed.id);
        }
    }

    pub(super) fn graph(&self) -> Graph {
        let mut graph = Graph::new();
        for node in &self.nodes {
            let shape = match node.kind {
                Kind::Step => NodeShape::RoundRect,
                Kind::Decision => NodeShape::Diamond,
                Kind::Terminal => NodeShape::Stadium,
            };
            graph.ensure_node(&node.id, Some(node.label.clone()), Some(shape));
            for branch in &node.branches {
                graph.edges.push(Edge {
                    from: node.id.clone(),
                    to: branch.to.clone(),
                    label: (!branch.condition.is_empty()).then(|| branch.condition.clone()),
                    directed: true,
                    arrow_end: true,
                    style: EdgeStyle::Solid,
                    arrow_start: false,
                    start_label: None,
                    end_label: None,
                    arrow_start_kind: None,
                    arrow_end_kind: None,
                    start_decoration: None,
                    end_decoration: None,
                });
            }
        }
        graph
    }

    pub(super) fn description(&self) -> String {
        let mut out = String::new();
        for node in &self.nodes {
            let _ = writeln!(out, "{} [{:?}] {}", node.id, node.kind, node.label);
            for branch in &node.branches {
                if branch.condition.is_empty() {
                    let _ = writeln!(out, "  {} → {}", node.id, branch.to);
                } else {
                    let _ = writeln!(out, "  {} —[{}]→ {}", node.id, branch.condition, branch.to);
                }
            }
        }
        out
    }

    pub(super) fn target(&self) -> Result<String> {
        let mut out = format!("## {}\n", self.name);
        if !self.source.is_empty() {
            let _ = writeln!(out, "{} {}", t("Source", "源码线索"), self.source);
        }
        for step in &self.nodes {
            if step.kind == Kind::Decision {
                let mut labels = HashSet::new();
                ensure!(
                    step.branches.len() >= 2
                        && step
                            .branches
                            .iter()
                            .all(|b| !b.condition.trim().is_empty()
                                && labels.insert(b.condition.trim())),
                    tf!(
                        "In {}, the decision '{}' needs at least two distinct conditions",
                        "「{}」的判断「{}」需要至少两个不同的分支条件",
                        self.name,
                        step.label
                    )
                );
            }
        }
        let target = self.description();
        out.push_str(&target);
        if !self.original.is_empty() && self.original != target {
            let diff = similar::TextDiff::from_lines(&self.original, &target);
            let _ = writeln!(
                out,
                "{}\n{}",
                t("Changes since generation", "相对生成时的调整"),
                diff.unified_diff()
                    .context_radius(1)
                    .header(t("Original flow", "原流程"), t("Target flow", "目标流程"))
            );
        }
        Ok(out)
    }
}

pub(super) fn parse_reply(text: &str, scope: &str) -> Result<Vec<Page>> {
    let blocks = diagram::mermaid_blocks(text)
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
    ensure!(
        !blocks.is_empty(),
        t(
            "No complete flowchart. Check the chat for details.",
            "回复中没有完整流程图，请查看会话中的分析结果"
        )
    );
    let single = !scope.is_empty();
    ensure!(
        !single || blocks.len() == 1,
        t(
            "Expected one chart for the requested module",
            "指定模块需要一张独立的流程图"
        )
    );
    let mut names = HashSet::new();
    let mut pages = Vec::new();
    for block in blocks {
        let page = Page::parse(&block, single.then_some(scope))?;
        ensure!(
            names.insert(page.name.clone()),
            tf!("Duplicate chart name '{}'", "图名「{}」重复", page.name)
        );
        pages.push(page);
    }
    ensure!(
        single || pages[0].is_overview(),
        t(
            "Expected System Overview as the first chart",
            "生成结果缺少首张「系统总览」图"
        )
    );
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_respects_scope_and_rejects_partial_or_duplicate_pages() {
        let overview = "~~~mermaid\nflowchart TD\n%% 系统总览\nA[启动] --> B[登录]\n~~~";
        let module = format!("~~~mermaid\n{LOGIN}\n~~~");
        let pages = parse_reply(&module, "账号登录").unwrap();
        assert_eq!(pages[0].name, "账号登录");
        assert!(parse_reply(&format!("{overview}\n{module}"), "账号登录").is_err());
        assert!(parse_reply(&format!("{overview}\n~~~mermaid\n{LOGIN}"), "").is_err());
        assert!(parse_reply(&format!("{overview}\n{module}\n{module}"), "").is_err());
    }

    #[test]
    fn system_and_module_flow_roundtrip_and_edits_reach_ai() {
        let answer = format!(
            "分析结果\n```mermaid\nflowchart TD\n%% 系统总览\n%% src/main.rs:10\nA([启动]) --> B[登录]\n```\n\n```mermaid\n{LOGIN}\n```"
        );
        let mut pages = parse_reply(&answer, "").unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].source, "src/main.rs:10");
        let login = &mut pages[1];
        assert_eq!(login.nodes[1].kind, Kind::Decision);
        assert_eq!(login.nodes[1].branches[1].condition, "否");
        assert_eq!(login.nodes[1].branches[1].to, "E");
        let retry = login.add(None, Kind::Step, "锁定账号并显示原因");
        login.nodes[1].branches[1].to = login.nodes[retry].id.clone();
        login.nodes[1].branches[1].condition = "连续失败三次".into();
        let restored: Page = serde_json::from_str(&serde_json::to_string(login).unwrap()).unwrap();
        let target = restored.target().unwrap();
        assert!(target.contains("锁定账号并显示原因"));
        assert!(target.contains("+  B —[连续失败三次]→ N6"));
        assert!(target.contains("-  B —[否]→ E"));
        login.remove(retry);
        assert!(login.target().is_err());
        assert!(login.graph().edges.iter().all(|e| e.to != "N6"));
        login.nodes[1].branches[0].condition = "否".into();
        login.add(Some(1), Kind::Terminal, "通过");
        assert_eq!(login.nodes[1].branches[1].condition, "是");
        assert!(login.target().is_ok());
        assert!(parse_reply("```mermaid\nflowchart TD\nA --> B", "登录").is_err());
    }
}
