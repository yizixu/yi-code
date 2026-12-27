use crate::git;
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_AVG_LINE_BYTES: usize = 450;
const CHURN_WINDOW_DAYS: u32 = 90;
pub const LONG_FUNCTION_LINES: u32 = 80;
pub const HIGH_FUNCTION_COMPLEXITY: u32 = 16;
pub const DEEP_NESTING_LEVEL: u32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CodeLanguage {
    Rust,
    TypeScript,
    JavaScript,
    Python,
    Go,
    C,
    Cpp,
    Java,
    Kotlin,
    CSharp,
    Swift,
    Dart,
    Ruby,
    Php,
    Shell,
    Lua,
    Zig,
    Sql,
}

impl CodeLanguage {
    pub fn from_path(path: &Path) -> Option<Self> {
        let file_name = path.file_name()?.to_str()?.to_ascii_lowercase();
        for generated_suffix in [
            ".min.js",
            ".min.mjs",
            ".min.cjs",
            ".bundle.js",
            ".d.ts",
            ".d.mts",
            ".d.cts",
            ".g.dart",
            ".freezed.dart",
            ".pb.rs",
            ".pb.go",
            ".generated.ts",
            ".generated.rs",
        ] {
            if file_name.ends_with(generated_suffix) {
                return None;
            }
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        match ext.as_str() {
            "rs" => Some(Self::Rust),
            "ts" | "tsx" | "mts" | "cts" | "ets" => Some(Self::TypeScript),
            "js" | "jsx" | "mjs" | "cjs" | "vue" | "svelte" => Some(Self::JavaScript),
            "py" | "pyw" => Some(Self::Python),
            "go" => Some(Self::Go),
            "c" | "h" | "m" => Some(Self::C),
            "cc" | "cpp" | "cxx" | "hpp" | "hxx" | "mm" => Some(Self::Cpp),
            "java" => Some(Self::Java),
            "kt" | "kts" => Some(Self::Kotlin),
            "cs" => Some(Self::CSharp),
            "swift" => Some(Self::Swift),
            "dart" => Some(Self::Dart),
            "rb" => Some(Self::Ruby),
            "php" => Some(Self::Php),
            "sh" | "bash" | "zsh" | "ps1" => Some(Self::Shell),
            "lua" => Some(Self::Lua),
            "zig" => Some(Self::Zig),
            "sql" => Some(Self::Sql),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Rust => "Rust",
            Self::TypeScript => "TypeScript",
            Self::JavaScript => "JavaScript",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::C => "C / ObjC",
            Self::Cpp => "C++",
            Self::Java => "Java",
            Self::Kotlin => "Kotlin",
            Self::CSharp => "C#",
            Self::Swift => "Swift",
            Self::Dart => "Dart",
            Self::Ruby => "Ruby",
            Self::Php => "PHP",
            Self::Shell => "Shell",
            Self::Lua => "Lua",
            Self::Zig => "Zig",
            Self::Sql => "SQL",
        }
    }

    fn single_quote_is_string(self) -> bool {
        matches!(
            self,
            Self::TypeScript
                | Self::JavaScript
                | Self::Python
                | Self::Ruby
                | Self::Php
                | Self::Shell
                | Self::Lua
                | Self::Sql
                | Self::Dart
        )
    }

    fn hash_starts_comment(self) -> bool {
        matches!(self, Self::Python | Self::Ruby | Self::Shell | Self::Php)
    }

    fn uses_indentation_blocks(self) -> bool {
        matches!(self, Self::Python)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMetric {
    #[default]
    OverallRisk,
    Complexity,
    GitChurn,
}

impl ColorMetric {
    pub const ALL: [Self; 3] = [Self::OverallRisk, Self::Complexity, Self::GitChurn];

    pub fn label(self) -> &'static str {
        match self {
            Self::OverallRisk => "综合风险",
            Self::Complexity => "复杂度",
            Self::GitChurn => "变更热度",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QualityTag {
    GodFile,
    LongFunction,
    HighComplexity,
    DeepNesting,
    ChurnHotspot,
}

impl QualityTag {
    pub fn label(self) -> &'static str {
        match self {
            Self::GodFile => "巨型文件",
            Self::LongFunction => "超长函数",
            Self::HighComplexity => "高复杂度",
            Self::DeepNesting => "深层嵌套",
            Self::ChurnHotspot => "高频热点",
        }
    }

    pub fn is_severe(self) -> bool {
        matches!(
            self,
            Self::GodFile | Self::HighComplexity | Self::ChurnHotspot
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionMetrics {
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub code_lines: u32,
    pub complexity: u32,
    pub max_nesting: u32,
    pub risk_score: u8,
}

#[derive(Clone, Debug)]
pub struct FileMetrics {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub file_name: String,
    pub dir_path: String,
    pub language: CodeLanguage,
    pub total_lines: u32,
    pub code_lines: u32,
    pub comment_lines: u32,
    pub complexity: u32,
    pub max_nesting: u32,
    pub churn_commits: u32,
    pub function_count: u32,
    pub long_functions: u32,
    pub complex_functions: u32,
    pub max_fn_lines: u32,
    pub max_fn_complexity: u32,
    pub risk_score: u8,
    pub complexity_score: u8,
    pub tags: Vec<QualityTag>,
    pub functions: Vec<FunctionMetrics>,
}

impl FileMetrics {
    pub fn is_hotspot(&self) -> bool {
        self.risk_score >= 62
    }

    /// 返回 0.0..=1.0 的颜色映射强度（越大越趋向高风险红色）。
    pub fn intensity(&self, metric: ColorMetric, max_churn: u32) -> f32 {
        match metric {
            ColorMetric::OverallRisk => (self.risk_score as f32 / 100.0).clamp(0.0, 1.0),
            ColorMetric::Complexity => (self.complexity_score as f32 / 100.0).clamp(0.0, 1.0),
            ColorMetric::GitChurn => {
                if max_churn == 0 || self.churn_commits == 0 {
                    0.0
                } else {
                    let denom = (max_churn as f32).ln_1p().max(1.0);
                    ((self.churn_commits as f32).ln_1p() / denom).clamp(0.08, 1.0)
                }
            }
        }
    }

    pub fn sort_key(&self, metric: ColorMetric) -> u64 {
        match metric {
            ColorMetric::OverallRisk => {
                (self.risk_score as u64) * 1_000_000 + (self.code_lines as u64)
            }
            ColorMetric::Complexity => {
                (self.complexity_score as u64) * 1_000_000
                    + (self.max_fn_complexity as u64) * 1_000
                    + (self.complexity as u64)
            }
            ColorMetric::GitChurn => {
                (self.churn_commits as u64) * 1_000_000
                    + (self.risk_score as u64) * 1_000
                    + (self.code_lines as u64)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct FunctionRankEntry {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub func: FunctionMetrics,
}

#[derive(Clone, Debug)]
pub struct ModuleSummary {
    pub dir_path: String,
    pub display_name: String,
    pub file_count: usize,
    pub code_lines: u32,
    pub hotspot_files: usize,
    pub avg_risk: u8,
    pub max_risk: u8,
    pub churn_commits: u32,
}

#[derive(Clone, Debug)]
pub struct WorkspaceInsights {
    pub root: PathBuf,
    pub is_git: bool,
    pub scan_ms: u128,
    pub files: Vec<FileMetrics>,
    pub top_functions: Vec<FunctionRankEntry>,
    pub modules: Vec<ModuleSummary>,
    pub total_code_lines: u64,
    pub hotspot_file_count: usize,
    pub issue_function_count: usize,
    pub max_churn: u32,
    pub health_score: u8,
}

impl WorkspaceInsights {
    pub fn health_grade(&self) -> &'static str {
        match self.health_score {
            85..=100 => "优秀",
            70..=84 => "良好",
            55..=69 => "需关注",
            _ => "高风险",
        }
    }

    /// 过滤当前子目录（`""` 表示全部）下的文件下标。
    pub fn files_in_scope(&self, scope_dir: &str) -> Vec<usize> {
        let scope = scope_dir.trim_matches('/');
        self.files
            .iter()
            .enumerate()
            .filter_map(|(idx, f)| {
                if scope.is_empty()
                    || f.dir_path == scope
                    || f.dir_path
                        .strip_prefix(scope)
                        .is_some_and(|rest| rest.starts_with('/'))
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TreemapRect {
    pub index: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// 扫描整个工作区并计算所有代码质量与 Git 热度指标。
pub fn analyze_workspace(root: &Path) -> anyhow::Result<WorkspaceInsights> {
    let started = Instant::now();
    let (candidate_paths, is_git) = match git::list_workspace_files(root) {
        Ok(list) => (list, true),
        Err(_) => (walk_workspace_files(root), false),
    };
    let churn_map = if is_git {
        git::recent_file_churn(root, CHURN_WINDOW_DAYS).unwrap_or_default()
    } else {
        HashMap::new()
    };
    let max_churn = churn_map.values().copied().max().unwrap_or(0);

    let mut files = Vec::new();
    for rel in candidate_paths {
        if is_ignored_rel_path(&rel) {
            continue;
        }
        let rel_path = Path::new(&rel);
        let Some(language) = CodeLanguage::from_path(rel_path) else {
            continue;
        };
        let abs_path = root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        let Ok(meta) = fs::metadata(&abs_path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SOURCE_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = fs::read(&abs_path) else {
            continue;
        };
        let sample_len = bytes.len().min(8192);
        if bytes[..sample_len].contains(&0) {
            continue;
        }
        let source = String::from_utf8_lossy(&bytes);
        let line_count = source.lines().count().max(1);
        if bytes.len() / line_count > MAX_AVG_LINE_BYTES && line_count < 80 {
            // Skip minified single-line / bundled payloads.
            continue;
        }

        let churn = churn_map.get(&rel).copied().unwrap_or(0);
        if let Some(metrics) =
            build_file_metrics(&rel, abs_path, language, &source, churn, max_churn)
        {
            files.push(metrics);
        }
    }

    files.sort_by(|a, b| {
        b.risk_score
            .cmp(&a.risk_score)
            .then_with(|| b.code_lines.cmp(&a.code_lines))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });

    let mut total_code_lines = 0u64;
    let mut hotspot_file_count = 0usize;
    let mut issue_function_count = 0usize;
    let mut weighted_risk_sum = 0f64;
    let mut hotspot_code_lines = 0u64;
    let mut all_functions = Vec::new();

    for file in &files {
        total_code_lines += file.code_lines as u64;
        weighted_risk_sum += (file.risk_score as f64) * (file.code_lines as f64);
        if file.is_hotspot() {
            hotspot_file_count += 1;
            hotspot_code_lines += file.code_lines as u64;
        }
        issue_function_count += (file.long_functions.max(file.complex_functions)) as usize;

        for func in &file.functions {
            if func.code_lines >= 12 || func.complexity >= 4 {
                all_functions.push(FunctionRankEntry {
                    rel_path: file.rel_path.clone(),
                    abs_path: file.abs_path.clone(),
                    func: func.clone(),
                });
            }
        }
    }

    all_functions.sort_by(|a, b| {
        b.func
            .risk_score
            .cmp(&a.func.risk_score)
            .then_with(|| b.func.complexity.cmp(&a.func.complexity))
            .then_with(|| b.func.code_lines.cmp(&a.func.code_lines))
    });
    all_functions.truncate(120);

    let modules = summarize_modules(&files);
    let health_score = if total_code_lines == 0 {
        100
    } else {
        let avg_weighted_risk = weighted_risk_sum / (total_code_lines as f64);
        let hotspot_line_ratio = (hotspot_code_lines as f64) / (total_code_lines as f64);
        let raw = 100.0 - avg_weighted_risk * 0.72 - hotspot_line_ratio * 22.0;
        raw.round().clamp(18.0, 99.0) as u8
    };

    Ok(WorkspaceInsights {
        root: root.to_path_buf(),
        is_git,
        scan_ms: started.elapsed().as_millis(),
        files,
        top_functions: all_functions,
        modules,
        total_code_lines,
        hotspot_file_count,
        issue_function_count,
        max_churn,
        health_score,
    })
}

fn summarize_modules(files: &[FileMetrics]) -> Vec<ModuleSummary> {
    #[derive(Default)]
    struct Acc {
        file_count: usize,
        code_lines: u32,
        hotspot_files: usize,
        weighted_risk: u64,
        max_risk: u8,
        churn_commits: u32,
    }

    let mut map: BTreeMap<String, Acc> = BTreeMap::new();
    for file in files {
        let key = module_bucket(&file.dir_path);
        let acc = map.entry(key).or_default();
        acc.file_count += 1;
        acc.code_lines = acc.code_lines.saturating_add(file.code_lines);
        if file.is_hotspot() {
            acc.hotspot_files += 1;
        }
        acc.weighted_risk += (file.risk_score as u64) * (file.code_lines.max(1) as u64);
        acc.max_risk = acc.max_risk.max(file.risk_score);
        acc.churn_commits = acc.churn_commits.saturating_add(file.churn_commits);
    }

    let mut list: Vec<ModuleSummary> = map
        .into_iter()
        .map(|(dir_path, acc)| {
            let avg_risk = if acc.code_lines > 0 {
                (acc.weighted_risk / (acc.code_lines as u64)).min(100) as u8
            } else {
                0
            };
            let display_name = if dir_path.is_empty() {
                "根目录 (.)".to_owned()
            } else {
                dir_path.clone()
            };
            ModuleSummary {
                dir_path,
                display_name,
                file_count: acc.file_count,
                code_lines: acc.code_lines,
                hotspot_files: acc.hotspot_files,
                avg_risk,
                max_risk: acc.max_risk,
                churn_commits: acc.churn_commits,
            }
        })
        .collect();

    list.sort_by(|a, b| {
        b.hotspot_files
            .cmp(&a.hotspot_files)
            .then_with(|| b.avg_risk.cmp(&a.avg_risk))
            .then_with(|| b.code_lines.cmp(&a.code_lines))
    });
    list
}

fn module_bucket(dir_path: &str) -> String {
    let trimmed = dir_path.trim_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    let mut parts = trimmed.split('/');
    let first = parts.next().unwrap_or("");
    if let Some(second) = parts.next() {
        format!("{first}/{second}")
    } else {
        first.to_owned()
    }
}

fn is_ignored_rel_path(rel: &str) -> bool {
    for seg in rel.split('/') {
        if matches!(
            seg,
            ".git"
                | "target"
                | "node_modules"
                | "dist"
                | "build"
                | "out"
                | ".next"
                | ".nuxt"
                | "vendor"
                | ".venv"
                | "venv"
                | "__pycache__"
                | "coverage"
                | ".turbo"
                | "oh_modules"
                | ".hvigor"
                | "Pods"
        ) {
            return true;
        }
    }
    false
}

fn walk_workspace_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            let Ok(rel_os) = path.strip_prefix(root) else {
                continue;
            };
            let rel = rel_os.to_string_lossy().replace('\\', "/");
            if is_ignored_rel_path(&rel) {
                continue;
            }
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                out.push(rel);
            }
        }
    }
    out
}

#[derive(Default)]
pub struct SourceAnalysis {
    pub total_lines: u32,
    pub code_lines: u32,
    pub comment_lines: u32,
    pub complexity: u32,
    pub max_nesting: u32,
    pub functions: Vec<FunctionMetrics>,
}

struct PendingFn {
    name: String,
    start_line: u32,
    base_brace_depth: i32,
}

struct ActiveFn {
    name: String,
    start_line: u32,
    base_depth: i32,
    code_lines: u32,
    complexity: u32,
    max_nesting: u32,
}

/// 对单个源码文本做词法脱敏（剔除注释与字符串字面量）并提取文件与函数级复杂度指标。
pub fn analyze_source(source: &str, language: CodeLanguage) -> SourceAnalysis {
    if language.uses_indentation_blocks() {
        return analyze_indentation_source(source, language);
    }

    let mut total_lines = 0u32;
    let mut code_lines = 0u32;
    let mut comment_lines = 0u32;
    let mut file_complexity = 1u32;
    let mut file_max_nesting = 0u32;

    let mut block_comment_depth = 0i32;
    let mut in_backtick_string = false;
    let mut brace_depth = 0i32;
    let mut pending_fn: Option<PendingFn> = None;
    let mut active_fns: Vec<ActiveFn> = Vec::new();
    let mut completed_fns: Vec<FunctionMetrics> = Vec::new();

    let mut clean_buf = String::with_capacity(256);

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        total_lines += 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        clean_buf.clear();
        let mut saw_comment = false;
        let mut open_braces_on_line = 0i32;
        let mut close_braces_on_line = 0i32;
        let mut saw_semicolon_before_open = false;

        let bytes = raw_line.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            let b = bytes[i];
            let next = bytes.get(i + 1).copied();

            if block_comment_depth > 0 {
                saw_comment = true;
                if language == CodeLanguage::Rust && b == b'/' && next == Some(b'*') {
                    block_comment_depth += 1;
                    i += 2;
                } else if b == b'*' && next == Some(b'/') {
                    block_comment_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }

            if in_backtick_string {
                if b == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if b == b'`' {
                    in_backtick_string = false;
                    clean_buf.push(' ');
                    i += 1;
                } else {
                    i += 1;
                }
                continue;
            }

            if b == b'/' && next == Some(b'/') {
                saw_comment = true;
                break;
            }
            if language.hash_starts_comment() && b == b'#' {
                saw_comment = true;
                break;
            }
            if b == b'/' && next == Some(b'*') {
                saw_comment = true;
                block_comment_depth = 1;
                i += 2;
                continue;
            }

            // Rust raw strings: r"..." or r#"..."#
            if language == CodeLanguage::Rust && b == b'r' {
                let mut hashes = 0usize;
                let mut j = i + 1;
                while j < bytes.len() && bytes[j] == b'#' {
                    hashes += 1;
                    j += 1;
                }
                if j < bytes.len()
                    && bytes[j] == b'"'
                    && (hashes > 0 || i == 0 || !is_ident_char(bytes[i - 1]))
                {
                    j += 1;
                    while j < bytes.len() {
                        if bytes[j] == b'"'
                            && j + hashes < bytes.len()
                            && bytes[j + 1..=j + hashes].iter().all(|&c| c == b'#')
                        {
                            j += hashes + 1;
                            break;
                        }
                        j += 1;
                    }
                    clean_buf.push(' ');
                    i = j;
                    continue;
                }
            }

            if b == b'"' {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                clean_buf.push(' ');
                continue;
            }

            if b == b'`'
                && matches!(
                    language,
                    CodeLanguage::TypeScript | CodeLanguage::JavaScript | CodeLanguage::Go
                )
            {
                in_backtick_string = true;
                i += 1;
                continue;
            }

            if b == b'\'' {
                if language.single_quote_is_string() {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == b'\\' {
                            i = (i + 2).min(bytes.len());
                        } else if bytes[i] == b'\'' {
                            i += 1;
                            break;
                        } else {
                            i += 1;
                        }
                    }
                    clean_buf.push(' ');
                    continue;
                } else if let Some(end) = match_char_literal(bytes, i) {
                    clean_buf.push(' ');
                    i = end;
                    continue;
                }
            }

            if b == b'{' {
                open_braces_on_line += 1;
            } else if b == b'}' {
                close_braces_on_line += 1;
            } else if b == b';' && open_braces_on_line == 0 {
                saw_semicolon_before_open = true;
            }

            clean_buf.push(if b.is_ascii() { b as char } else { ' ' });
            i += 1;
        }

        let clean = clean_buf.trim();
        if clean.is_empty() {
            if saw_comment {
                comment_lines += 1;
            }
            continue;
        }

        code_lines += 1;
        let delta_complexity = count_branch_points(clean, language);
        file_complexity = file_complexity.saturating_add(delta_complexity);

        if pending_fn.is_none()
            && let Some(name) = detect_brace_function_name(clean, language)
        {
            pending_fn = Some(PendingFn {
                name,
                start_line: line_no,
                base_brace_depth: brace_depth,
            });
        }

        if saw_semicolon_before_open
            && let Some(p) = &pending_fn
            && brace_depth <= p.base_brace_depth
        {
            // Trait/interface/header prototype without body.
            pending_fn = None;
        }

        if open_braces_on_line > 0
            && let Some(p) = pending_fn.take()
        {
            active_fns.push(ActiveFn {
                name: p.name,
                start_line: p.start_line,
                base_depth: p.base_brace_depth,
                code_lines: 0,
                complexity: 1,
                max_nesting: 0,
            });
        }

        let line_peak_depth = brace_depth + open_braces_on_line;
        brace_depth = (brace_depth + open_braces_on_line - close_braces_on_line).max(0);

        if active_fns.is_empty() {
            // Top-level code nesting outside tracked functions (subtract 1 for module/impl shell).
            let approx_nesting = (line_peak_depth - 1).max(0) as u32;
            file_max_nesting = file_max_nesting.max(approx_nesting);
        }

        for active in &mut active_fns {
            active.code_lines += 1;
            active.complexity = active.complexity.saturating_add(delta_complexity);
            let inner_nesting = (line_peak_depth - active.base_depth - 1).max(0) as u32;
            active.max_nesting = active.max_nesting.max(inner_nesting);
            file_max_nesting = file_max_nesting.max(inner_nesting);
        }

        while let Some(top) = active_fns.last() {
            if brace_depth <= top.base_depth && line_no >= top.start_line {
                let finished = active_fns.pop().expect("checked last");
                completed_fns.push(finalize_function(finished, line_no));
            } else {
                break;
            }
        }
    }

    while let Some(unfinished) = active_fns.pop() {
        completed_fns.push(finalize_function(unfinished, total_lines.max(1)));
    }

    completed_fns.sort_by(|a, b| {
        b.risk_score
            .cmp(&a.risk_score)
            .then_with(|| b.complexity.cmp(&a.complexity))
            .then_with(|| b.code_lines.cmp(&a.code_lines))
    });

    SourceAnalysis {
        total_lines,
        code_lines,
        comment_lines,
        complexity: file_complexity,
        max_nesting: file_max_nesting,
        functions: completed_fns,
    }
}

fn analyze_indentation_source(source: &str, language: CodeLanguage) -> SourceAnalysis {
    let mut total_lines = 0u32;
    let mut code_lines = 0u32;
    let mut comment_lines = 0u32;
    let mut file_complexity = 1u32;
    let mut file_max_nesting = 0u32;
    let mut in_triple_double = false;
    let mut in_triple_single = false;

    let mut active_fns: Vec<ActiveFn> = Vec::new();
    let mut last_code_line = 1u32;
    let mut completed_fns: Vec<FunctionMetrics> = Vec::new();

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        total_lines += 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if in_triple_double {
            comment_lines += 1;
            if trimmed.contains("\"\"\"") {
                in_triple_double = false;
            }
            continue;
        }
        if in_triple_single {
            comment_lines += 1;
            if trimmed.contains("'''") {
                in_triple_single = false;
            }
            continue;
        }
        if trimmed.starts_with('#') {
            comment_lines += 1;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("\"\"\"") {
            comment_lines += 1;
            if !rest.contains("\"\"\"") {
                in_triple_double = true;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("'''") {
            comment_lines += 1;
            if !rest.contains("'''") {
                in_triple_single = true;
            }
            continue;
        }

        let indent_spaces: i32 = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .map(|c| if c == '\t' { 4 } else { 1 })
            .sum();

        while let Some(top) = active_fns.last() {
            if indent_spaces <= top.base_depth && line_no > top.start_line {
                let finished = active_fns.pop().expect("checked last");
                completed_fns.push(finalize_function(finished, last_code_line));
            } else {
                break;
            }
        }

        code_lines += 1;
        last_code_line = line_no;

        let clean = strip_inline_strings_and_hash(trimmed);
        let delta = count_branch_points(&clean, language);
        file_complexity = file_complexity.saturating_add(delta);

        if let Some(name) = detect_python_function_name(&clean) {
            active_fns.push(ActiveFn {
                name,
                start_line: line_no,
                base_depth: indent_spaces,
                code_lines: 1,
                complexity: 1 + delta,
                max_nesting: 0,
            });
            continue;
        }

        if let Some(top) = active_fns.first() {
            let rel_indent = ((indent_spaces - top.base_depth).max(0) / 4).saturating_sub(1) as u32;
            file_max_nesting = file_max_nesting.max(rel_indent);
        } else {
            let top_nesting = (indent_spaces / 4) as u32;
            file_max_nesting = file_max_nesting.max(top_nesting);
        }

        for active in &mut active_fns {
            active.code_lines += 1;
            active.complexity = active.complexity.saturating_add(delta);
            let nesting = ((indent_spaces - active.base_depth).max(0) / 4).saturating_sub(1) as u32;
            active.max_nesting = active.max_nesting.max(nesting);
        }
    }

    while let Some(unfinished) = active_fns.pop() {
        completed_fns.push(finalize_function(unfinished, last_code_line.max(1)));
    }

    completed_fns.sort_by(|a, b| {
        b.risk_score
            .cmp(&a.risk_score)
            .then_with(|| b.complexity.cmp(&a.complexity))
            .then_with(|| b.code_lines.cmp(&a.code_lines))
    });

    SourceAnalysis {
        total_lines,
        code_lines,
        comment_lines,
        complexity: file_complexity,
        max_nesting: file_max_nesting,
        functions: completed_fns,
    }
}

fn strip_inline_strings_and_hash(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'#' {
            break;
        }
        if b == b'"' || b == b'\'' {
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == quote {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push(' ');
            continue;
        }
        out.push(if b.is_ascii() { b as char } else { ' ' });
        i += 1;
    }
    out
}

fn match_char_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let rest = bytes.get(start + 1..)?;
    if rest.is_empty() {
        return None;
    }
    if rest[0] == b'\\' {
        // Escaped char literal like '\n', '\x7f', '\u{1234}'
        let limit = rest.len().min(12);
        for (offset, &ch) in rest[1..limit].iter().enumerate() {
            if ch == b'\'' {
                return Some(start + 2 + offset + 1);
            }
        }
        None
    } else {
        // Single UTF-8 char followed immediately by closing quote
        let s = std::str::from_utf8(rest).ok()?;
        let mut chars = s.chars();
        let first = chars.next()?;
        let after = chars.as_str();
        if after.starts_with('\'') {
            Some(start + 1 + first.len_utf8() + 1)
        } else {
            None
        }
    }
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn count_branch_points(clean_line: &str, language: CodeLanguage) -> u32 {
    let mut count = 0u32;
    let bytes = clean_line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if is_ident_char(b) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            let word = &clean_line[start..i];
            let is_branch = match word {
                "if" | "for" | "while" | "loop" | "case" | "catch" | "match" | "elif"
                | "except" => true,
                "and" | "or" if language.uses_indentation_blocks() => true,
                _ => false,
            };
            if is_branch {
                count += 1;
            }
            continue;
        }
        if b == b'&' && bytes.get(i + 1) == Some(&b'&') {
            count += 1;
            i += 2;
            continue;
        }
        if b == b'|' && bytes.get(i + 1) == Some(&b'|') {
            count += 1;
            i += 2;
            continue;
        }
        if b == b'?' {
            let next = bytes.get(i + 1).copied();
            // Skip optional chaining `?.` while counting Rust `?` and ternary `? ... :`
            if next != Some(b'.') && next != Some(b'?') {
                count += 1;
            } else if next == Some(b'?') {
                // Nullish coalescing `??`
                count += 1;
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    count
}

fn detect_python_function_name(clean: &str) -> Option<String> {
    let rest = clean
        .strip_prefix("def ")
        .or_else(|| clean.strip_prefix("async def "))?;
    extract_leading_identifier(rest.trim_start())
}

fn detect_brace_function_name(clean: &str, language: CodeLanguage) -> Option<String> {
    let trimmed = clean.trim_start();
    match language {
        CodeLanguage::Rust => {
            let pos = find_standalone_keyword(trimmed, "fn")?;
            let after = trimmed[pos + 2..].trim_start();
            extract_leading_identifier(after)
        }
        CodeLanguage::Go => {
            let rest = trimmed.strip_prefix("func ")?.trim_start();
            let after_receiver = if let Some(inner) = rest.strip_prefix('(') {
                let close = inner.find(')')?;
                inner[close + 1..].trim_start()
            } else {
                rest
            };
            extract_leading_identifier(after_receiver)
        }
        CodeLanguage::Kotlin => {
            let pos = find_standalone_keyword(trimmed, "fun")?;
            let after = trimmed[pos + 3..].trim_start();
            let after_generic = skip_angle_generics(after);
            extract_leading_identifier(after_generic)
        }
        CodeLanguage::Swift => {
            let pos = find_standalone_keyword(trimmed, "func")?;
            let after = trimmed[pos + 4..].trim_start();
            extract_leading_identifier(after)
        }
        CodeLanguage::TypeScript | CodeLanguage::JavaScript => {
            if let Some(pos) = find_standalone_keyword(trimmed, "function") {
                let after = trimmed[pos + 8..]
                    .trim_start()
                    .trim_start_matches('*')
                    .trim_start();
                if let Some(name) = extract_leading_identifier(after) {
                    return Some(name);
                }
            }
            // Arrow function assignment: `const foo = (...) =>`
            if trimmed.contains("=>")
                && let Some(eq_idx) = trimmed.find('=')
                && &trimmed[eq_idx..eq_idx + 2.min(trimmed.len() - eq_idx)] != "=="
                && &trimmed[eq_idx..eq_idx + 2.min(trimmed.len() - eq_idx)] != "=>"
            {
                let lhs = trimmed[..eq_idx].split(':').next().unwrap_or("").trim_end();
                if let Some(name) = extract_trailing_identifier(lhs)
                    && !is_non_function_keyword(&name)
                {
                    return Some(name);
                }
            }
            detect_c_like_method_signature(trimmed)
        }
        _ => detect_c_like_method_signature(trimmed),
    }
}

fn detect_c_like_method_signature(trimmed: &str) -> Option<String> {
    if trimmed.starts_with('#')
        || trimmed.starts_with("//")
        || trimmed.contains('=')
        || !trimmed.contains('(')
    {
        return None;
    }
    let paren = trimmed.find('(')?;
    let before_paren = trimmed[..paren].trim_end();
    let name = extract_trailing_identifier(before_paren)?;
    if is_non_function_keyword(&name) {
        return None;
    }
    // Require either preceding type/modifier token or explicit `{` on the line for class methods.
    let prefix = before_paren[..before_paren.len() - name.len()].trim();
    if prefix.is_empty() && !trimmed.ends_with('{') {
        return None;
    }
    Some(name)
}

fn find_standalone_keyword(haystack: &str, kw: &str) -> Option<usize> {
    let bytes = haystack.as_bytes();
    let kw_bytes = kw.as_bytes();
    if bytes.len() < kw_bytes.len() {
        return None;
    }
    let mut i = 0;
    while i + kw_bytes.len() <= bytes.len() {
        if &bytes[i..i + kw_bytes.len()] == kw_bytes {
            let prev_ok = i == 0 || !is_ident_char(bytes[i - 1]);
            let next_ok =
                i + kw_bytes.len() == bytes.len() || !is_ident_char(bytes[i + kw_bytes.len()]);
            if prev_ok && next_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn skip_angle_generics(s: &str) -> &str {
    let trimmed = s.trim_start();
    if !trimmed.starts_with('<') {
        return trimmed;
    }
    let mut depth = 0i32;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return trimmed[idx + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    trimmed
}

fn extract_leading_identifier(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return None;
    }
    let mut end = 1;
    while end < bytes.len() && is_ident_char(bytes[end]) {
        end += 1;
    }
    let ident = &s[..end];
    (!is_non_function_keyword(ident)).then(|| ident.to_owned())
}

fn extract_trailing_identifier(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !is_ident_char(*bytes.last()?) {
        return None;
    }
    let mut start = bytes.len();
    while start > 0 && is_ident_char(bytes[start - 1]) {
        start -= 1;
    }
    if bytes[start].is_ascii_digit() {
        return None;
    }
    Some(s[start..].to_owned())
}

fn is_non_function_keyword(word: &str) -> bool {
    matches!(
        word,
        "if" | "else"
            | "for"
            | "while"
            | "loop"
            | "switch"
            | "match"
            | "case"
            | "catch"
            | "return"
            | "sizeof"
            | "typeof"
            | "new"
            | "delete"
            | "throw"
            | "await"
            | "yield"
            | "super"
            | "macro_rules"
    )
}

fn finalize_function(active: ActiveFn, end_line: u32) -> FunctionMetrics {
    let risk_score =
        compute_function_risk(active.code_lines, active.complexity, active.max_nesting);
    FunctionMetrics {
        name: active.name,
        start_line: active.start_line,
        end_line: end_line.max(active.start_line),
        code_lines: active.code_lines.max(1),
        complexity: active.complexity.max(1),
        max_nesting: active.max_nesting,
        risk_score,
    }
}

fn compute_function_risk(code_lines: u32, complexity: u32, max_nesting: u32) -> u8 {
    let len_part = ramp(code_lines as f32, 25.0, 220.0) * 38.0;
    let cmp_part = ramp(complexity as f32, 6.0, 48.0) * 42.0;
    let nest_part = ramp(max_nesting as f32, 2.0, 7.0) * 20.0;
    (len_part + cmp_part + nest_part).round().clamp(0.0, 100.0) as u8
}

fn build_file_metrics(
    rel: &str,
    abs_path: PathBuf,
    language: CodeLanguage,
    source: &str,
    churn_commits: u32,
    max_churn: u32,
) -> Option<FileMetrics> {
    let analysis = analyze_source(source, language);
    if analysis.code_lines == 0 {
        return None;
    }

    let file_name = rel.rsplit('/').next().unwrap_or(rel).to_owned();
    let dir_path = rel
        .rfind('/')
        .map(|idx| rel[..idx].to_owned())
        .unwrap_or_default();

    let function_count = analysis.functions.len() as u32;
    let long_functions = analysis
        .functions
        .iter()
        .filter(|f| f.code_lines >= LONG_FUNCTION_LINES)
        .count() as u32;
    let complex_functions = analysis
        .functions
        .iter()
        .filter(|f| f.complexity >= HIGH_FUNCTION_COMPLEXITY || f.max_nesting >= DEEP_NESTING_LEVEL)
        .count() as u32;
    let max_fn_lines = analysis
        .functions
        .iter()
        .map(|f| f.code_lines)
        .max()
        .unwrap_or(0);
    let max_fn_complexity = analysis
        .functions
        .iter()
        .map(|f| f.complexity)
        .max()
        .unwrap_or(analysis.complexity.min(20));

    let branch_density =
        (analysis.complexity as f32) / ((analysis.code_lines as f32) / 25.0).max(1.0);
    let complexity_raw = ramp(max_fn_complexity as f32, 6.0, 52.0) * 46.0
        + ramp(branch_density, 1.8, 7.5) * 28.0
        + ramp(analysis.max_nesting as f32, 2.0, 7.0) * 26.0;
    let complexity_score = complexity_raw.round().clamp(0.0, 100.0) as u8;

    let size_part = ramp(analysis.code_lines as f32, 180.0, 2600.0) * 34.0;
    let cmp_part = (complexity_score as f32 / 100.0) * 36.0;
    let fn_smell_part = ramp(max_fn_lines as f32, 50.0, 240.0) * 15.0;

    let churn_norm = if max_churn > 0 && churn_commits > 0 {
        ((churn_commits as f32).ln_1p() / (max_churn as f32).ln_1p().max(1.0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let churn_part = churn_norm * 15.0;

    let static_base = size_part + cmp_part + fn_smell_part;
    // Hotspot amplification: frequently modified files that are already large/complex carry compounding risk.
    let hotspot_boost = if static_base >= 32.0 {
        1.0 + churn_norm * 0.16
    } else {
        1.0
    };
    let risk_score = ((static_base + churn_part) * hotspot_boost)
        .round()
        .clamp(0.0, 100.0) as u8;

    let mut tags = Vec::new();
    if analysis.code_lines >= 1200 || analysis.total_lines >= 1800 {
        tags.push(QualityTag::GodFile);
    }
    if churn_commits >= 8
        && (churn_norm >= 0.62 || churn_commits >= 15)
        && analysis.code_lines >= 200
    {
        tags.push(QualityTag::ChurnHotspot);
    }
    if max_fn_complexity >= 22 || complexity_score >= 68 {
        tags.push(QualityTag::HighComplexity);
    }
    if max_fn_lines >= LONG_FUNCTION_LINES {
        tags.push(QualityTag::LongFunction);
    }
    if analysis.max_nesting > DEEP_NESTING_LEVEL {
        tags.push(QualityTag::DeepNesting);
    }

    Some(FileMetrics {
        rel_path: rel.to_owned(),
        abs_path,
        file_name,
        dir_path,
        language,
        total_lines: analysis.total_lines,
        code_lines: analysis.code_lines,
        comment_lines: analysis.comment_lines,
        complexity: analysis.complexity,
        max_nesting: analysis.max_nesting,
        churn_commits,
        function_count,
        long_functions,
        complex_functions,
        max_fn_lines,
        max_fn_complexity,
        risk_score,
        complexity_score,
        tags,
        functions: analysis.functions,
    })
}

fn ramp(value: f32, low: f32, high: f32) -> f32 {
    if value <= low {
        0.0
    } else if value >= high {
        1.0
    } else {
        (value - low) / (high - low)
    }
}

/// 生成供 AI 会话直接消费的文件级质量诊断上下文。
pub fn format_file_diagnosis_report(file: &FileMetrics) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "[代码质量热点诊断]\n文件：{}\n语言：{}\n综合风险：{}/100（复杂度指数 {}/100）\n规模：有效代码 {} 行 · 注释 {} 行 / 总计 {} 行（函数 {} 个，最长函数 {} 行）\n控制流分支：{} · 最大嵌套深度：{} 层",
        file.rel_path,
        file.language.label(),
        file.risk_score,
        file.complexity_score,
        file.code_lines,
        file.comment_lines,
        file.total_lines,
        file.function_count,
        file.max_fn_lines,
        file.complexity,
        file.max_nesting,
    ));
    if file.churn_commits > 0 {
        out.push_str(&format!(
            "\n近 90 天 Git 提交修改：{} 次",
            file.churn_commits
        ));
    }
    if !file.tags.is_empty() {
        let labels: Vec<&str> = file.tags.iter().map(|t| t.label()).collect();
        out.push_str(&format!("\n识别标签：{}", labels.join("、")));
    }
    if !file.functions.is_empty() {
        out.push_str("\n\n重点高复杂/超长函数：");
        for func in file.functions.iter().take(5) {
            out.push_str(&format!(
                "\n- `{}` (L{}-L{})：{} 行代码，复杂度 {}，最大嵌套 {} 层",
                func.name,
                func.start_line,
                func.end_line,
                func.code_lines,
                func.complexity,
                func.max_nesting
            ));
        }
    }
    out
}

/// 生成供 AI 会话直接消费的单函数重构诊断上下文。
pub fn format_function_diagnosis_report(entry: &FunctionRankEntry) -> String {
    format!(
        "[复杂函数重构诊断]\n位置：{}:L{}-L{}\n函数：`{}`\n风险评分：{}/100\n有效代码行数：{} 行\n圈复杂度近似值：{}\n最大嵌套深度：{} 层",
        entry.rel_path,
        entry.func.start_line,
        entry.func.end_line,
        entry.func.name,
        entry.func.risk_score,
        entry.func.code_lines,
        entry.func.complexity,
        entry.func.max_nesting,
    )
}

/// 标准 Squarified Treemap 布局算法（Bruls, Huizing, van Wijk）。
/// `items` 为 `(index, weight)` 列表，返回填满 `(0, 0, width, height)` 的近似正方形矩形列表。
pub fn layout_treemap(items: &[(usize, f32)], width: f32, height: f32) -> Vec<TreemapRect> {
    if items.is_empty()
        || width <= 1.0
        || height <= 1.0
        || !width.is_finite()
        || !height.is_finite()
    {
        return Vec::new();
    }

    let mut positive: Vec<(usize, f32)> = items
        .iter()
        .copied()
        .filter(|(_, w)| w.is_finite() && *w > 0.0)
        .collect();
    if positive.is_empty() {
        return Vec::new();
    }
    positive.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    let total_weight: f32 = positive.iter().map(|(_, w)| *w).sum();
    if total_weight <= 0.0 {
        return Vec::new();
    }
    let scale = (width * height) / total_weight;
    let scaled: Vec<(usize, f32)> = positive
        .into_iter()
        .map(|(idx, w)| (idx, (w * scale).max(0.001)))
        .collect();

    let mut out = Vec::with_capacity(scaled.len());
    let mut rem_x = 0.0f32;
    let mut rem_y = 0.0f32;
    let mut rem_w = width;
    let mut rem_h = height;

    let mut cursor = 0usize;
    while cursor < scaled.len() && rem_w > 0.5 && rem_h > 0.5 {
        let short_side = rem_w.min(rem_h);
        let mut row_end = cursor + 1;
        let mut row_sum = scaled[cursor].1;
        let mut row_min = scaled[cursor].1;
        let mut row_max = scaled[cursor].1;
        let mut current_worst = worst_aspect(row_sum, row_min, row_max, short_side);

        while row_end < scaled.len() {
            let next_area = scaled[row_end].1;
            let next_sum = row_sum + next_area;
            let next_min = row_min.min(next_area);
            let next_max = row_max.max(next_area);
            let next_worst = worst_aspect(next_sum, next_min, next_max, short_side);
            if next_worst <= current_worst {
                row_sum = next_sum;
                row_min = next_min;
                row_max = next_max;
                current_worst = next_worst;
                row_end += 1;
            } else {
                break;
            }
        }

        let horizontal_strip = rem_w >= rem_h;
        if horizontal_strip {
            // Lay out a vertical column strip on the left of `rem` with width = row_sum / rem_h
            let strip_w = (row_sum / rem_h.max(0.001)).clamp(0.0, rem_w);
            let mut y = rem_y;
            for (i, &(index, area)) in scaled[cursor..row_end].iter().enumerate() {
                let h = if i + 1 == row_end - cursor {
                    (rem_y + rem_h - y).max(0.0)
                } else if strip_w > 0.0 {
                    (area / strip_w).clamp(0.0, (rem_y + rem_h - y).max(0.0))
                } else {
                    0.0
                };
                out.push(TreemapRect {
                    index,
                    x: rem_x,
                    y,
                    w: strip_w,
                    h,
                });
                y += h;
            }
            rem_x += strip_w;
            rem_w = (rem_w - strip_w).max(0.0);
        } else {
            // Lay out a horizontal row strip at the top of `rem` with height = row_sum / rem_w
            let strip_h = (row_sum / rem_w.max(0.001)).clamp(0.0, rem_h);
            let mut x = rem_x;
            for (i, &(index, area)) in scaled[cursor..row_end].iter().enumerate() {
                let w = if i + 1 == row_end - cursor {
                    (rem_x + rem_w - x).max(0.0)
                } else if strip_h > 0.0 {
                    (area / strip_h).clamp(0.0, (rem_x + rem_w - x).max(0.0))
                } else {
                    0.0
                };
                out.push(TreemapRect {
                    index,
                    x,
                    y: rem_y,
                    w,
                    h: strip_h,
                });
                x += w;
            }
            rem_y += strip_h;
            rem_h = (rem_h - strip_h).max(0.0);
        }

        cursor = row_end;
    }

    out
}

fn worst_aspect(sum: f32, min_area: f32, max_area: f32, side: f32) -> f32 {
    if sum <= 0.0 || min_area <= 0.0 || side <= 0.0 {
        return f32::INFINITY;
    }
    let s2 = sum * sum;
    let w2 = side * side;
    ((w2 * max_area) / s2).max(s2 / (w2 * min_area))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_lifetimes_and_comments_do_not_corrupt_function_metrics() {
        let src = r#"
            // Header comment with fake fn ignored() { if true {} }
            pub struct Holder<'a> {
                label: &'a str,
            }

            impl<'a> Holder<'a> {
                pub fn evaluate(&self, x: i32, y: i32) -> &'static str {
                    let quote = "if && || match { not real code }";
                    let ch = '{';
                    if x > 0 && y > 0 {
                        for i in 0..x {
                            if i % 2 == 0 {
                                return "even";
                            }
                        }
                    }
                    let _ = quote.len() + (ch as usize);
                    "fallback"
                }
            }
        "#;

        let res = analyze_source(src, CodeLanguage::Rust);
        assert_eq!(res.functions.len(), 1);
        let f = &res.functions[0];
        assert_eq!(f.name, "evaluate");
        assert!(
            f.complexity >= 5,
            "expected branches counted, got {}",
            f.complexity
        );
        assert_eq!(f.max_nesting, 3);
        assert!(res.comment_lines >= 1);
    }

    #[test]
    fn python_indentation_extracts_functions_and_nesting() {
        let src = r#"
# Python module comment
def clean_helper(items):
    """Docstring block"""
    total = 0
    for item in items:
        if item > 0 and item < 100:
            total += item
    return total

async def tiny():
    return 1
"#;
        let res = analyze_source(src, CodeLanguage::Python);
        assert_eq!(res.functions.len(), 2);
        let main_fn = res
            .functions
            .iter()
            .find(|f| f.name == "clean_helper")
            .expect("clean_helper detected");
        assert!(main_fn.complexity >= 4);
        assert_eq!(main_fn.max_nesting, 2);
    }

    #[test]
    fn squarified_treemap_fills_canvas_within_bounds() {
        let items = vec![
            (0, 600.0),
            (1, 600.0),
            (2, 400.0),
            (3, 300.0),
            (4, 200.0),
            (5, 100.0),
        ];
        let rects = layout_treemap(&items, 400.0, 240.0);
        assert_eq!(rects.len(), 6);
        let mut area_sum = 0.0f32;
        for r in &rects {
            assert!(r.x >= -0.01 && r.y >= -0.01);
            assert!(r.x + r.w <= 400.05 && r.y + r.h <= 240.05);
            assert!(r.w > 0.0 && r.h > 0.0);
            area_sum += r.w * r.h;
        }
        assert!((area_sum - 400.0 * 240.0).abs() < 1.0);
    }

    #[test]
    fn analyze_workspace_ranks_complex_files_and_skips_ignored_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src").join("engine");
        let ignored_dir = dir.path().join("node_modules").join("pkg");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&ignored_dir).unwrap();

        // Ignored file should never appear
        fs::write(
            ignored_dir.join("index.js"),
            "function ignored() { if (a) {} }\n",
        )
        .unwrap();

        // Small clean file
        fs::write(
            dir.path().join("src").join("clean.rs"),
            "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
        )
        .unwrap();

        // Complex file with deep nesting and many branches
        let mut heavy =
            String::from("pub fn monster(items: &[i32]) -> i32 {\n    let mut acc = 0;\n");
        for i in 0..30 {
            heavy.push_str(&format!(
                "    if items.len() > {i} && items[{i}] > 0 {{\n        for v in items {{\n            if *v % 2 == 0 || *v > 10 {{\n                if *v > 100 {{\n                    acc += *v;\n                }}\n            }}\n        }}\n    }}\n"
            ));
        }
        heavy.push_str("    acc\n}\n");
        fs::write(src_dir.join("heavy.rs"), heavy).unwrap();

        let insights = analyze_workspace(dir.path()).unwrap();
        assert_eq!(insights.files.len(), 2);
        assert_eq!(insights.files[0].file_name, "heavy.rs");
        assert!(insights.files[0].risk_score > insights.files[1].risk_score);
        assert!(!insights.top_functions.is_empty());
        assert_eq!(insights.top_functions[0].func.name, "monster");
        assert_eq!(insights.files_in_scope("src/engine").len(), 1);
    }
}
