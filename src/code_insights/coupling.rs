use super::source::{CodeLanguage, FileRole};
use crate::git::CommitRecord;
use std::collections::{HashMap, HashSet};
use yi_session::i18n::t;

pub const COCHANGE_MAX_COMMIT_FILES: usize = 20;
pub const COCHANGE_MIN_FILE_COMMITS: u32 = 5;
pub const COCHANGE_MIN_CO_COMMITS: u32 = 3;
pub const COCHANGE_MIN_PROBABILITY: f32 = 0.50;
pub const COCHANGE_MIN_LIFT: f32 = 1.50;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CouplingKind {
    /// 跨模块或跨语言、且未确认显式依赖（Agent 最容易漏改）
    CrossLayerHistory,
    /// 同模块/目录、未确认显式依赖
    SameModuleHistory,
    /// 已确认直接本地引用
    Explicit,
    /// 共变目标为测试/烟测文件（不计入耦合难度，自动转入验证证据）
    RelatedTest,
}

impl CouplingKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::CrossLayerHistory => t("Cross-layer", "跨层共变"),
            Self::SameModuleHistory => t("Co-change", "历史联动"),
            Self::Explicit => t("Explicit", "显式关联"),
            Self::RelatedTest => t("Related test", "关联测试"),
        }
    }

    pub fn weight(self) -> f32 {
        match self {
            Self::CrossLayerHistory => 1.0,
            Self::SameModuleHistory => 0.7,
            Self::Explicit => 0.5,
            Self::RelatedTest => 0.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CoChangeLink {
    pub peer_rel_path: String,
    pub peer_file_name: String,
    pub source_commits: u32,
    pub co_commits: u32,
    pub probability: f32,
    pub lift: f32,
    pub effective_strength: f32,
    pub kind: CouplingKind,
}

#[derive(Clone, Debug)]
pub struct WorkspaceCouplingPair {
    pub file_a: String,
    pub file_b: String,
    pub source_commits: u32,
    pub co_commits: u32,
    pub probability: f32,
    pub lift: f32,
    pub effective_strength: f32,
    pub kind: CouplingKind,
}

#[derive(Clone, Debug, Default)]
pub struct FileCouplingSummary {
    /// 在过滤 >20 文件大提交后的有效历史提交次数
    pub valid_commits: u32,
    /// 前 5 条加权联动关系强度之和 `L`
    pub effective_strength_sum: f32,
    /// 非测试类联动关系（按有效强度降序，最多 Top 5）
    pub links: Vec<CoChangeLink>,
    /// 经由共变发现的稳定关联测试文件（自动转入验证维度）
    pub related_test_links: Vec<CoChangeLink>,
}

#[derive(Clone, Debug, Default)]
pub struct WorkspaceCouplingReport {
    pub valid_commit_count: usize,
    pub skipped_large_commits: usize,
    pub by_file: HashMap<String, FileCouplingSummary>,
    pub top_pairs: Vec<WorkspaceCouplingPair>,
}

pub struct FileMetaView<'a> {
    pub rel_path: &'a str,
    pub file_name: &'a str,
    pub dir_path: &'a str,
    pub language: CodeLanguage,
    pub role: FileRole,
}

/// 基于过滤后的 Git 历史提交与已解析本地引用，计算各文件的跨层共变、历史联动与关联测试。
pub fn analyze_git_coupling(
    commits: &[CommitRecord],
    files: &[FileMetaView<'_>],
    explicit_edges: &HashSet<(String, String)>,
) -> WorkspaceCouplingReport {
    let meta_by_path: HashMap<&str, &FileMetaView<'_>> =
        files.iter().map(|f| (f.rel_path, f)).collect();

    let mut valid_counts: HashMap<String, u32> = HashMap::new();
    let mut pair_counts: HashMap<(String, String), u32> = HashMap::new();
    let mut valid_commit_count = 0usize;
    let mut skipped_large_commits = 0usize;

    for commit in commits {
        // 按规范过滤：单次提交总修改文件数 > 20 视为大范围重构/格式化提交，剔除共变统计
        if commit.files.len() > COCHANGE_MAX_COMMIT_FILES {
            skipped_large_commits += 1;
            continue;
        }
        let mut known_in_commit: Vec<&str> = commit
            .files
            .iter()
            .map(String::as_str)
            .filter(|p| meta_by_path.contains_key(*p))
            .collect();
        known_in_commit.sort_unstable();
        known_in_commit.dedup();

        if known_in_commit.is_empty() {
            continue;
        }
        valid_commit_count += 1;

        for &p in &known_in_commit {
            *valid_counts.entry(p.to_owned()).or_insert(0) += 1;
        }
        for i in 0..known_in_commit.len() {
            for j in (i + 1)..known_in_commit.len() {
                let a = known_in_commit[i].to_owned();
                let b = known_in_commit[j].to_owned();
                *pair_counts.entry((a, b)).or_insert(0) += 1;
            }
        }
    }

    let mut by_file: HashMap<String, FileCouplingSummary> = files
        .iter()
        .map(|f| {
            (
                f.rel_path.to_owned(),
                FileCouplingSummary {
                    valid_commits: valid_counts.get(f.rel_path).copied().unwrap_or(0),
                    ..Default::default()
                },
            )
        })
        .collect();

    if valid_commit_count == 0 {
        return WorkspaceCouplingReport {
            valid_commit_count,
            skipped_large_commits,
            by_file,
            top_pairs: Vec::new(),
        };
    }

    let n_total = valid_commit_count as f32;
    let mut top_pairs = Vec::new();

    for ((a, b), co) in pair_counts {
        if co < COCHANGE_MIN_CO_COMMITS {
            continue;
        }
        let na = valid_counts.get(&a).copied().unwrap_or(0);
        let nb = valid_counts.get(&b).copied().unwrap_or(0);
        if na == 0 || nb == 0 {
            continue;
        }
        let lift = (co as f32 * n_total) / (na as f32 * nb as f32);
        if lift < COCHANGE_MIN_LIFT {
            continue;
        }
        let (Some(meta_a), Some(meta_b)) =
            (meta_by_path.get(a.as_str()), meta_by_path.get(b.as_str()))
        else {
            continue;
        };

        let explicit = explicit_edges.contains(&(a.clone(), b.clone()))
            || explicit_edges.contains(&(b.clone(), a.clone()));

        let mut push_dir = |src: &FileMetaView<'_>, dst: &FileMetaView<'_>, src_n: u32| {
            if src_n < COCHANGE_MIN_FILE_COMMITS {
                return None;
            }
            let prob = co as f32 / src_n as f32;
            if prob < COCHANGE_MIN_PROBABILITY {
                return None;
            }
            let kind = classify_coupling_kind(src, dst, explicit);
            let sample_factor = (co as f32 / 5.0).min(1.0);
            let raw_e = prob * sample_factor;
            let effective_strength = raw_e * kind.weight();
            let link = CoChangeLink {
                peer_rel_path: dst.rel_path.to_owned(),
                peer_file_name: dst.file_name.to_owned(),
                source_commits: src_n,
                co_commits: co,
                probability: prob,
                lift,
                effective_strength,
                kind,
            };
            if let Some(summary) = by_file.get_mut(src.rel_path) {
                if kind == CouplingKind::RelatedTest {
                    summary.related_test_links.push(link.clone());
                } else {
                    summary.links.push(link.clone());
                }
            }
            Some((src.rel_path.to_owned(), dst.rel_path.to_owned(), link))
        };

        let dir_ab = push_dir(meta_a, meta_b, na);
        let dir_ba = push_dir(meta_b, meta_a, nb);

        // 全局联动榜保留非测试类的更强方向（去重双向对）
        let best = match (dir_ab, dir_ba) {
            (Some(x), Some(y)) => {
                if x.2.effective_strength >= y.2.effective_strength {
                    Some(x)
                } else {
                    Some(y)
                }
            }
            (Some(x), None) => Some(x),
            (None, Some(y)) => Some(y),
            (None, None) => None,
        };
        if let Some((fa, fb, link)) = best
            && link.kind != CouplingKind::RelatedTest
            && link.effective_strength > 0.0
        {
            top_pairs.push(WorkspaceCouplingPair {
                file_a: fa,
                file_b: fb,
                source_commits: link.source_commits,
                co_commits: link.co_commits,
                probability: link.probability,
                lift: link.lift,
                effective_strength: link.effective_strength,
                kind: link.kind,
            });
        }
    }

    for summary in by_file.values_mut() {
        summary.links.sort_by(|a, b| {
            b.effective_strength
                .partial_cmp(&a.effective_strength)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.co_commits.cmp(&a.co_commits))
        });
        summary.links.truncate(5);
        summary.effective_strength_sum = summary.links.iter().map(|l| l.effective_strength).sum();

        summary.related_test_links.sort_by(|a, b| {
            b.probability
                .partial_cmp(&a.probability)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.co_commits.cmp(&a.co_commits))
        });
        summary.related_test_links.truncate(5);
    }

    top_pairs.sort_by(|a, b| {
        b.effective_strength
            .partial_cmp(&a.effective_strength)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.co_commits.cmp(&a.co_commits))
    });
    top_pairs.truncate(60);

    WorkspaceCouplingReport {
        valid_commit_count,
        skipped_large_commits,
        by_file,
        top_pairs,
    }
}

fn classify_coupling_kind(
    src: &FileMetaView<'_>,
    dst: &FileMetaView<'_>,
    explicit: bool,
) -> CouplingKind {
    if dst.role != FileRole::Production {
        return CouplingKind::RelatedTest;
    }
    if explicit {
        return CouplingKind::Explicit;
    }
    let cross_lang = src.language != dst.language;
    let src_mod = top_module_key(src.dir_path);
    let dst_mod = top_module_key(dst.dir_path);
    if cross_lang || src_mod != dst_mod {
        CouplingKind::CrossLayerHistory
    } else {
        CouplingKind::SameModuleHistory
    }
}

fn top_module_key(dir_path: &str) -> String {
    let trimmed = dir_path.trim_matches('/');
    if trimmed.is_empty() {
        return ".".to_owned();
    }
    let mut parts = trimmed.split('/');
    let first = parts.next().unwrap_or(".");
    if matches!(first, "src" | "crates" | "mobile")
        && let Some(second) = parts.next()
    {
        return format!("{first}/{second}");
    }
    first.to_owned()
}
