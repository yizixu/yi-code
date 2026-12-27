mod coupling;
mod duplication;
mod source;

pub use coupling::{COCHANGE_MIN_FILE_COMMITS, CoChangeLink, CouplingKind, WorkspaceCouplingPair};
pub use duplication::DuplicateMatch;
pub use source::{CapabilityTier, CodeLanguage, FileRole};

use crate::git;
use coupling::{FileMetaView, analyze_git_coupling};
use duplication::analyze_patchability;
use source::{
    ParsedFunction, ParsedSource, build_fan_in_map, classify_file_role, is_generic_symbol_name,
    large_window_token_ratio, parse_source, resolve_local_imports,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Instant, UNIX_EPOCH},
};
use yi_session::{i18n::t, tf};

const MAX_SOURCE_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_AVG_LINE_BYTES: usize = 450;
const GIT_HISTORY_DAYS: u32 = 90;
const GIT_HISTORY_MAX_COMMITS: usize = 1000;

pub const READ_BUDGET_TOKENS: u32 = 3_000;
pub const LARGE_WINDOW_TOKENS: u32 = 1_500;
pub const HUGE_WINDOW_TOKENS: u32 = 3_000;
pub const SEVERE_WINDOW_TOKENS: u32 = 6_000;
pub const LONG_FILE_TOKENS: u32 = 12_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorMetric {
    #[default]
    Difficulty,
    EditWindow,
    ChangeCoupling,
    Patchability,
    Verifiability,
}

