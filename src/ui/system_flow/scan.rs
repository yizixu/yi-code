mod control;

use super::model::{Branch, Kind, Page, Step};
use crate::ui::{t, tf};
use anyhow::{Result, ensure};
use ignore::WalkBuilder;
use rayon::prelude::*;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};
use tree_sitter::{Language, Parser};

const MAX_ROOTS: usize = 4;
const MAX_MODULES: usize = 12;

struct Entry {
    name: String,
    line: usize,
    nodes: Vec<Step>,
    calls: Vec<String>,
    event: Option<String>,
}

struct File {
    language: &'static str,
    modified: SystemTime,
    len: u64,
    entries: Vec<Entry>,
}

#[derive(Default)]
pub(super) struct Index {
    files: HashMap<PathBuf, File>,
    locale: crate::ui::Language,
}

fn language(path: &Path) -> Option<(&'static str, Language)> {
    let (family, grammar) = match path.extension()?.to_str()? {
        "rs" => ("rust", tree_sitter_rust::LANGUAGE),
        "js" | "jsx" | "mjs" | "cjs" => ("js", tree_sitter_javascript::LANGUAGE),
        "ts" | "mts" | "cts" | "ets" => ("js", tree_sitter_typescript::LANGUAGE_TYPESCRIPT),
        "tsx" => ("js", tree_sitter_typescript::LANGUAGE_TSX),
        "py" => ("python", tree_sitter_python::LANGUAGE),
        "go" => ("go", tree_sitter_go::LANGUAGE),
        "java" => ("java", tree_sitter_java::LANGUAGE),
        _ => return None,
    };
    Some((family, grammar.into()))
}

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn keywords(scope: &str) -> Vec<String> {
    let name = normalized(scope.trim_end_matches("模块"));
    let aliases: &[&str] = match name.as_str() {
        "登录" | "登陆" | "login" | "signin" => &["login", "signin", "authenticate", "登录"],
        "注册" => &["register", "signup"],
        "登出" | "退出登录" => &["logout", "signout"],
        "支付" => &["payment", "pay"],
        _ => &[],
    };
    std::iter::once(name)
        .chain(aliases.iter().map(|s| s.to_string()))
        .filter(|s| !s.is_empty())
        .collect()
}

impl Index {
    fn refresh(&mut self, root: &Path) -> Result<()> {
        ensure!(
            root.is_dir(),
            t("Workspace unavailable", "工作区目录不可用")
        );
        let locale = crate::i18n::current_language();
        if locale != self.locale {
            self.files.clear();
            self.locale = locale;
        }
        let mut changed = Vec::new();
        let mut found = HashSet::new();
        let walker = WalkBuilder::new(root)
            .require_git(false)
            .max_filesize(Some(2 * 1024 * 1024))
            .filter_entry(|entry| {
                entry.depth() == 0
                    || !matches!(
                        entry.file_name().to_str(),
                        Some(
                            "target"
                                | "dist"
                                | "build"
                                | "vendor"
                                | "node_modules"
                                | "__pycache__"
                                | "venv"
                                | "coverage"
                                | "__tests__"
                                | "tests"
                        )
                    )
            })
            .build();
        for file in walker.flatten() {
            if !file.file_type().is_some_and(|ty| ty.is_file()) {
                continue;
            }
            let name = file.file_name().to_string_lossy();
            if name == "build.rs"
                || name.ends_with(".min.js")
                || name.ends_with(".d.ts")
                || name.ends_with("_test.go")
                || name.ends_with("_test.py")
                || (name.starts_with("test_") && name.ends_with(".py"))
                || name.contains(".test.")
                || name.contains(".spec.")
            {
                continue;
            }
            let path = file.path();
            let Some(lang) = language(path) else { continue };
            let Ok(metadata) = file.metadata() else {
                continue;
            };
            let Ok(modified) = metadata.modified() else {
                continue;
            };
            let len = metadata.len();
            let relative = path.strip_prefix(root)?.to_path_buf();
            found.insert(relative.clone());
            if !self
                .files
                .get(&relative)
                .is_some_and(|old| old.len == len && old.modified == modified)
            {
                changed.push((relative, lang, modified, len));
            }
        }
        self.files.retain(|path, _| found.contains(path));
        let parsed: Vec<_> = changed
            .into_par_iter()
            .map_init(
                Parser::new,
                |parser, (path, (language, grammar), modified, len)| {
                    let entries = fs::read_to_string(root.join(&path))
                        .ok()
                        .and_then(|source| {
                            parser.set_language(&grammar).ok()?;
                            let tree = parser.parse(&source, None)?;
                            Some(control::entries(tree.root_node(), &source))
                        });
                    (
                        path,
                        entries.map(|entries| File {
                            language,
                            modified,
                            len,
                            entries,
                        }),
                    )
                },
            )
            .collect();
        for (path, file) in parsed {
            if let Some(file) = file {
                self.files.insert(path, file);
            } else {
                self.files.remove(&path);
            }
        }
        Ok(())
    }

