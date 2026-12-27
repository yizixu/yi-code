use super::source::CleanLine;
use std::collections::{HashMap, HashSet};

const DUP_WINDOW_LINES: usize = 6;
const DUP_WINDOW_MIN_CHARS: usize = 120;
const DUP_MAX_BUCKET_POSTINGS: usize = 16;

const ANCHOR_WINDOW_LINES: usize = 3;
const ANCHOR_WINDOW_MIN_CHARS: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DuplicateMatch {
    pub start_line: u32,
    pub end_line: u32,
    pub peer_rel_path: String,
    pub peer_start_line: u32,
    pub peer_end_line: u32,
    pub line_count: u32,
    pub same_file: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AmbiguousAnchor {
    pub line_a: u32,
    pub line_b: u32,
    pub occurrences: u32,
}

#[derive(Clone, Debug, Default)]
pub struct PatchabilityReport {
    /// 去重后的重复区间占有效生产代码行的比例（0.0..=1.0）
    pub duplicate_ratio: f32,
    /// 同文件内出现多处匹配的 3 行有效锚点比例（0.0..=1.0）
    pub ambiguous_anchor_ratio: f32,
    pub longest_duplicate_lines: u32,
    pub duplicates: Vec<DuplicateMatch>,
    pub sample_anchors: Vec<AmbiguousAnchor>,
}

/// 跨全工作区计算精确重复代码块（6 行 >= 120 字符滑动窗口指纹 + 原文核对）
/// 以及各文件内部的补丁锚点歧义（3 行 >= 60 字符重复窗口占比）。
pub fn analyze_patchability(
    file_paths: &[String],
    file_clean_lines: &[Vec<CleanLine>],
) -> Vec<PatchabilityReport> {
    let n = file_paths.len();
    let mut reports = vec![PatchabilityReport::default(); n];

    // 提取每个文件的生产区有效行（若全文件为测试文件则使用全部有效行）
    let active_lines: Vec<Vec<&CleanLine>> = file_clean_lines
        .iter()
        .map(|lines| {
            let prod: Vec<&CleanLine> = lines.iter().filter(|l| !l.is_test_region).collect();
            if prod.is_empty() {
                lines.iter().collect()
            } else {
                prod
            }
        })
        .collect();

    // 1. 构建 6 行重复窗口倒排索引
    let mut dup_index: HashMap<u64, Vec<(usize, usize)>> = HashMap::new();
    for (file_idx, lines) in active_lines.iter().enumerate() {
        if lines.len() < DUP_WINDOW_LINES {
            continue;
        }
        for start in 0..=lines.len() - DUP_WINDOW_LINES {
            let window = &lines[start..start + DUP_WINDOW_LINES];
            if !is_informative_window(window, DUP_WINDOW_MIN_CHARS) {
                continue;
            }
            let fp = hash_window(window);
            let bucket = dup_index.entry(fp).or_default();
            if bucket.len() < DUP_MAX_BUCKET_POSTINGS {
                bucket.push((file_idx, start));
            }
        }
    }

    // 2. 展开非高频指纹桶，精确核对原文并向后扩展最大连续重复区间
    let mut dup_covered_lines: Vec<HashSet<u32>> = vec![HashSet::new(); n];
    let mut raw_matches: Vec<Vec<DuplicateMatch>> = vec![Vec::new(); n];

    for postings in dup_index.values() {
        if postings.len() < 2 || postings.len() >= DUP_MAX_BUCKET_POSTINGS {
            continue;
        }
        for a_i in 0..postings.len() {
            let (fa, sa) = postings[a_i];
            let lines_a = &active_lines[fa];
            for &(fb, sb) in &postings[a_i + 1..] {
                if fa == fb && sa.abs_diff(sb) < DUP_WINDOW_LINES {
                    continue;
                }
                let lines_b = &active_lines[fb];
                // 只从极大区间起点展开，避免同一长重复块反复生成子窗口匹配
                if sa > 0 && sb > 0 && lines_a[sa - 1].normalized == lines_b[sb - 1].normalized {
                    continue;
                }
                if !windows_equal(
                    &lines_a[sa..sa + DUP_WINDOW_LINES],
                    &lines_b[sb..sb + DUP_WINDOW_LINES],
                ) {
                    continue;
                }
                let mut len = DUP_WINDOW_LINES;
                while sa + len < lines_a.len()
                    && sb + len < lines_b.len()
                    && lines_a[sa + len].normalized == lines_b[sb + len].normalized
                {
                    if fa == fb && sa + len >= sb {
                        break;
                    }
                    len += 1;
                }
                let a_start_line = lines_a[sa].line_no;
                let a_end_line = lines_a[sa + len - 1].line_no;
                let b_start_line = lines_b[sb].line_no;
                let b_end_line = lines_b[sb + len - 1].line_no;

                for l in &lines_a[sa..sa + len] {
                    dup_covered_lines[fa].insert(l.line_no);
                }
                for l in &lines_b[sb..sb + len] {
                    dup_covered_lines[fb].insert(l.line_no);
                }

                let same_file = fa == fb;
                raw_matches[fa].push(DuplicateMatch {
                    start_line: a_start_line,
                    end_line: a_end_line,
                    peer_rel_path: file_paths[fb].clone(),
                    peer_start_line: b_start_line,
                    peer_end_line: b_end_line,
                    line_count: len as u32,
                    same_file,
                });
                if !same_file {
                    raw_matches[fb].push(DuplicateMatch {
                        start_line: b_start_line,
                        end_line: b_end_line,
                        peer_rel_path: file_paths[fa].clone(),
                        peer_start_line: a_start_line,
                        peer_end_line: a_end_line,
                        line_count: len as u32,
                        same_file: false,
                    });
                }
            }
        }
    }

    // 3. 逐文件统计重复占比 + 同文件 3 行补丁锚点歧义占比
    for i in 0..n {
        let lines = &active_lines[i];
        let total_active = lines.len().max(1);
        let duplicate_ratio =
            (dup_covered_lines[i].len() as f32 / total_active as f32).clamp(0.0, 1.0);

        let mut matches = std::mem::take(&mut raw_matches[i]);
        matches.sort_by(|a, b| {
            b.same_file
                .cmp(&a.same_file)
                .then_with(|| b.line_count.cmp(&a.line_count))
                .then_with(|| a.start_line.cmp(&b.start_line))
        });
        matches.dedup_by(|a, b| {
            a.peer_rel_path == b.peer_rel_path
                && a.start_line == b.start_line
                && a.peer_start_line == b.peer_start_line
        });
        let longest_duplicate_lines = matches.iter().map(|m| m.line_count).max().unwrap_or(0);
        matches.truncate(6);

        let (ambiguous_anchor_ratio, sample_anchors) = compute_file_patch_ambiguity(lines);

        reports[i] = PatchabilityReport {
            duplicate_ratio,
            ambiguous_anchor_ratio,
            longest_duplicate_lines,
            duplicates: matches,
            sample_anchors,
        };
    }

    reports
}

fn compute_file_patch_ambiguity(lines: &[&CleanLine]) -> (f32, Vec<AmbiguousAnchor>) {
    if lines.len() < ANCHOR_WINDOW_LINES * 2 {
        return (0.0, Vec::new());
    }
    let mut buckets: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut total_valid = 0usize;

    for start in 0..=lines.len() - ANCHOR_WINDOW_LINES {
        let window = &lines[start..start + ANCHOR_WINDOW_LINES];
        if !is_informative_window(window, ANCHOR_WINDOW_MIN_CHARS) {
            continue;
        }
        total_valid += 1;
        let fp = hash_window(window);
        buckets.entry(fp).or_default().push(start);
    }
    if total_valid == 0 {
        return (0.0, Vec::new());
    }

    let mut ambiguous_windows = 0usize;
    let mut samples = Vec::new();

    for starts in buckets.values() {
        if starts.len() < 2 {
            continue;
        }
        // 分组核对原文防止哈希碰撞，并要求非重叠
        let mut exact_groups: Vec<Vec<usize>> = Vec::new();
        for &s in starts {
            let win = &lines[s..s + ANCHOR_WINDOW_LINES];
            if let Some(group) = exact_groups.iter_mut().find(|g| {
                let first = g[0];
                windows_equal(&lines[first..first + ANCHOR_WINDOW_LINES], win)
            }) {
                if group
                    .last()
                    .is_none_or(|&prev| s >= prev + ANCHOR_WINDOW_LINES)
                {
                    group.push(s);
                }
            } else {
                exact_groups.push(vec![s]);
            }
        }
        for group in exact_groups {
            if group.len() >= 2 {
                ambiguous_windows += group.len();
                samples.push(AmbiguousAnchor {
                    line_a: lines[group[0]].line_no,
                    line_b: lines[group[1]].line_no,
                    occurrences: group.len() as u32,
                });
            }
        }
    }

    samples.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| a.line_a.cmp(&b.line_a))
    });
    samples.truncate(5);

    let ratio = (ambiguous_windows as f32 / total_valid as f32).clamp(0.0, 1.0);
    (ratio, samples)
}

fn is_informative_window(window: &[&CleanLine], min_chars: usize) -> bool {
    let mut total_chars = 0usize;
    let mut alnum_chars = 0usize;
    let mut import_lines = 0usize;
    for line in window {
        let s = line.normalized.as_str();
        total_chars += s.len();
        alnum_chars += s.bytes().filter(|b| b.is_ascii_alphanumeric()).count();
        if s.starts_with("use ")
            || s.starts_with("import ")
            || s.starts_with("from ")
            || s.starts_with("#include")
        {
            import_lines += 1;
        }
    }
    if total_chars < min_chars {
        return false;
    }
    if import_lines * 2 >= window.len() {
        return false;
    }
    // 过滤主要由括号、符号、极短 UI 样板组成的低信息窗口
    alnum_chars * 100 >= total_chars * 38
}

fn hash_window(window: &[&CleanLine]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for line in window {
        for &b in line.normalized.as_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        h ^= 0xff;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn windows_equal(a: &[&CleanLine], b: &[&CleanLine]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b.iter())
            .all(|(la, lb)| la.normalized == lb.normalized)
}