impl ColorMetric {
    pub const ALL: [Self; 5] = [
        Self::Difficulty,
        Self::EditWindow,
        Self::ChangeCoupling,
        Self::Patchability,
        Self::Verifiability,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Difficulty => t("Difficulty", "接手难度"),
            Self::EditWindow => t("Edit window", "编辑窗口"),
            Self::ChangeCoupling => t("Co-change", "修改联动"),
            Self::Patchability => t("Patchability", "补丁歧义"),
            Self::Verifiability => t("Verification", "验证入口"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerificationLevel {
    /// 测试体直接调用或引用目标符号（0 分难度）
    Direct,
    /// 关联测试明确引用目标模块/文件（25 分难度）
    StrongRelated,
    /// 同文件/同模块存在测试，或存在稳定共变测试（55 分难度）
    Nearby,
    /// 受支持完整扫描后未找到相关测试入口（90 分难度）
    NotFound,
    /// 非生产文件或语言不支持（不计分）
    Unknown,
}

impl VerificationLevel {
    pub fn score(self) -> Option<f32> {
        match self {
            Self::Direct => Some(0.0),
            Self::StrongRelated => Some(25.0),
            Self::Nearby => Some(55.0),
            Self::NotFound => Some(90.0),
            Self::Unknown => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Direct => t("Direct test", "直接验证"),
            Self::StrongRelated => t("Strong test", "强关联测试"),
            Self::Nearby => t("Nearby test", "邻近测试"),
            Self::NotFound => t("No test found", "未发现入口"),
            Self::Unknown => t("N/A", "不适用"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagSeverity {
    Medium,
    High,
    Severe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EvidenceKind {
    LongFile,
    HugeEditWindow,
    SevereEditWindow,
    ConcentratedLargeWindows,
    CrossLayerCoChange,
    HighFanIn,
    DuplicateImplementation,
    AmbiguousPatchAnchors,
    MissingDirectVerification,
    NoVerificationEntry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EvidenceTag {
    pub kind: EvidenceKind,
    pub title: String,
    pub detail: String,
    pub severity: TagSeverity,
    pub target_rel_path: Option<String>,
    pub target_line: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataStatusTag {
    InsufficientHistory,
    LimitedStructure,
    TestCode,
    SmokeScript,
}

impl DataStatusTag {
    pub fn label(self) -> &'static str {
        match self {
            Self::InsufficientHistory => t("Low history", "历史不足"),
            Self::LimitedStructure => t("Limited parse", "结构识别有限"),
            Self::TestCode => t("Test code", "测试代码"),
            Self::SmokeScript => t("Smoke script", "烟测脚本"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FunctionWindow {
    pub name: String,
    pub start_line: u32,
    pub end_line: u32,
    pub tokens: u32,
    pub code_lines: u32,
    pub verification: VerificationLevel,
    pub verified_by: Option<String>,
}

#[derive(Clone, Debug)]
pub struct FileFingerprint {
    pub len: u64,
    pub modified_secs: u64,
}

#[derive(Clone, Debug)]
pub struct FileMetrics {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub file_name: String,
    pub dir_path: String,
    pub language: CodeLanguage,
    pub capability: CapabilityTier,
    pub role: FileRole,
    pub fingerprint: FileFingerprint,

    // A. 上下文局部性
    pub total_lines: u32,
    pub total_tokens: u32,
    pub read_slices: u32,
    pub max_fn_tokens: u32,
    pub large_window_ratio: f32,
    pub huge_window_count: usize,

    // B. 修改联动
    pub coupling_links: Vec<CoChangeLink>,
    pub fan_in_files: Vec<String>,
    pub coupling_score: Option<u8>,

    // C. 补丁可定位性
    pub duplicate_ratio: f32,
    pub ambiguous_anchor_ratio: f32,
    pub duplicates: Vec<DuplicateMatch>,
    pub patchability_score: Option<u8>,

    // D. 验证可发现性
    pub inline_test_count: usize,
    pub related_test_files: Vec<String>,
    pub unverified_focus_fns: usize,
    pub verification_level: VerificationLevel,
    pub verifiability_score: Option<u8>,

    // 综合 AI 接手难度与可用度
    pub difficulty_score: Option<u8>,
    pub evidence_coverage: u8,
    pub evidence_tags: Vec<EvidenceTag>,
    pub status_tags: Vec<DataStatusTag>,
    pub functions: Vec<FunctionWindow>,
}

impl FileMetrics {
    pub fn is_high_difficulty(&self) -> bool {
        self.difficulty_score.is_some_and(|s| s >= 60)
    }

    pub fn difficulty_grade(&self) -> &'static str {
        match self.difficulty_score {
            None => t("Insufficient data", "数据不足"),
            Some(0..=29) => t("Easy", "易接手"),
            Some(30..=59) => t("Moderate", "需关注"),
            Some(60..=79) => t("Hard", "较难接手"),
            Some(_) => t("Very hard", "高难度"),
        }
    }

    pub fn evidence_coverage_label(&self) -> &'static str {
        match self.evidence_coverage {
            85..=100 => t("Full evidence", "证据充分"),
            60..=84 => t("Partial evidence", "部分证据"),
            _ => t("Limited evidence", "证据有限"),
        }
    }

    /// 固定绝对阈值映射为 0.0..=1.0 强度（`None` 表示数据不足或不适用，UI 呈中性灰）。
    pub fn color_intensity(&self, metric: ColorMetric) -> Option<f32> {
        match metric {
            ColorMetric::Difficulty => self.difficulty_score.map(|s| s as f32 / 100.0),
            ColorMetric::EditWindow => {
                if self.capability == CapabilityTier::L1Text || self.functions.is_empty() {
                    None
                } else {
                    Some(ramp(self.max_fn_tokens as f32, 600.0, 4500.0))
                }
            }
            ColorMetric::ChangeCoupling => self.coupling_score.map(|s| s as f32 / 100.0),
            ColorMetric::Patchability => self.patchability_score.map(|s| s as f32 / 100.0),
            ColorMetric::Verifiability => self.verifiability_score.map(|s| s as f32 / 100.0),
        }
    }

    pub fn sort_key(&self, metric: ColorMetric) -> u64 {
        let primary = match metric {
            ColorMetric::Difficulty => self.difficulty_score.map_or(0, u64::from),
            ColorMetric::EditWindow => {
                if self.capability == CapabilityTier::L1Text {
                    0
                } else {
                    self.max_fn_tokens as u64
                }
            }
            ColorMetric::ChangeCoupling => self.coupling_score.map_or(0, u64::from),
            ColorMetric::Patchability => self.patchability_score.map_or(0, u64::from),
            ColorMetric::Verifiability => self.verifiability_score.map_or(0, u64::from),
        };
        primary * 1_000_000 + (self.total_tokens as u64)
    }

    /// 检查磁盘文件自上次扫描以来是否已被修改（防止诊断报告传入过期行号）。
    pub fn is_stale_on_disk(&self) -> bool {
        let Ok(meta) = fs::metadata(&self.abs_path) else {
            return true;
        };
        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        meta.len() != self.fingerprint.len || modified_secs != self.fingerprint.modified_secs
    }
}

#[derive(Clone, Debug)]
pub struct FunctionRankEntry {
    pub rel_path: String,
    pub abs_path: PathBuf,
    pub func: FunctionWindow,
    pub related_tests: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ModuleSummary {
    pub dir_path: String,
    pub display_name: String,
    pub file_count: usize,
    pub total_tokens: u64,
    pub high_difficulty_files: usize,
}

#[derive(Clone, Debug)]
pub struct WorkspaceInsights {
    pub root: PathBuf,
    pub is_git: bool,
    pub scan_ms: u128,
    pub valid_commit_count: usize,
    pub skipped_large_commits: usize,
    pub files: Vec<FileMetrics>,
    pub coupling_pairs: Vec<WorkspaceCouplingPair>,
    pub modules: Vec<ModuleSummary>,
    pub total_tokens: u64,
    pub high_difficulty_files: usize,
    pub high_difficulty_tokens: u64,
    pub huge_window_functions: usize,
    pub verification_pending_functions: usize,
    pub avg_evidence_coverage: u8,
}

impl WorkspaceInsights {
    pub fn high_difficulty_token_percent(&self) -> u8 {
        if self.total_tokens == 0 {
            0
        } else {
            ((self.high_difficulty_tokens as f64 / self.total_tokens as f64) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8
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

    /// 先按目录范围过滤，再对所有生产函数按编辑窗口 Token 降序取 Top K（避免子目录大函数被全局截断）。
    pub fn top_edit_windows_in_scope(
        &self,
        scope_dir: &str,
        limit: usize,
    ) -> Vec<FunctionRankEntry> {
        let mut out = Vec::new();
        for idx in self.files_in_scope(scope_dir) {
            let file = &self.files[idx];
            if file.role != FileRole::Production || file.capability == CapabilityTier::L1Text {
                continue;
            }
            for func in &file.functions {
                if func.tokens >= 180 {
                    out.push(FunctionRankEntry {
                        rel_path: file.rel_path.clone(),
                        abs_path: file.abs_path.clone(),
                        func: func.clone(),
                        related_tests: file.related_test_files.clone(),
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            b.func
                .tokens
                .cmp(&a.func.tokens)
                .then_with(|| a.rel_path.cmp(&b.rel_path))
        });
        out.truncate(limit);
        out
    }

    /// 筛选验证证据弱（Nearby / NotFound）且编辑窗口较大的生产函数榜单。
    pub fn verification_pending_in_scope(
        &self,
        scope_dir: &str,
        limit: usize,
    ) -> Vec<FunctionRankEntry> {
        let mut out = Vec::new();
        for idx in self.files_in_scope(scope_dir) {
            let file = &self.files[idx];
            if file.role != FileRole::Production || file.capability == CapabilityTier::L1Text {
                continue;
            }
            for func in &file.functions {
                if matches!(
                    func.verification,
                    VerificationLevel::NotFound | VerificationLevel::Nearby
                ) && func.tokens >= 200
                {
                    out.push(FunctionRankEntry {
                        rel_path: file.rel_path.clone(),
                        abs_path: file.abs_path.clone(),
                        func: func.clone(),
                        related_tests: file.related_test_files.clone(),
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            let rank = |lvl: VerificationLevel| match lvl {
                VerificationLevel::NotFound => 2u8,
                VerificationLevel::Nearby => 1,
                _ => 0,
            };
            rank(b.func.verification)
                .cmp(&rank(a.func.verification))
                .then_with(|| b.func.tokens.cmp(&a.func.tokens))
        });
        out.truncate(limit);
        out
    }

    /// 过滤当前目录下的跨文件修改联动对。
    pub fn coupling_pairs_in_scope(
        &self,
        scope_dir: &str,
        limit: usize,
    ) -> Vec<&WorkspaceCouplingPair> {
        let scope = scope_dir.trim_matches('/');
        let matches_scope = |p: &str| {
            scope.is_empty()
                || p == scope
                || p.strip_prefix(scope)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        self.coupling_pairs
            .iter()
            .filter(|pair| matches_scope(&pair.file_a) || matches_scope(&pair.file_b))
            .take(limit)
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

/// 扫描整个工作区并按《AI Maintainability v1》规范计算四维接手难度与可执行证据。
pub fn analyze_workspace(root: &Path) -> anyhow::Result<WorkspaceInsights> {
    let started = Instant::now();
    let (candidate_paths, is_git) = match git::list_workspace_files(root) {
        Ok(list) => (list, true),
        Err(_) => (walk_workspace_files(root), false),
    };

    struct RawFile {
        rel_path: String,
        abs_path: PathBuf,
        file_name: String,
        dir_path: String,
        language: CodeLanguage,
        role: FileRole,
        fingerprint: FileFingerprint,
        source: String,
        parsed: ParsedSource,
    }

    let mut raw_files: Vec<RawFile> = Vec::new();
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
        let source = String::from_utf8_lossy(&bytes).into_owned();
        let line_count = source.lines().count().max(1);
        if bytes.len() / line_count > MAX_AVG_LINE_BYTES && line_count < 80 {
            continue;
        }

        let modified_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        let role = classify_file_role(&rel);
        let parsed = parse_source(&source, language, role);
        if parsed.total_tokens == 0 {
            continue;
        }

        let file_name = rel.rsplit('/').next().unwrap_or(&rel).to_owned();
        let dir_path = rel
            .rfind('/')
            .map(|idx| rel[..idx].to_owned())
            .unwrap_or_default();

        raw_files.push(RawFile {
            rel_path: rel,
            abs_path,
            file_name,
            dir_path,
            language,
            role,
            fingerprint: FileFingerprint {
                len: meta.len(),
                modified_secs,
            },
            source,
            parsed,
        });
    }

    // 1. 解析本地显式引用与直接扇入
    let known_files: HashSet<String> = raw_files.iter().map(|f| f.rel_path.clone()).collect();
    let mut imports_by_file: HashMap<String, Vec<String>> = HashMap::new();
    let mut explicit_edges: HashSet<(String, String)> = HashSet::new();
    for rf in &raw_files {
        let resolved = resolve_local_imports(
            &rf.rel_path,
            rf.language,
            &rf.parsed.raw_imports,
            &known_files,
        );
        for target in &resolved {
            explicit_edges.insert((rf.rel_path.clone(), target.clone()));
        }
        imports_by_file.insert(rf.rel_path.clone(), resolved);
    }
    let fan_in_map = build_fan_in_map(&imports_by_file);

    // 2. 一趟 Git 提交历史扫描 + 大提交过滤 + Lift 共变分析
    let commits = if is_git {
        git::recent_commit_history(root, GIT_HISTORY_DAYS, GIT_HISTORY_MAX_COMMITS)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let meta_views: Vec<FileMetaView<'_>> = raw_files
        .iter()
        .map(|f| FileMetaView {
            rel_path: f.rel_path.as_str(),
            file_name: f.file_name.as_str(),
            dir_path: f.dir_path.as_str(),
            language: f.language,
            role: f.role,
        })
        .collect();
    let coupling_report = analyze_git_coupling(&commits, &meta_views, &explicit_edges);

    // 3. 精确重复代码块与同文件补丁锚点歧义
    let all_rel_paths: Vec<String> = raw_files.iter().map(|f| f.rel_path.clone()).collect();
    let all_clean_lines: Vec<Vec<source::CleanLine>> = raw_files
        .iter()
        .map(|f| f.parsed.clean_lines.clone())
        .collect();
    let patch_reports = analyze_patchability(&all_rel_paths, &all_clean_lines);

    // 4. 构建测试文件索引，支撑符号级与模块级验证可发现性
    let test_file_indices: Vec<usize> = raw_files
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (f.role != FileRole::Production).then_some(i))
        .collect();
    let mut dir_to_test_files: HashMap<String, Vec<usize>> = HashMap::new();
    for &ti in &test_file_indices {
        dir_to_test_files
            .entry(raw_files[ti].dir_path.clone())
            .or_default()
            .push(ti);
    }
    let idx_by_path: HashMap<&str, usize> = raw_files
        .iter()
        .enumerate()
        .map(|(i, f)| (f.rel_path.as_str(), i))
        .collect();

    // 5. 逐文件汇总四维指标与可执行证据标签
    let mut files = Vec::with_capacity(raw_files.len());
    for (idx, rf) in raw_files.iter().enumerate() {
        let capability = rf.language.capability();
        let read_slices = rf.parsed.total_tokens.div_ceil(READ_BUDGET_TOKENS).max(1);
        let prod_fns_raw: Vec<ParsedFunction> = rf
            .parsed
            .functions
            .iter()
            .filter(|f| !f.is_test)
            .cloned()
            .collect();
        let inline_test_count = rf.parsed.functions.iter().filter(|f| f.is_test).count();

        let max_fn_tokens = prod_fns_raw.iter().map(|f| f.tokens).max().unwrap_or(0);
        let huge_window_count = prod_fns_raw
            .iter()
            .filter(|f| f.tokens > HUGE_WINDOW_TOKENS)
            .count();
        let large_window_ratio =
            large_window_token_ratio(&rf.source, &prod_fns_raw, LARGE_WINDOW_TOKENS);

        // 维度 A：上下文局部性 C (40%)
        let context_score = if capability != CapabilityTier::L1Text && !prod_fns_raw.is_empty() {
            let s = 0.65 * ramp(max_fn_tokens as f32, 600.0, 4500.0) * 100.0
                + 0.20 * ramp(large_window_ratio, 0.10, 0.70) * 100.0
                + 0.15 * ramp(rf.parsed.prod_tokens as f32, 3000.0, 24000.0) * 100.0;
            Some(s.round().clamp(0.0, 100.0) as u8)
        } else if rf.role == FileRole::Production && rf.parsed.total_tokens > 0 {
            // L1 语言或无函数纯声明文件：仅按全文阅读规模保守评估，不以全文冒充最大函数窗口
            let s = ramp(rf.parsed.prod_tokens as f32, 3000.0, 24000.0) * 80.0;
            Some(s.round().clamp(0.0, 100.0) as u8)
        } else {
            None
        };

        // 维度 B：修改联动 B (25%)
        let coupling_summary = coupling_report
            .by_file
            .get(&rf.rel_path)
            .cloned()
            .unwrap_or_default();
        let fan_in_files = fan_in_map.get(&rf.rel_path).cloned().unwrap_or_default();
        let fan_in_count = fan_in_files.len();
        let has_enough_history =
            is_git && coupling_summary.valid_commits >= COCHANGE_MIN_FILE_COMMITS;
        let coupling_score = if rf.role != FileRole::Production {
            None
        } else if has_enough_history {
            let s = 0.80 * ramp(coupling_summary.effective_strength_sum, 0.2, 2.5) * 100.0
                + 0.20 * ramp(fan_in_count as f32, 3.0, 20.0) * 100.0;
            Some(s.round().clamp(0.0, 100.0) as u8)
        } else if capability == CapabilityTier::L3Linked && fan_in_count > 0 {
            // 历史样本不足但已有明确的高扇入引用时，不伪造历史 0 分，保留 None 并在标签中注明「历史不足」
            None
        } else {
            None
        };

        // 维度 C：补丁可定位性 P (20%)
        let patch = &patch_reports[idx];
        let patchability_score = if rf.parsed.code_lines >= 10 {
            let s = 0.60 * ramp(patch.duplicate_ratio, 0.03, 0.25) * 100.0
                + 0.40 * ramp(patch.ambiguous_anchor_ratio, 0.02, 0.15) * 100.0;
            Some(s.round().clamp(0.0, 100.0) as u8)
        } else {
            None
        };

        // 维度 D：验证可发现性 V (15%)
        // 收集关联测试文件：显式导入本文件的测试、共变关联测试、同目录测试、命名对应测试
        let mut strong_test_indices: Vec<usize> = Vec::new();
        let mut nearby_test_indices: Vec<usize> = Vec::new();
        let mut related_test_files_set: HashSet<String> = HashSet::new();

        for importer in &fan_in_files {
            if let Some(&ti) = idx_by_path.get(importer.as_str())
                && raw_files[ti].role != FileRole::Production
            {
                strong_test_indices.push(ti);
                related_test_files_set.insert(importer.clone());
            }
        }
        for link in &coupling_summary.related_test_links {
            if let Some(&ti) = idx_by_path.get(link.peer_rel_path.as_str()) {
                nearby_test_indices.push(ti);
                related_test_files_set.insert(link.peer_rel_path.clone());
            }
        }
        if let Some(dir_tests) = dir_to_test_files.get(&rf.dir_path) {
            for &ti in dir_tests {
                if ti != idx {
                    nearby_test_indices.push(ti);
                    related_test_files_set.insert(raw_files[ti].rel_path.clone());
                }
            }
        }
        // 命名对应测试文件（例如 `src/foo.rs` <-> `tests/foo.rs` 或 `foo.test.ts`）
        let base_stem = rf
            .file_name
            .split('.')
            .next()
            .unwrap_or(&rf.file_name)
            .to_ascii_lowercase();
        for &ti in &test_file_indices {
            if ti == idx {
                continue;
            }
            let t_name = raw_files[ti].file_name.to_ascii_lowercase();
            if base_stem.len() >= 3
                && (t_name.starts_with(&format!("{base_stem}."))
                    || t_name.starts_with(&format!("{base_stem}_test"))
                    || t_name == format!("test_{base_stem}.py")
                    || t_name == format!("{base_stem}.rs"))
                && !strong_test_indices.contains(&ti)
            {
                strong_test_indices.push(ti);
                related_test_files_set.insert(raw_files[ti].rel_path.clone());
            }
        }

        let mut related_test_files: Vec<String> = related_test_files_set.into_iter().collect();
        related_test_files.sort();

        // 为每个生产函数评估验证证据等级
        let mut functions: Vec<FunctionWindow> = prod_fns_raw
            .iter()
            .map(|f| {
                if rf.role != FileRole::Production || capability == CapabilityTier::L1Text {
                    return FunctionWindow {
                        name: f.name.clone(),
                        start_line: f.start_line,
                        end_line: f.end_line,
                        tokens: f.tokens,
                        code_lines: f.code_lines,
                        verification: VerificationLevel::Unknown,
                        verified_by: None,
                    };
                }
                let (verification, verified_by) = evaluate_function_verification(
                    &f.name,
                    rf.parsed.has_inline_tests,
                    &rf.parsed.test_identifiers,
                    &strong_test_indices,
                    &nearby_test_indices,
                    &raw_files
                        .iter()
                        .map(|x| (&x.rel_path, &x.parsed.test_identifiers))
                        .collect::<Vec<_>>(),
                );
                FunctionWindow {
                    name: f.name.clone(),
                    start_line: f.start_line,
                    end_line: f.end_line,
                    tokens: f.tokens,
                    code_lines: f.code_lines,
                    verification,
                    verified_by,
                }
            })
            .collect();

        functions.sort_by(|a, b| {
            b.tokens
                .cmp(&a.tokens)
                .then_with(|| a.start_line.cmp(&b.start_line))
        });

        // 取编辑窗口最大的前 3 个生产函数按窗口 Token 加权计算文件验证分 V
        let focus_fns: Vec<&FunctionWindow> = functions
            .iter()
            .filter(|f| f.verification.score().is_some())
            .take(3)
            .collect();
        let unverified_focus_fns = focus_fns
            .iter()
            .filter(|f| {
                matches!(
                    f.verification,
                    VerificationLevel::NotFound | VerificationLevel::Nearby
                )
            })
            .count();

        let (verifiability_score, verification_level) =
            if rf.role != FileRole::Production || capability == CapabilityTier::L1Text {
                (None, VerificationLevel::Unknown)
            } else if !focus_fns.is_empty() {
                let mut w_sum = 0.0f32;
                let mut v_sum = 0.0f32;
                for f in &focus_fns {
                    let w = (f.tokens.max(1)) as f32;
                    w_sum += w;
                    v_sum += w * f.verification.score().unwrap_or(0.0);
                }
                let avg = (v_sum / w_sum.max(1.0)).round().clamp(0.0, 100.0) as u8;
                let level = if avg <= 12 {
                    VerificationLevel::Direct
                } else if avg <= 38 {
                    VerificationLevel::StrongRelated
                } else if avg <= 70 {
                    VerificationLevel::Nearby
                } else {
                    VerificationLevel::NotFound
                };
                (Some(avg), level)
            } else {
                // 无已识别生产函数（例如常量/类型定义文件），按模块级测试存在性判定
                let level = if !strong_test_indices.is_empty() {
                    VerificationLevel::StrongRelated
                } else if rf.parsed.has_inline_tests || !nearby_test_indices.is_empty() {
                    VerificationLevel::Nearby
                } else {
                    VerificationLevel::NotFound
                };
                (level.score().map(|s| s.round() as u8), level)
            };

        // 综合 AI 接手难度（按可用维度做权重归一化，并记录指标可用度）
        let dims = [
            (0.40f32, context_score),
            (0.25f32, coupling_score),
            (0.20f32, patchability_score),
            (0.15f32, verifiability_score),
        ];
        let mut avail_w = 0.0f32;
        let mut weighted_s = 0.0f32;
        for (w, score_opt) in dims {
            if let Some(s) = score_opt {
                avail_w += w;
                weighted_s += w * (s as f32);
            }
        }
        let evidence_coverage = (avail_w * 100.0).round().clamp(0.0, 100.0) as u8;
        let difficulty_score = if avail_w >= 0.35 && rf.role == FileRole::Production {
            Some((weighted_s / avail_w).round().clamp(0.0, 100.0) as u8)
        } else {
            None
        };

        // 生成带证据载荷的坏味道标签（控制在 10 种核心标签内）与中性数据状态标签
        let mut evidence_tags = Vec::new();
        let mut status_tags = Vec::new();

        match rf.role {
            FileRole::Test => status_tags.push(DataStatusTag::TestCode),
            FileRole::SmokeScript => status_tags.push(DataStatusTag::SmokeScript),
            FileRole::Production => {}
        }
        if capability == CapabilityTier::L1Text {
            status_tags.push(DataStatusTag::LimitedStructure);
        }
        if rf.role == FileRole::Production && !has_enough_history {
            status_tags.push(DataStatusTag::InsufficientHistory);
        }

        if rf.role == FileRole::Production {
            if let Some(top_fn) = functions.first() {
                if top_fn.tokens > SEVERE_WINDOW_TOKENS {
                    evidence_tags.push(EvidenceTag {
                        kind: EvidenceKind::SevereEditWindow,
                        title: t("Severe edit window", "极大编辑窗口").into(),
                        detail: format!(
                            "`{}` · {} T",
                            top_fn.name,
                            format_tokens_short(top_fn.tokens)
                        ),
                        severity: TagSeverity::Severe,
                        target_rel_path: Some(rf.rel_path.clone()),
                        target_line: Some(top_fn.start_line),
                    });
                } else if top_fn.tokens > HUGE_WINDOW_TOKENS {
                    evidence_tags.push(EvidenceTag {
                        kind: EvidenceKind::HugeEditWindow,
                        title: t("Huge edit window", "超大编辑窗口").into(),
                        detail: format!(
                            "`{}` · {} T",
                            top_fn.name,
                            format_tokens_short(top_fn.tokens)
                        ),
                        severity: TagSeverity::High,
                        target_rel_path: Some(rf.rel_path.clone()),
                        target_line: Some(top_fn.start_line),
                    });
                }
            }
            if rf.parsed.total_tokens > LONG_FILE_TOKENS {
                evidence_tags.push(EvidenceTag {
                    kind: EvidenceKind::LongFile,
                    title: t("Long file", "全文过长").into(),
                    detail: tf!(
                        "{} T · {} slices",
                        "{} T · {} 切片",
                        format_tokens_short(rf.parsed.total_tokens),
                        read_slices
                    ),
                    severity: TagSeverity::Medium,
                    target_rel_path: Some(rf.rel_path.clone()),
                    target_line: Some(1),
                });
            }
            if large_window_ratio > 0.50 && !functions.is_empty() {
                evidence_tags.push(EvidenceTag {
                    kind: EvidenceKind::ConcentratedLargeWindows,
                    title: t("Dense large windows", "大窗口集中").into(),
                    detail: tf!(
                        "{}% prod code > 1.5k T",
                        "{}% 生产代码超 1.5k T",
                        (large_window_ratio * 100.0).round() as u32
                    ),
                    severity: TagSeverity::Medium,
                    target_rel_path: Some(rf.rel_path.clone()),
                    target_line: functions.first().map(|f| f.start_line),
                });
            }
            if let Some(cross) = coupling_summary
                .links
                .iter()
                .find(|l| l.kind == CouplingKind::CrossLayerHistory)
            {
                evidence_tags.push(EvidenceTag {
                    kind: EvidenceKind::CrossLayerCoChange,
                    title: t("Cross-layer co-change", "跨层共变").into(),
                    detail: tf!(
                        "{} · {}/{} commits",
                        "{} · {}/{} 次",
                        cross.peer_file_name,
                        cross.co_commits,
                        cross.source_commits
                    ),
                    severity: TagSeverity::High,
                    target_rel_path: Some(cross.peer_rel_path.clone()),
                    target_line: Some(1),
                });
            }
            if fan_in_count > 10 {
                evidence_tags.push(EvidenceTag {
                    kind: EvidenceKind::HighFanIn,
                    title: t("High fan-in", "高影响范围").into(),
                    detail: tf!(
                        "Imported directly by {fan_in_count} files",
                        "被 {fan_in_count} 个文件直接引用"
                    ),
                    severity: TagSeverity::Medium,
                    target_rel_path: None,
                    target_line: None,
                });
            }
            if patch.duplicate_ratio > 0.15 || patch.longest_duplicate_lines >= 20 {
                let first_dup = patch.duplicates.first();
                let detail = if let Some(d) = first_dup {
                    if d.same_file {
                        tf!(
                            "L{} & L{} ({} lines)",
                            "L{} 与 L{}（{}行）",
                            d.start_line,
                            d.peer_start_line,
                            d.line_count
                        )
                    } else {
                        let peer_name = d
                            .peer_rel_path
                            .rsplit('/')
                            .next()
                            .unwrap_or(&d.peer_rel_path);
                        format!("L{} ↔ {}:L{}", d.start_line, peer_name, d.peer_start_line)
                    }
                } else {
                    tf!(
                        "{}% duplicated",
                        "重复覆盖 {}%",
                        (patch.duplicate_ratio * 100.0).round() as u32
                    )
                };
                evidence_tags.push(EvidenceTag {
                    kind: EvidenceKind::DuplicateImplementation,
                    title: t("Duplicate code", "重复实现").into(),
                    detail,
                    severity: TagSeverity::High,
                    target_rel_path: Some(rf.rel_path.clone()),
                    target_line: first_dup.map(|d| d.start_line),
                });
            }
            if patch.ambiguous_anchor_ratio > 0.10 {
                let first_anchor = patch.sample_anchors.first();
                let detail = if let Some(a) = first_anchor {
                    tf!(
                        "{}% repeated anchors (e.g. L{} & L{})",
                        "{}% 锚点重复（如 L{} & L{}）",
                        (patch.ambiguous_anchor_ratio * 100.0).round() as u32,
                        a.line_a,
                        a.line_b
                    )
                } else {
                    tf!(
                        "{}% multi-match anchors",
                        "{}% 锚点多处匹配",
                        (patch.ambiguous_anchor_ratio * 100.0).round() as u32
                    )
                };
                evidence_tags.push(EvidenceTag {
                    kind: EvidenceKind::AmbiguousPatchAnchors,
                    title: t("Ambiguous anchors", "重复锚点").into(),
                    detail,
                    severity: TagSeverity::Medium,
                    target_rel_path: Some(rf.rel_path.clone()),
                    target_line: first_anchor.map(|a| a.line_a),
                });
            }
            match verification_level {
                VerificationLevel::NotFound => {
                    let detail = functions
                        .first()
                        .map(|f| tf!("No related test for `{}`", "`{}` 未找到相关测试", f.name))
                        .unwrap_or_else(|| {
                            t("No locatable test entry found", "未发现可定位测试入口").into()
                        });
                    evidence_tags.push(EvidenceTag {
                        kind: EvidenceKind::NoVerificationEntry,
                        title: t("No test entry", "未发现验证入口").into(),
                        detail,
                        severity: TagSeverity::High,
                        target_rel_path: Some(rf.rel_path.clone()),
                        target_line: functions.first().map(|f| f.start_line),
                    });
                }
                VerificationLevel::Nearby => {
                    if let Some(unv) = functions.iter().take(3).find(|f| {
                        matches!(
                            f.verification,
                            VerificationLevel::Nearby | VerificationLevel::NotFound
                        )
                    }) {
                        evidence_tags.push(EvidenceTag {
                            kind: EvidenceKind::MissingDirectVerification,
                            title: t("No direct test", "缺少直接验证").into(),
                            detail: tf!(
                                "`{}` only has nearby tests",
                                "`{}` 仅有邻近测试",
                                unv.name
                            ),
                            severity: TagSeverity::Medium,
                            target_rel_path: Some(rf.rel_path.clone()),
                            target_line: Some(unv.start_line),
                        });
                    }
                }
                _ => {}
            }
        }

        files.push(FileMetrics {
            rel_path: rf.rel_path.clone(),
            abs_path: rf.abs_path.clone(),
            file_name: rf.file_name.clone(),
            dir_path: rf.dir_path.clone(),
            language: rf.language,
            capability,
            role: rf.role,
            fingerprint: rf.fingerprint.clone(),
            total_lines: rf.parsed.total_lines,
            total_tokens: rf.parsed.total_tokens,
            read_slices,
            max_fn_tokens,
            large_window_ratio,
            huge_window_count,
            coupling_links: coupling_summary.links,
            fan_in_files,
            coupling_score,
            duplicate_ratio: patch.duplicate_ratio,
            ambiguous_anchor_ratio: patch.ambiguous_anchor_ratio,
            duplicates: patch.duplicates.clone(),
            patchability_score,
            inline_test_count,
            related_test_files,
            unverified_focus_fns,
            verification_level,
            verifiability_score,
            difficulty_score,
            evidence_coverage,
            evidence_tags,
            status_tags,
            functions,
        });
    }

    files.sort_by(|a, b| {
        b.difficulty_score
            .unwrap_or(0)
            .cmp(&a.difficulty_score.unwrap_or(0))
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });

    let mut total_tokens = 0u64;
    let mut high_difficulty_files = 0usize;
    let mut high_difficulty_tokens = 0u64;
    let mut huge_window_functions = 0usize;
    let mut verification_pending_functions = 0usize;
    let mut prod_file_count = 0usize;
    let mut evidence_sum = 0u64;

    for f in &files {
        total_tokens += f.total_tokens as u64;
        if f.role == FileRole::Production {
            prod_file_count += 1;
            evidence_sum += f.evidence_coverage as u64;
            if f.is_high_difficulty() {
                high_difficulty_files += 1;
                high_difficulty_tokens += f.total_tokens as u64;
            }
            huge_window_functions += f.huge_window_count;
            verification_pending_functions += f.unverified_focus_fns;
        }
    }

    let avg_evidence_coverage = if prod_file_count == 0 {
        0
    } else {
        (evidence_sum / prod_file_count as u64).min(100) as u8
    };
    let modules = summarize_modules(&files);

    Ok(WorkspaceInsights {
        root: root.to_path_buf(),
        is_git,
        scan_ms: started.elapsed().as_millis(),
        valid_commit_count: coupling_report.valid_commit_count,
        skipped_large_commits: coupling_report.skipped_large_commits,
        files,
        coupling_pairs: coupling_report.top_pairs,
        modules,
        total_tokens,
        high_difficulty_files,
        high_difficulty_tokens,
        huge_window_functions,
        verification_pending_functions,
        avg_evidence_coverage,
    })
}

fn evaluate_function_verification(
    fn_name: &str,
    has_inline_tests: bool,
    inline_test_ids: &HashSet<String>,
    strong_test_indices: &[usize],
    nearby_test_indices: &[usize],
    all_test_ids: &[(&String, &HashSet<String>)],
) -> (VerificationLevel, Option<String>) {
    let is_generic = is_generic_symbol_name(fn_name);

    // 1. 同文件测试直接引用该符号
    if has_inline_tests && inline_test_ids.contains(fn_name) {
        return (
            VerificationLevel::Direct,
            Some(t("Inline unit test", "同文件单元测试").into()),
        );
    }
    // 2. 强关联外部测试直接引用该符号
    for &ti in strong_test_indices {
        if all_test_ids[ti].1.contains(fn_name) {
            return (VerificationLevel::Direct, Some(all_test_ids[ti].0.clone()));
        }
    }
    // 3. 非通用函数名在邻近测试中直接命中
    if !is_generic {
        for &ti in nearby_test_indices {
            if all_test_ids[ti].1.contains(fn_name) {
                return (VerificationLevel::Direct, Some(all_test_ids[ti].0.clone()));
            }
        }
    }
    // 4. 强关联测试引用了目标模块
    if let Some(&ti) = strong_test_indices.first() {
        return (
            VerificationLevel::StrongRelated,
            Some(all_test_ids[ti].0.clone()),
        );
    }
    // 5. 同文件或同目录/共变存在测试
    if has_inline_tests {
        return (
            VerificationLevel::Nearby,
            Some(t("Inline test module", "同文件测试模块").into()),
        );
    }
    if let Some(&ti) = nearby_test_indices.first() {
        return (VerificationLevel::Nearby, Some(all_test_ids[ti].0.clone()));
    }
    (VerificationLevel::NotFound, None)
}

fn summarize_modules(files: &[FileMetrics]) -> Vec<ModuleSummary> {
    #[derive(Default)]
    struct Acc {
        file_count: usize,
        total_tokens: u64,
        high_difficulty_files: usize,
    }
    let mut map: BTreeMap<String, Acc> = BTreeMap::new();
    for file in files {
        let key = module_bucket(&file.dir_path);
        let acc = map.entry(key).or_default();
        acc.file_count += 1;
        acc.total_tokens += file.total_tokens as u64;
        if file.is_high_difficulty() {
            acc.high_difficulty_files += 1;
        }
    }
    let mut list: Vec<ModuleSummary> = map
        .into_iter()
        .map(|(dir_path, acc)| ModuleSummary {
            display_name: if dir_path.is_empty() {
                t("Root (.)", "根目录 (.)").to_owned()
            } else {
                dir_path.clone()
            },
            dir_path,
            file_count: acc.file_count,
            total_tokens: acc.total_tokens,
            high_difficulty_files: acc.high_difficulty_files,
        })
        .collect();
    list.sort_by(|a, b| {
        b.high_difficulty_files
            .cmp(&a.high_difficulty_files)
            .then_with(|| b.total_tokens.cmp(&a.total_tokens))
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

pub fn format_tokens_short(tokens: u32) -> String {
    format_tokens_u64(tokens as u64)
}

pub fn format_tokens_u64(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else if tokens >= 1_000 {
        format!("{:.2}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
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

/// 生成面向 AI 的紧凑文件体检诊断上下文（控制在 ~500-900 Token 内）。
pub fn format_file_diagnosis_report(file: &FileMetrics, focus_tag: Option<&EvidenceTag>) -> String {
    let mut out = String::new();
    out.push_str(t(
        "[AI Maintainability Handoff Check]\n",
        "[AI 可维护性接手体检]\n",
    ));
    if file.is_stale_on_disk() {
        out.push_str(t(
            "Note: This file changed on disk since the last scan; line numbers below are for reference only.\n",
            "注意：该文件自上次扫描后在磁盘上已变化，以下行号仅供参考。\n",
        ));
    }
    let difficulty_text = file
        .difficulty_score
        .map(|s| format!("{s}/100 · {}", file.difficulty_grade()))
        .unwrap_or_else(|| t("Insufficient data / N/A", "数据不足/不适用").into());
    out.push_str(&tf!(
        "File: {} ({})\nAI handoff difficulty: {} (evidence coverage {}% · {})\nFull-file read cost: ~{} tokens (~{} 3k read slices, {} lines)\nLargest prod edit window: ~{} tokens ({}% of prod code in large windows)",
        "文件：{} ({})\nAI 接手难度：{}（指标可用度 {}% · {}）\n全文阅读成本：约 {} Token（预计 {} 个 3k 阅读切片，{} 行）\n最大生产编辑窗口：约 {} Token（大窗口代码占比 {}%）",
        file.rel_path,
        file.language.label(),
        difficulty_text,
        file.evidence_coverage,
        file.evidence_coverage_label(),
        format_tokens_short(file.total_tokens),
        file.read_slices,
        file.total_lines,
        format_tokens_short(file.max_fn_tokens),
        (file.large_window_ratio * 100.0).round() as u32,
    ));

    if let Some(tag) = focus_tag {
        out.push_str(&tf!(
            "\nFocus signal: {} ({})",
            "\n重点关注信号：{}（{}）",
            tag.title,
            tag.detail
        ));
    }

    if !file.evidence_tags.is_empty() {
        out.push_str(t("\n\nKey difficulty evidence:", "\n\n主要难度证据："));
        for tag in file.evidence_tags.iter().take(3) {
            out.push_str(&tf!("\n- {}: {}", "\n- {}：{}", tag.title, tag.detail));
        }
    }

    if !file.functions.is_empty() {
        out.push_str(t(
            "\n\nLargest edit-window functions:",
            "\n\n最大编辑窗口函数：",
        ));
        for f in file.functions.iter().take(3) {
            out.push_str(&tf!(
                "\n- `{}` (L{}-L{}): ~{} tokens, verification: {}",
                "\n- `{}` (L{}-L{})：约 {} Token，验证：{}",
                f.name,
                f.start_line,
                f.end_line,
                format_tokens_short(f.tokens),
                f.verification.label()
            ));
        }
    }

    if !file.coupling_links.is_empty() {
        out.push_str(t(
            "\n\nHigh-frequency co-changed files (check whether synchronized edits are needed):",
            "\n\n历史高频联动文件（需核实是否同步修改）：",
        ));
        for link in file.coupling_links.iter().take(3) {
            out.push_str(&tf!(
                "\n- [{}] {} ({}/{} commits, {}%, Lift {:.1})",
                "\n- [{}] {}（{}/{} 次，{}%，Lift {:.1}）",
                link.kind.label(),
                link.peer_rel_path,
                link.co_commits,
                link.source_commits,
                (link.probability * 100.0).round() as u32,
                link.lift
            ));
        }
    }

    if !file.duplicates.is_empty() {
        out.push_str(t("\n\nExact duplicate ranges:", "\n\n精确重复区间："));
        for dup in file.duplicates.iter().take(3) {
            if dup.same_file {
                out.push_str(&tf!(
                    "\n- Same file L{}-L{} ↔ L{}-L{} ({} lines)",
                    "\n- 同文件 L{}-L{} ↔ L{}-L{}（{} 行）",
                    dup.start_line,
                    dup.end_line,
                    dup.peer_start_line,
                    dup.peer_end_line,
                    dup.line_count
                ));
            } else {
                out.push_str(&tf!(
                    "\n- L{}-L{} ↔ {}:L{}-L{} ({} lines)",
                    "\n- L{}-L{} ↔ {}:L{}-L{}（{} 行）",
                    dup.start_line,
                    dup.end_line,
                    dup.peer_rel_path,
                    dup.peer_start_line,
                    dup.peer_end_line,
                    dup.line_count
                ));
            }
        }
    }

    if !file.related_test_files.is_empty() || file.inline_test_count > 0 {
        out.push_str(t(
            "\n\nDiscovered test entrypoints:",
            "\n\n已发现验证入口：",
        ));
        if file.inline_test_count > 0 {
            out.push_str(&tf!(
                "\n- {} inline unit tests",
                "\n- 同文件单元测试 {} 个",
                file.inline_test_count
            ));
        }
        for tf_path in file.related_test_files.iter().take(3) {
            out.push_str(&format!("\n- {tf_path}"));
        }
    } else {
        out.push_str(t(
            "\n\nDiscovered test entrypoints: No direct or related test entrypoint found.",
            "\n\n已发现验证入口：暂未发现直接或关联测试入口。",
        ));
    }

    if !file.status_tags.is_empty() {
        let states: Vec<&str> = file.status_tags.iter().map(|s| s.label()).collect();
        let sep = t(", ", "、");
        out.push_str(&tf!(
            "\n\nAnalysis caveats: {}",
            "\n\n分析边界提示：{}",
            states.join(sep)
        ));
    }

    out
}

/// 生成单函数级别的紧凑 AI 诊断上下文。
pub fn format_function_diagnosis_report(entry: &FunctionRankEntry) -> String {
    let verified_by = entry
        .func
        .verified_by
        .as_deref()
        .map(|v| tf!(" ({v})", "（{v}）"))
        .unwrap_or_default();
    let mut out = tf!(
        "[AI Edit-Window Diagnosis]\nLocation: {}:L{}-L{}\nTarget symbol: `{}`\nLocal edit window: ~{} tokens ({} code lines)\nVerification evidence: {}{}",
        "[AI 编辑窗口诊断]\n位置：{}:L{}-L{}\n目标符号：`{}`\n局部编辑窗口：约 {} Token（{} 行有效代码）\n验证证据：{}{}",
        entry.rel_path,
        entry.func.start_line,
        entry.func.end_line,
        entry.func.name,
        format_tokens_short(entry.func.tokens),
        entry.func.code_lines,
        entry.func.verification.label(),
        verified_by,
    );
    if !entry.related_tests.is_empty() {
        out.push_str(t("\nNearby/related test files:", "\n邻近/关联测试文件："));
        for tf_path in entry.related_tests.iter().take(3) {
            out.push_str(&format!("\n- {tf_path}"));
        }
    }
    out
}

/// 统一的证据驱动诊断引导语（不强迫拆分，鼓励先核实真问题与最小完整方案）。
pub fn default_diagnosis_prompt(target_desc: &str) -> String {
    tf!(
        "Review {target_desc} from the perspective of future Coding Agent maintainability.\nStart by reading the target symbol and linked locations noted in the report, and verify whether the historical co-changes, duplicate implementations, and test entrypoints still apply to the current behavior. Distinguish real issues worth fixing from reasonable framework structure. Ranked by expected maintenance payoff, propose a minimal, complete refactoring plan (affected files, behavioral invariants to preserve, and runnable verification steps); if the current structure is already clear enough, say so directly.",
        "请从 Coding Agent 后续维护成本的角度审查 {target_desc}。\n优先阅读报告中指出的目标符号及关联位置，核实历史共变、重复实现和验证入口是否与当前行为相关；判断哪些问题值得处理、哪些属于合理的框架结构。按预期维护收益排序，给出最小且完整的重构方案（涉及文件、需保持的行为约束及可执行验证步骤）；若现有结构已经足够清晰，请直接说明。"
    )
}

/// 标准 Squarified Treemap 布局算法（Bruls, Huizing, van Wijk）。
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
    use crate::git::CommitRecord;

    #[test]
    fn multiline_rust_raw_string_and_named_cfg_test_module_are_handled_accurately() {
        let src = r##"
pub fn real_production_fn(input: &str) -> usize {
    let fixture = r#"
        pub fn fake_inside_raw_string() {
            if true {
                println!("ignored");
            }
        }
    "#;
    input.len() + fixture.len()
}

#[cfg(test)]
mod unread_tests {
    #[test]
    fn checks_real_production() {
        assert!(super::real_production_fn("hello") > 0);
    }
}
"##;
        let parsed = parse_source(src, CodeLanguage::Rust, FileRole::Production);
        let prod_names: Vec<&str> = parsed
            .functions
            .iter()
            .filter(|f| !f.is_test)
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(prod_names, vec!["real_production_fn"]);
        assert!(parsed.has_inline_tests);
        assert!(parsed.test_identifiers.contains("real_production_fn"));
        assert!(parsed.total_tokens > parsed.prod_tokens && parsed.prod_tokens > 0);
    }

    #[test]
    fn ts_inline_object_param_types_do_not_break_function_window() {
        let src = r#"
export function renderPanel({
    title,
    count,
}: {
    title: string;
    count: number;
}) {
    const label = `${title}: ${count}`;
    return label.repeat(2);
}
"#;
        let parsed = parse_source(src, CodeLanguage::TypeScript, FileRole::Production);
        assert_eq!(parsed.functions.len(), 1);
        assert_eq!(parsed.functions[0].name, "renderPanel");
        assert!(parsed.functions[0].end_line >= 10);
        assert!(parsed.functions[0].tokens > 10);
    }

    #[test]
    fn git_cochange_filters_large_commits_and_separates_cross_layer_from_tests() {
        let files = [
            FileMetaView {
                rel_path: "mobile/src/api.ts",
                file_name: "api.ts",
                dir_path: "mobile/src",
                language: CodeLanguage::TypeScript,
                role: FileRole::Production,
            },
            FileMetaView {
                rel_path: "mobile/gateway/server.mjs",
                file_name: "server.mjs",
                dir_path: "mobile/gateway",
                language: CodeLanguage::JavaScript,
                role: FileRole::Production,
            },
            FileMetaView {
                rel_path: "mobile/src/app.test.tsx",
                file_name: "app.test.tsx",
                dir_path: "mobile/src",
                language: CodeLanguage::TypeScript,
                role: FileRole::Test,
            },
            FileMetaView {
                rel_path: "src/unrelated.rs",
                file_name: "unrelated.rs",
                dir_path: "src",
                language: CodeLanguage::Rust,
                role: FileRole::Production,
            },
        ];

        let mut commits = Vec::new();
        // 4 commits touching api.ts + server.mjs + app.test.tsx
        for i in 0..4 {
            commits.push(CommitRecord {
                oid: format!("c{i}"),
                timestamp: 1000 + i,
                subject: "feat: api sync".into(),
                files: vec![
                    "mobile/src/api.ts".into(),
                    "mobile/gateway/server.mjs".into(),
                    "mobile/src/app.test.tsx".into(),
                ],
            });
        }
        // 1 commit touching api.ts + app.test.tsx
        commits.push(CommitRecord {
            oid: "c4".into(),
            timestamp: 1004,
            subject: "fix: api retry".into(),
            files: vec!["mobile/src/api.ts".into(), "mobile/src/app.test.tsx".into()],
        });
        // 11 unrelated small commits so Lift > 1.5
        for i in 0..11 {
            commits.push(CommitRecord {
                oid: format!("u{i}"),
                timestamp: 2000 + i,
                subject: "chore: other".into(),
                files: vec!["src/unrelated.rs".into()],
            });
        }
        // 1 giant commit (> 20 files) that must be filtered out
        let mut giant_files: Vec<String> = (0..25).map(|i| format!("bulk/f{i}.rs")).collect();
        giant_files.push("mobile/src/api.ts".into());
        giant_files.push("src/unrelated.rs".into());
        commits.push(CommitRecord {
            oid: "giant".into(),
            timestamp: 3000,
            subject: "refactor: bulk".into(),
            files: giant_files,
        });

        let report = analyze_git_coupling(&commits, &files, &HashSet::new());
        assert_eq!(report.skipped_large_commits, 1);
        assert_eq!(report.valid_commit_count, 16);

        let api_summary = &report.by_file["mobile/src/api.ts"];
        assert_eq!(api_summary.valid_commits, 5);
        assert_eq!(api_summary.links.len(), 1);
        assert_eq!(
            api_summary.links[0].peer_rel_path,
            "mobile/gateway/server.mjs"
        );
        assert_eq!(api_summary.links[0].kind, CouplingKind::CrossLayerHistory);
        assert!((api_summary.links[0].probability - 0.8).abs() < 0.01);

        // 关联测试应从坏耦合分离到 related_test_links
        assert_eq!(api_summary.related_test_links.len(), 1);
        assert_eq!(
            api_summary.related_test_links[0].peer_rel_path,
            "mobile/src/app.test.tsx"
        );
        assert_eq!(
            api_summary.related_test_links[0].kind,
            CouplingKind::RelatedTest
        );
    }

    #[test]
    fn duplicate_blocks_and_patch_anchor_ambiguity_are_detected_with_line_numbers() {
        let block = "let diag_label = format!(\"诊断 · {}\", file.file_name);\n\
let diag_summary = format!(\"窗口 {} Token · 切片 {}\", file.max_fn_tokens, file.read_slices);\n\
let diag_report = format_file_diagnosis_report(file, None);\n\
let diag_prompt = default_diagnosis_prompt(&file.rel_path);\n\
workspace.send_insights_diagnosis(diag_label, diag_summary, diag_report, diag_prompt);\n\
workspace.push_notice(NoticeLevel::Success, \"已带入诊断上下文\");\n";
        let src = format!("fn first_entry() {{\n{block}}}\n\nfn second_entry() {{\n{block}}}\n");
        let parsed = parse_source(&src, CodeLanguage::Rust, FileRole::Production);
        let reports = analyze_patchability(&["src/ui/demo.rs".into()], &[parsed.clean_lines]);
        assert!(reports[0].duplicate_ratio > 0.5);
        assert!(reports[0].ambiguous_anchor_ratio > 0.3);
        assert!(!reports[0].duplicates.is_empty());
        assert!(reports[0].duplicates[0].same_file);
        assert!(reports[0].duplicates[0].line_count >= 6);
    }

    #[test]
    fn analyze_workspace_skips_smoke_scripts_from_missing_verification_and_scores_windows() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let scripts_dir = dir.path().join("scripts");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&scripts_dir).unwrap();

        // Smoke script should be marked SmokeScript and not penalized for missing verification
        fs::write(
            scripts_dir.join("cli-smoke.py"),
            "def run_smoke_case(arg):\n    return arg + 1\n",
        )
        .unwrap();

        // Clean tested production file
        fs::write(
            src_dir.join("tested.rs"),
            "pub fn compute_alpha(x: i32) -> i32 {\n    x * 2 + 1\n}\n\n#[cfg(test)]\nmod unit_suite {\n    #[test]\n    fn ok() { assert_eq!(super::compute_alpha(3), 7); }\n}\n",
        )
        .unwrap();

        // Large untested production file with huge edit window
        let mut huge = String::from(
            "pub fn monolith_handler(items: &[String]) -> usize {\n    let mut total = 0;\n",
        );
        for i in 0..220 {
            huge.push_str(&format!(
                "    if items.len() > {i} {{ total += items[{i}].len() + {i}; }}\n"
            ));
        }
        huge.push_str("    total\n}\n");
        fs::write(src_dir.join("monolith.rs"), huge).unwrap();

        let insights = analyze_workspace(dir.path()).unwrap();
        let smoke = insights
            .files
            .iter()
            .find(|f| f.file_name == "cli-smoke.py")
            .expect("smoke script present");
        assert_eq!(smoke.role, FileRole::SmokeScript);
        assert_eq!(smoke.verifiability_score, None);
        assert!(smoke.status_tags.contains(&DataStatusTag::SmokeScript));

        let tested = insights
            .files
            .iter()
            .find(|f| f.file_name == "tested.rs")
            .expect("tested file");
        assert_eq!(tested.verification_level, VerificationLevel::Direct);

        let mono = insights
            .files
            .iter()
            .find(|f| f.file_name == "monolith.rs")
            .expect("monolith file");
        assert_eq!(mono.verification_level, VerificationLevel::NotFound);
        assert!(mono.max_fn_tokens > HUGE_WINDOW_TOKENS);
        assert!(mono.difficulty_score.unwrap() > tested.difficulty_score.unwrap());
        assert!(
            mono.status_tags
                .contains(&DataStatusTag::InsufficientHistory)
        );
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
}