    pub(super) fn scan(&mut self, root: &Path, scope: &str) -> Result<Vec<Page>> {
        self.refresh(root)?;
        let terms = keywords(scope);
        let mut candidates = Vec::new();
        for (path, file) in &self.files {
            let file_name = normalized(&path.to_string_lossy());
            let file_match = terms.iter().any(|s| file_name.contains(s));
            let supporting = path.starts_with("scripts")
                || path.starts_with("examples")
                || path.starts_with("tools");
            let main_file = matches!(
                path.file_stem().and_then(|s| s.to_str()),
                Some("main" | "__main__" | "server" | "app" | "index")
            );
            for entry in &file.entries {
                let name = normalized(&entry.name);
                let relevance = if scope.is_empty() {
                    0
                } else if terms.first() == Some(&name) {
                    5
                } else if entry.event.as_ref().is_some_and(|caption| {
                    let caption = normalized(caption);
                    terms
                        .iter()
                        .any(|s| name.contains(s) || caption.contains(s))
                }) {
                    4
                } else if terms.contains(&name) {
                    3
                } else if terms.iter().any(|s| name.contains(s)) {
                    2
                } else if file_match {
                    1
                } else {
                    continue;
                };
                let priority = match name.as_str() {
                    "main"
                        if path
                            .parent()
                            .is_some_and(|p| p == Path::new("src") || p == Path::new("")) =>
                    {
                        5
                    }
                    "main" if main_file => 4,
                    _ if entry.event.is_some() => 3,
                    "main" | "login" | "signin" | "submit" | "authenticate" => 2,
                    _ if name.starts_with("handle")
                        || name.starts_with("submit")
                        || name.starts_with("on") =>
                    {
                        1
                    }
                    _ => 0,
                };
                let branching = entry.nodes.iter().any(|s| s.kind == Kind::Decision);
                let score = (
                    relevance,
                    !supporting,
                    priority,
                    branching,
                    entry.calls.len().min(5),
                );
                candidates.push((
                    std::cmp::Reverse(score),
                    Routine {
                        path,
                        entry,
                        language: file.language,
                    },
                ));
            }
        }
        candidates.sort_unstable_by_key(|(score, r)| (*score, r.path, r.entry.line));
        let Some((_, best)) = candidates.first() else {
            anyhow::bail!(t(
                "No matching entry. Try a function name, source path or AI generation.",
                "未找到匹配入口，请输入函数名、源码路径或使用 AI 生成。"
            ));
        };
        if !scope.is_empty() {
            return Ok(vec![best.page(scope.to_owned())?]);
        }
        overview(
            candidates.into_iter().map(|(_, r)| r).collect(),
            self.files.len(),
        )
    }
}

#[derive(Clone, Copy)]
struct Routine<'a> {
    path: &'a Path,
    entry: &'a Entry,
    language: &'static str,
}

impl Routine<'_> {
    fn page(&self, title: String) -> Result<Page> {
        let path = self.path.to_string_lossy().replace('\\', "/");
        let source = format!(
            "{} · {}:{} · {}",
            t("Local scan", "本地扫描"),
            path,
            self.entry.line,
            self.entry.name
        );
        Page::generated(title, source, self.entry.nodes.clone())
    }
}

// Keep independent entry points separate. Only link calls with an unambiguous declaration.
fn overview(candidates: Vec<Routine<'_>>, files: usize) -> Result<Vec<Page>> {
    let mut definitions: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (id, routine) in candidates.iter().enumerate() {
        definitions
            .entry((routine.language, &routine.entry.name))
            .or_default()
            .push(id);
    }
    let mut selected = Vec::new();
    let mut root_ids = Vec::new();
    let mut edges = Vec::new();
    for root in 0..candidates.len() {
        if selected.contains(&root) {
            continue;
        }
        if root_ids.len() == MAX_ROOTS || selected.len() >= MAX_MODULES {
            break;
        }
        let mut index = selected.len();
        let stop = (index + MAX_MODULES / MAX_ROOTS).min(MAX_MODULES);
        root_ids.push(index);
        selected.push(root);
        while index < selected.len() {
            let caller = candidates[selected[index]];
            let mut callees: Vec<_> = caller
                .entry
                .calls
                .iter()
                .filter_map(|call| {
                    let options = definitions.get(&(caller.language, call.as_str()))?;
                    if let [only] = options.as_slice() {
                        return Some(*only);
                    }
                    let mut local = options
                        .iter()
                        .copied()
                        .filter(|&i| candidates[i].path == caller.path);
                    let first = local.next()?;
                    local.next().is_none().then_some(first)
                })
                .collect();
            callees.sort_by_key(|&id| candidates[id].path != caller.path);
            for callee in callees {
                if callee == selected[index] {
                    continue;
                }
                let next = if let Some(id) = selected.iter().position(|i| *i == callee) {
                    id
                } else if selected.len() < stop {
                    selected.push(callee);
                    selected.len() - 1
                } else {
                    continue;
                };
                edges.push((index, next));
            }
            index += 1;
        }
    }
    let mut nodes = vec![Step {
        id: "Root".into(),
        kind: Kind::Terminal,
        label: t("Entry points", "入口导航").into(),
        branches: vec![],
        offset: (0., 0.),
    }];
    let mut pages = Vec::new();
    let mut names = HashSet::from([t("System Overview", "系统总览").to_owned()]);
    for (i, &index) in selected.iter().enumerate() {
        let routine = candidates[index];
        let id = format!("M{i}");
        if root_ids.contains(&i) {
            nodes[0].branches.push(Branch {
                to: id.clone(),
                condition: String::new(),
            });
        }
        let base = routine.entry.event.as_ref().unwrap_or(&routine.entry.name);
        let mut name = if base == "main" && names.contains(base) {
            routine.path.to_string_lossy().replace('\\', "/")
        } else {
            base.clone()
        };
        let mut suffix = 2;
        while !names.insert(name.clone()) {
            name = format!("{base} · {suffix}");
            suffix += 1;
        }
        nodes.push(Step {
            id,
            kind: Kind::Step,
            label: name.clone(),
            branches: vec![],
            offset: (0., 0.),
        });
        pages.push(routine.page(name)?);
    }
    for (from, to) in edges {
        nodes[from + 1].branches.push(Branch {
            to: format!("M{to}"),
            condition: String::new(),
        });
    }
    let shown = pages.len();
    let count = candidates.len();
    let source = tf!(
        "Call overview · {files} files · {shown} of {count} functions",
        "调用概览 · {files} 个文件 · 已显示 {shown}/{count} 个函数"
    );
    pages.insert(
        0,
        Page::generated(t("System Overview", "系统总览").into(), source, nodes)?,
    );
    Ok(pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overview_resolves_local_calls_and_ignores_generated_files() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        fs::write(dir.join(".gitignore"), "generated.ts\n")?;
        fs::write(dir.join("generated.ts"), "function main() { generated(); }")?;
        fs::write(dir.join("build.rs"), "fn main(){ build(); }")?;
        fs::write(
            dir.join("Form.tsx"),
            r#"
            const login = <button onClick={() => { if (check()) start(); }}>登录</button>;
            const canvas = <Canvas draw={() => render()} />;
        "#,
        )?;
        fs::write(
            dir.join("auth.ts"),
            "function check(){return verify();} function start(){ready();}",
        )?;
        fs::write(dir.join("other.ts"), "function start(){different();}")?;
        let mut index = Index::default();
        let pages = index.scan(dir, "")?;
        assert_eq!(index.files.len(), 3);
        assert_eq!(pages.len(), 5);
        let overview = &pages[0];
        assert!(overview.is_overview());
        assert_eq!(overview.nodes[1].label, "登录");
        assert_eq!(overview.nodes[1].branches.len(), 1);
        assert_eq!(overview.nodes[1].branches[0].to, overview.nodes[2].id);
        assert_eq!(pages[2].name, "check");
        for (node, page) in overview.nodes[1..].iter().zip(&pages[1..]) {
            assert_eq!(node.label, page.name);
            page.target()?;
        }
        assert_eq!(index.scan(dir, "")?, pages);
        Ok(())
    }

    #[test]
    fn direct_branches_are_scanned_across_languages() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (filename, code) in [
            (
                "signin.js",
                "function login(){return valid() ? allow() : deny();}",
            ),
            (
                "signin.py",
                "def login():\n    if valid():\n        allow()\n    else:\n        deny()",
            ),
            (
                "signin.go",
                "package auth\nfunc login() {if valid() {allow()} else {deny()}}\n",
            ),
            (
                "signin.rs",
                "fn login() { if valid() {allow();} else {deny();} }",
            ),
            (
                "Signin.java",
                "class Auth {void login() { if(valid()) allow(); else deny(); }}",
            ),
        ] {
            fs::write(dir.path().join(filename), code)?;
        }
        let mut index = Index::default();
        for filename in [
            "signin.js",
            "signin.py",
            "signin.go",
            "signin.rs",
            "Signin.java",
        ] {
            let pages = index.scan(dir.path(), filename)?;
            let page = &pages[0];
            assert!(page.source.contains(filename), "{}", page.source);
            let decision = &page.nodes[1];
            assert_eq!(decision.kind, Kind::Decision, "{filename}");
            assert_eq!(decision.branches.len(), 2, "{filename}");
            for (edge, expected) in decision.branches.iter().zip(["allow()", "deny()"]) {
                let step = page.nodes.iter().find(|s| s.id == edge.to).unwrap();
                assert_eq!(step.label, expected, "{filename}");
            }
            page.target()?;
        }
        Ok(())
    }

    #[test]
    fn local_login_has_no_edge_from_early_return_to_success() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("Login.tsx");
        fs::write(
            &file,
            r#"const handleLogin = async () => {
            const ok = await verifyAccount();
            if (!ok) { showError("账号错误"); return; }
            startSession();
            navigate("/home");
        };
        const button = <button onClick={handleLogin}>登录</button>;"#,
        )?;
        let mut index = Index::default();
        let pages = index.scan(root.path(), "登录")?;
        let page = &pages[0];
        assert_eq!(page.name, "登录");
        assert!(page.source.contains("Login.tsx:1"));
        let decision = page
            .nodes
            .iter()
            .find(|s| s.kind == Kind::Decision)
            .unwrap();
        assert_eq!(decision.branches.len(), 2);
        assert_eq!(decision.branches[0].condition, t("No", "否"));
        assert_eq!(decision.branches[1].condition, t("Yes", "是"));
        let step = |i: usize| {
            page.nodes
                .iter()
                .find(|n| n.id == decision.branches[i].to)
                .unwrap()
        };
        assert!(step(0).label.contains("账号错误"));
        assert!(step(1).label.contains("startSession"));
        assert!(page.nodes[0].label.contains("登录"));
        let error = step(0);
        let stop = page
            .nodes
            .iter()
            .find(|n| n.id == error.branches[0].to)
            .unwrap();
        assert!(stop.branches.is_empty());
        page.target()?;
        fs::write(&file, "function handleLogin(){ updated(); }")?;
        assert!(
            index.scan(root.path(), "登录")?[0]
                .description()
                .contains("updated")
        );
        fs::remove_file(file)?;
        assert!(index.scan(root.path(), "登录").is_err());
        Ok(())
    }
}
