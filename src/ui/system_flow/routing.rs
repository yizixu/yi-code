use gpui::{Bounds, Point, Size, point, size};
use mermaid_rs_renderer::{Layout, NodeLayout, NodeShape, layout::TextBlock};
use std::{
    cmp::Ordering,
    collections::{BinaryHeap, HashMap},
};

const MARGIN: f32 = 16.;
const GRID_EPSILON: f32 = 0.001;
const BEND_PENALTY: f32 = 38.;
const CROSSING_PENALTY: f32 = 260.;
const OVERLAP_PENALTY: f32 = 140.;
const NUDGE_SPACING: f32 = 7.;
const MIN_NODE_SPACING: f32 = 58.;
const MIN_RANK_SPACING: f32 = 70.;

pub(super) const NODE_FONT_SIZE: f32 = 14.;
pub(super) const EDGE_FONT_SIZE: f32 = 12.;
pub(super) const LINE_HEIGHT_FACTOR: f32 = 1.45;
pub(super) const STEP_MAX_TEXT_WIDTH: f32 = 196.;
pub(super) const TERMINAL_MAX_TEXT_WIDTH: f32 = 176.;
pub(super) const DECISION_MAX_TEXT_WIDTH: f32 = 152.;
pub(super) const EDGE_LABEL_MAX_TEXT_WIDTH: f32 = 136.;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Side {
    Top,
    Bottom,
    Left,
    Right,
}

impl Side {
    const ALL: [Self; 4] = [Self::Top, Self::Bottom, Self::Left, Self::Right];

    fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }

    fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }

    fn index(self) -> usize {
        match self {
            Self::Top => 0,
            Self::Bottom => 1,
            Self::Left => 2,
            Self::Right => 3,
        }
    }

    fn offset(self, p: (f32, f32), dist: f32) -> (f32, f32) {
        match self {
            Self::Top => (p.0, p.1 - dist),
            Self::Bottom => (p.0, p.1 + dist),
            Self::Left => (p.0 - dist, p.1),
            Self::Right => (p.0 + dist, p.1),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PortSpec {
    at: (f32, f32),
    side: Side,
}

#[derive(Clone, Copy, Debug)]
struct Wire {
    edge_idx: usize,
    from: PortSpec,
    to: PortSpec,
    priority: u8,
}

fn bounds(node: &NodeLayout) -> Bounds<f32> {
    Bounds::new(point(node.x, node.y), size(node.width, node.height))
}

pub(super) fn label_size(label: &TextBlock) -> Size<f32> {
    size(label.width + 14., label.height + 8.)
}

pub(super) fn max_text_width_for_shape(shape: NodeShape) -> f32 {
    match shape {
        NodeShape::Diamond => DECISION_MAX_TEXT_WIDTH,
        NodeShape::Stadium | NodeShape::Circle | NodeShape::DoubleCircle => TERMINAL_MAX_TEXT_WIDTH,
        _ => STEP_MAX_TEXT_WIDTH,
    }
}

/// Inner horizontal width guaranteed safe for text inside a node of `shape`.
pub(super) fn inner_text_width(node: &NodeLayout) -> f32 {
    match node.shape {
        NodeShape::Diamond => {
            let bh = node.label.height;
            (node.width * (1. - (bh + 8.) / node.height.max(1.))).max(16.)
        }
        NodeShape::Stadium => {
            let r = node.height * 0.5;
            let hy = (node.label.height * 0.5).min(r);
            let cap_inset = r - (r * r - hy * hy).max(0.).sqrt();
            (node.width - 2. * (10. + cap_inset)).max(16.)
        }
        _ => (node.width - 20.).max(16.),
    }
}

/// Fallback text-width estimator used by unit tests (no window/font system).
#[cfg(test)]
pub(super) fn estimate_text_width(text: &str, font_size: f32) -> f32 {
    let mut units = 0.0f32;
    for ch in text.chars() {
        units += if is_wide_char(ch) {
            1.02
        } else if ch.is_whitespace() {
            0.32
        } else if ch.is_ascii_uppercase() {
            0.68
        } else if ch.is_ascii_digit() {
            0.60
        } else if matches!(
            ch,
            'i' | 'l' | 'I' | 'j' | '.' | ',' | ':' | ';' | '|' | '!'
        ) {
            0.30
        } else if matches!(ch, 'm' | 'w' | 'M' | 'W' | '@' | '%' | '#') {
            0.88
        } else if ch.is_ascii() {
            0.57
        } else {
            0.95
        };
    }
    units * font_size
}

fn is_wide_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{1100}'..='\u{11ff}'
            | '\u{2e80}'..='\u{a4cf}'
            | '\u{ac00}'..='\u{d7ff}'
            | '\u{f900}'..='\u{faff}'
            | '\u{fe10}'..='\u{fe1f}'
            | '\u{fe30}'..='\u{fe4f}'
            | '\u{ff01}'..='\u{ff60}'
            | '\u{ffe0}'..='\u{ffe6}'
            | '\u{20000}'..='\u{2fa1f}'
            | '\u{30000}'..='\u{323af}'
            | '\u{2600}'..='\u{27bf}'
            | '\u{1f000}'..='\u{1faff}'
    )
}

fn is_closing_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '！'
            | '？'
            | '、'
            | '；'
            | '：'
            | '）'
            | '》'
            | '】'
            | '”'
            | '’'
            | '?'
            | '!'
            | '.'
            | ','
            | ';'
            | ':'
            | ')'
            | ']'
            | '}'
    )
}

fn normalize_breaks(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace("\\n", "\n")
        .replace("<br />", "\n")
        .replace("<br/>", "\n")
        .replace("<br>", "\n")
}

/// Breaks a paragraph into wrapping units while keeping Latin words intact,
/// splitting CJK per character, and attaching closing punctuation to the
/// preceding unit.
fn wrap_tokens(paragraph: &str) -> Vec<String> {
    let chars: Vec<char> = paragraph.chars().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            let mut ws = String::new();
            while i < chars.len() && chars[i].is_whitespace() {
                ws.push(chars[i]);
                i += 1;
            }
            if !tokens.is_empty() && i < chars.len() {
                tokens.push(ws);
            }
            continue;
        }
        if is_wide_char(ch) {
            let mut tok = String::from(ch);
            i += 1;
            while i < chars.len() && is_closing_punct(chars[i]) {
                tok.push(chars[i]);
                i += 1;
            }
            tokens.push(tok);
            continue;
        }
        let mut word = String::new();
        while i < chars.len() && !chars[i].is_whitespace() && !is_wide_char(chars[i]) {
            let c = chars[i];
            word.push(c);
            i += 1;
            if matches!(c, '_' | '-' | '/' | '.' | ':')
                && i < chars.len()
                && !is_closing_punct(chars[i])
            {
                break;
            }
        }
        if !word.is_empty() {
            if is_closing_punct(word.chars().next().unwrap_or(' '))
                && let Some(prev) = tokens.last_mut()
                && !prev.trim().is_empty()
            {
                prev.push_str(&word);
            } else {
                tokens.push(word);
            }
        }
    }
    tokens
}

fn hard_break_token(
    token: &str,
    max_width: f32,
    font_size: f32,
    measure: &dyn Fn(&str, f32) -> f32,
) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in token.chars() {
        let mut candidate = current.clone();
        candidate.push(ch);
        if !current.is_empty() && measure(&candidate, font_size) > max_width {
            parts.push(current);
            current = String::from(ch);
        } else {
            current = candidate;
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    parts
}

pub(super) fn wrap_and_measure_block(
    text: &str,
    font_size: f32,
    line_height_factor: f32,
    max_width: f32,
    measure: &dyn Fn(&str, f32) -> f32,
) -> TextBlock {
    let normalized = normalize_breaks(text);
    let max_w = max_width.max(font_size * 1.5);
    let mut lines: Vec<String> = Vec::new();

    for raw_line in normalized.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if measure(trimmed, font_size) <= max_w {
            lines.push(trimmed.to_owned());
            continue;
        }
        let tokens = wrap_tokens(trimmed);
        let mut current = String::new();
        for tok in tokens {
            let is_space = tok.trim().is_empty();
            if is_space && current.is_empty() {
                continue;
            }
            let candidate = if current.is_empty() {
                tok.clone()
            } else {
                format!("{current}{tok}")
            };
            if measure(&candidate, font_size) <= max_w {
                current = candidate;
                continue;
            }
            let flushed = current.trim_end().to_owned();
            if !flushed.is_empty() {
                lines.push(flushed);
            }
            current.clear();
            if is_space {
                continue;
            }
            let tok_trimmed = tok.trim_start();
            if measure(tok_trimmed, font_size) <= max_w {
                current.push_str(tok_trimmed);
            } else {
                let mut pieces = hard_break_token(tok_trimmed, max_w, font_size, measure);
                if let Some(last) = pieces.pop() {
                    lines.extend(pieces);
                    current = last;
                }
            }
        }
        let flushed = current.trim_end().to_owned();
        if !flushed.is_empty() {
            lines.push(flushed);
        }
    }

    if lines.is_empty() {
        lines.push(String::new());
    }

    let width = lines
        .iter()
        .map(|line| measure(line, font_size))
        .fold(0.0f32, f32::max);
    let height = lines.len() as f32 * font_size * line_height_factor;
    TextBlock {
        lines,
        width,
        height,
    }
}

/// Computes node bounding dimensions mathematically guaranteed to contain
/// `label` inside the rendered shape (rectangle, stadium cap arcs, or diamond).
pub(super) fn shape_box_size(shape: NodeShape, label: &TextBlock) -> (f32, f32) {
    match shape {
        NodeShape::Diamond => {
            let a = label.width + 22.;
            let b = label.height + 16.;
            let k = (a / b.max(1.)).clamp(1.35, 1.85);
            let width = (a + k * b).max(96.);
            let height = (b + a / k).max(58.);
            (width, height)
        }
        NodeShape::Stadium => {
            let height = (label.height + 22.).max(38.);
            let r = height * 0.5;
            let hy = (label.height * 0.5).min(r);
            let cap_inset = r - (r * r - hy * hy).max(0.).sqrt();
            let width = (label.width + 2. * (16. + cap_inset)).max(height + 24.);
            (width, height)
        }
        _ => {
            let width = (label.width + 36.).max(80.);
            let height = (label.height + 22.).max(38.);
            (width, height)
        }
    }
}

pub(super) fn apply_measured_blocks(
    layout: &mut Layout,
    node_blocks: &HashMap<String, TextBlock>,
    edge_blocks: &[Option<TextBlock>],
) {
    for node in layout.nodes.values_mut() {
        if node.hidden {
            continue;
        }
        if let Some(block) = node_blocks.get(&node.id) {
            let center_x = node.x + node.width * 0.5;
            let center_y = node.y + node.height * 0.5;
            let (width, height) = shape_box_size(node.shape, block);
            node.label = block.clone();
            node.width = width;
            node.height = height;
            node.x = center_x - width * 0.5;
            node.y = center_y - height * 0.5;
        }
    }
    for (edge, block) in layout.edges.iter_mut().zip(edge_blocks.iter()) {
        edge.label = block.clone();
    }
}

fn group_ranks(layout: &Layout) -> Vec<Vec<String>> {
    let mut items: Vec<(String, f32, f32)> = layout
        .nodes
        .values()
        .filter(|n| !n.hidden)
        .map(|n| (n.id.clone(), n.y + n.height * 0.5, n.height))
        .collect();
    items.sort_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut ranks: Vec<(f32, f32, Vec<String>)> = Vec::new();
    for (id, cy, h) in items {
        if let Some((rank_cy, rank_h, bucket)) = ranks.last_mut()
            && (cy - *rank_cy).abs() <= (*rank_h).max(h) * 0.55
        {
            let count = bucket.len() as f32;
            *rank_cy = (*rank_cy * count + cy) / (count + 1.);
            *rank_h = rank_h.max(h);
            bucket.push(id);
        } else {
            ranks.push((cy, h, vec![id]));
        }
    }
    let mut result = Vec::with_capacity(ranks.len());
    for (_, _, mut bucket) in ranks {
        bucket.sort_by(|a, b| {
            let na = &layout.nodes[a];
            let nb = &layout.nodes[b];
            (na.x + na.width * 0.5)
                .total_cmp(&(nb.x + nb.width * 0.5))
                .then_with(|| a.cmp(b))
        });
        result.push(bucket);
    }
    result
}

/// Ensures resized nodes never overlap horizontally inside a rank or vertically across ranks.
pub(super) fn spread_overlapping_nodes(layout: &mut Layout) {
    let ranks = group_ranks(layout);
    for bucket in &ranks {
        if bucket.len() <= 1 {
            continue;
        }
        let centers: Vec<f32> = bucket
            .iter()
            .map(|id| {
                let n = &layout.nodes[id];
                n.x + n.width * 0.5
            })
            .collect();
        let original_mid = (centers.first().unwrap_or(&0.) + centers.last().unwrap_or(&0.)) * 0.5;
        let mut cursor = centers[0] - layout.nodes[&bucket[0]].width * 0.5;
        let mut new_lefts = Vec::with_capacity(bucket.len());
        for (idx, id) in bucket.iter().enumerate() {
            let n = &layout.nodes[id];
            if idx == 0 {
                new_lefts.push(n.x);
                cursor = n.x + n.width;
            } else {
                let desired = n.x.max(cursor + MIN_NODE_SPACING);
                new_lefts.push(desired);
                cursor = desired + n.width;
            }
        }
        let first_center = new_lefts[0] + layout.nodes[&bucket[0]].width * 0.5;
        let last_id = bucket.last().unwrap();
        let last_center = new_lefts.last().unwrap() + layout.nodes[last_id].width * 0.5;
        let shift = original_mid - (first_center + last_center) * 0.5;
        for (id, left) in bucket.iter().zip(new_lefts) {
            if let Some(node) = layout.nodes.get_mut(id) {
                node.x = left + shift;
            }
        }
    }

    let mut prev_bottom: Option<f32> = None;
    for bucket in &ranks {
        let mut min_top = f32::INFINITY;
        for id in bucket {
            min_top = min_top.min(layout.nodes[id].y);
        }
        if let Some(bottom) = prev_bottom {
            let needed = bottom + MIN_RANK_SPACING;
            if min_top < needed {
                let dy = needed - min_top;
                for id in bucket {
                    if let Some(node) = layout.nodes.get_mut(id) {
                        node.y += dy;
                    }
                }
            }
        }
        let mut max_bottom = f32::NEG_INFINITY;
        for id in bucket {
            let n = &layout.nodes[id];
            max_bottom = max_bottom.max(n.y + n.height);
        }
        prev_bottom = Some(max_bottom);
    }
}

type Point2 = (f32, f32);
type Segment2 = (Point2, Point2);
type RankEdgeSeg<'a> = (&'a str, &'a str, Point2, Point2);
type PortSlot = (usize, bool, f32);

fn count_edge_crossings_between_ranks(
    edges: &[(String, String)],
    node_centers: &HashMap<String, (f32, f32)>,
) -> usize {
    let mut segs: Vec<RankEdgeSeg<'_>> = Vec::new();
    for (from, to) in edges {
        if let (Some(&a), Some(&b)) = (node_centers.get(from), node_centers.get(to))
            && from != to
            && b.1 > a.1 + 1.
        {
            segs.push((from.as_str(), to.as_str(), a, b));
        }
    }
    let mut crossings = 0;
    for i in 0..segs.len() {
        for j in (i + 1)..segs.len() {
            let (af, at, a1, a2) = segs[i];
            let (bf, bt, b1, b2) = segs[j];
            if af == bf || af == bt || at == bf || at == bt {
                continue;
            }
            if segments_cross_strict(a1, a2, b1, b2) {
                crossings += 1;
            }
        }
    }
    crossings
}

fn segments_cross_strict(a1: (f32, f32), a2: (f32, f32), b1: (f32, f32), b2: (f32, f32)) -> bool {
    let cross = |o: (f32, f32), p: (f32, f32), q: (f32, f32)| -> f32 {
        (p.0 - o.0) * (q.1 - o.1) - (p.1 - o.1) * (q.0 - o.0)
    };
    let d1 = cross(a1, a2, b1);
    let d2 = cross(a1, a2, b2);
    let d3 = cross(b1, b2, a1);
    let d4 = cross(b1, b2, a2);
    ((d1 > 0. && d2 < 0.) || (d1 < 0. && d2 > 0.)) && ((d3 > 0. && d4 < 0.) || (d3 < 0. && d4 > 0.))
}

/// Performs adjacent swaps inside each rank whenever doing so strictly reduces
/// forward-edge crossings.
pub(super) fn untwist_ranks(layout: &mut Layout) {
    let ranks = group_ranks(layout);
    let edges: Vec<(String, String)> = layout
        .edges
        .iter()
        .map(|e| (e.from.clone(), e.to.clone()))
        .collect();
    let mut improved = true;
    let mut passes = 0;
    while improved && passes < 6 {
        improved = false;
        passes += 1;
        for bucket in &ranks {
            if bucket.len() < 2 {
                continue;
            }
            for i in 0..(bucket.len() - 1) {
                let a = &bucket[i];
                let b = &bucket[i + 1];
                let mut centers: HashMap<String, (f32, f32)> = layout
                    .nodes
                    .values()
                    .filter(|n| !n.hidden)
                    .map(|n| (n.id.clone(), (n.x + n.width * 0.5, n.y + n.height * 0.5)))
                    .collect();
                let before = count_edge_crossings_between_ranks(&edges, &centers);
                if before == 0 {
                    continue;
                }
                let ax = centers[a].0;
                let bx = centers[b].0;
                centers.get_mut(a).unwrap().0 = bx;
                centers.get_mut(b).unwrap().0 = ax;
                let after = count_edge_crossings_between_ranks(&edges, &centers);
                if after < before {
                    let (na_w, nb_w) = (layout.nodes[a].width, layout.nodes[b].width);
                    if let Some(na) = layout.nodes.get_mut(a) {
                        na.x = bx - na_w * 0.5;
                    }
                    if let Some(nb) = layout.nodes.get_mut(b) {
                        nb.x = ax - nb_w * 0.5;
                    }
                    improved = true;
                }
            }
        }
    }
    spread_overlapping_nodes(layout);
}

// Align the centers of simple chains before applying saved manual positions,
// without introducing extra crossings or overlapping other nodes.
pub(super) fn align_columns(layout: &mut Layout) {
    let edges: Vec<_> = layout
        .edges
        .iter()
        .map(|e| (e.from.clone(), e.to.clone()))
        .collect();
    let mut sorted = edges.clone();
    sorted.sort_by(|a, b| layout.nodes[&a.0].y.total_cmp(&layout.nodes[&b.0].y));
    for (from_id, to_id) in sorted {
        let from = bounds(&layout.nodes[&from_id]);
        let to = bounds(&layout.nodes[&to_id]);
        let dx = from.center().x - to.center().x;
        if from.bottom() > to.top() || dx.abs() > from.size.width.min(to.size.width) * 0.5 {
            continue;
        }
        let aligned = Bounds::centered_at(point(from.center().x, to.center().y), to.size);
        let clearance = aligned.dilate(MARGIN);
        if layout
            .nodes
            .values()
            .any(|n| !n.hidden && n.id != to_id && bounds(n).intersects(&clearance))
        {
            continue;
        }
        let mut centers: HashMap<String, (f32, f32)> = layout
            .nodes
            .values()
            .filter(|n| !n.hidden)
            .map(|n| (n.id.clone(), (n.x + n.width * 0.5, n.y + n.height * 0.5)))
            .collect();
        let before = count_edge_crossings_between_ranks(&edges, &centers);
        centers.get_mut(&to_id).unwrap().0 = aligned.center().x;
        let after = count_edge_crossings_between_ranks(&edges, &centers);
        if after <= before
            && let Some(node) = layout.nodes.get_mut(&to_id)
        {
            node.x = aligned.left();
        }
    }
}

fn choose_sides(
    from_node: &NodeLayout,
    to_node: &NodeLayout,
    obstacles: &[Bounds<f32>],
    forward_spans: &[(f32, f32)],
) -> (Side, Side, u8) {
    let from = bounds(from_node);
    let to = bounds(to_node);
    let source = from.center();
    let target = to.center();

    if from_node.id == to_node.id {
        return (Side::Right, Side::Top, 3);
    }
    if to.top() >= from.bottom() {
        let lane = Bounds::from_corners(
            point(source.x.min(target.x), from.bottom()),
            point(source.x.max(target.x), to.top()),
        );
        let blocked_same_col =
            (source.x - target.x).abs() < MARGIN && obstacles.iter().any(|b| b.intersects(&lane));
        if blocked_same_col {
            // Pick the outer side with fewer nodes on that half.
            let left_count = obstacles
                .iter()
                .filter(|b| b.center().x < source.x - 1. && b.intersects(&lane.dilate(120.)))
                .count();
            let right_count = obstacles
                .iter()
                .filter(|b| b.center().x > source.x + 1. && b.intersects(&lane.dilate(120.)))
                .count();
            let side = if left_count <= right_count {
                Side::Left
            } else {
                Side::Right
            };
            return (side, side, 2);
        }
        // Check if this is a clean downward edge or a side branch from a diamond.
        let priority = if (source.x - target.x).abs() < MARGIN {
            0
        } else {
            1
        };
        return (Side::Bottom, Side::Top, priority);
    }
    if to.bottom() <= from.top() {
        // Back/retry edge: pick left or right outer channel based on least overlap
        // with forward edges and shortest outer detour.
        let min_x = obstacles
            .iter()
            .map(Bounds::left)
            .fold(f32::INFINITY, f32::min);
        let max_x = obstacles
            .iter()
            .map(Bounds::right)
            .fold(f32::NEG_INFINITY, f32::max);
        let left_cost = (source.x - min_x) + (target.x - min_x);
        let right_cost = (max_x - source.x) + (max_x - target.x);
        let (y_lo, y_hi) = (
            to.center().y.min(from.center().y),
            to.center().y.max(from.center().y),
        );
        let left_fwd = forward_spans
            .iter()
            .filter(|&&(x, y)| x < source.x.min(target.x) && y >= y_lo && y <= y_hi)
            .count() as f32;
        let right_fwd = forward_spans
            .iter()
            .filter(|&&(x, y)| x > source.x.max(target.x) && y >= y_lo && y <= y_hi)
            .count() as f32;
        let side = if left_cost + left_fwd * 40. <= right_cost + right_fwd * 40. {
            Side::Left
        } else {
            Side::Right
        };
        return (side, side, 3);
    }
    if source.x < target.x {
        (Side::Right, Side::Left, 1)
    } else {
        (Side::Left, Side::Right, 1)
    }
}

/// Assigns diamond decision exits left / bottom / right so multi-branch forks
/// fan out cleanly instead of stacking on the bottom vertex.
fn assign_ports(layout: &Layout, nodes: &[Bounds<f32>]) -> Vec<Wire> {
    let mut forward_spans = Vec::new();
    for edge in &layout.edges {
        let a = bounds(&layout.nodes[&edge.from]).center();
        let b = bounds(&layout.nodes[&edge.to]).center();
        if b.y > a.y {
            forward_spans.push(((a.x + b.x) * 0.5, (a.y + b.y) * 0.5));
        }
    }

    let mut raw: Vec<(usize, Side, Side, u8)> = layout
        .edges
        .iter()
        .enumerate()
        .map(|(idx, edge)| {
            let (s, e, prio) = choose_sides(
                &layout.nodes[&edge.from],
                &layout.nodes[&edge.to],
                nodes,
                &forward_spans,
            );
            (idx, s, e, prio)
        })
        .collect();

    // Spread downward exits on Diamond decisions onto Left / Bottom / Right.
    let mut by_from: HashMap<&str, Vec<usize>> = HashMap::new();
    for (pos, (edge_idx, start, _, _)) in raw.iter().enumerate() {
        let edge = &layout.edges[*edge_idx];
        if layout.nodes[&edge.from].shape == NodeShape::Diamond && *start == Side::Bottom {
            by_from.entry(edge.from.as_str()).or_default().push(pos);
        }
    }
    for (from_id, positions) in by_from {
        if positions.len() < 2 {
            continue;
        }
        let from_center = bounds(&layout.nodes[from_id]).center();
        let mut sorted = positions;
        sorted.sort_by(|&a, &b| {
            let ta = bounds(&layout.nodes[&layout.edges[raw[a].0].to]).center();
            let tb = bounds(&layout.nodes[&layout.edges[raw[b].0].to]).center();
            ta.x.total_cmp(&tb.x).then_with(|| ta.y.total_cmp(&tb.y))
        });
        if sorted.len() == 2 {
            let left_dx = bounds(&layout.nodes[&layout.edges[raw[sorted[0]].0].to])
                .center()
                .x
                - from_center.x;
            let right_dx = bounds(&layout.nodes[&layout.edges[raw[sorted[1]].0].to])
                .center()
                .x
                - from_center.x;
            if left_dx < -12. && right_dx > 12. {
                raw[sorted[0]].1 = Side::Left;
                raw[sorted[1]].1 = Side::Right;
            } else if right_dx.abs() >= left_dx.abs() {
                raw[sorted[1]].1 = Side::Right;
            } else {
                raw[sorted[0]].1 = Side::Left;
            }
        } else {
            let first = sorted[0];
            let last = *sorted.last().unwrap();
            let first_dx = bounds(&layout.nodes[&layout.edges[raw[first].0].to])
                .center()
                .x
                - from_center.x;
            let last_dx = bounds(&layout.nodes[&layout.edges[raw[last].0].to])
                .center()
                .x
                - from_center.x;
            if first_dx < -12. {
                raw[first].1 = Side::Left;
            }
            if last_dx > 12. {
                raw[last].1 = Side::Right;
            }
        }
    }

    // Collect port slots per (node, side) and distribute multiple non-diamond ports evenly.
    let mut groups: HashMap<(&str, Side), Vec<PortSlot>> = HashMap::new();
    for (pos, (edge_idx, s, e, _)) in raw.iter().enumerate() {
        let edge = &layout.edges[*edge_idx];
        let a = bounds(&layout.nodes[&edge.from]).center();
        let b = bounds(&layout.nodes[&edge.to]).center();
        let key_from = if s.is_horizontal() { b.y } else { b.x };
        let key_to = if e.is_horizontal() { a.y } else { a.x };
        groups
            .entry((edge.from.as_str(), *s))
            .or_default()
            .push((pos, true, key_from));
        groups
            .entry((edge.to.as_str(), *e))
            .or_default()
            .push((pos, false, key_to));
    }

    let mut from_ports: Vec<PortSpec> = raw
        .iter()
        .map(|(idx, s, _, _)| {
            let r = bounds(&layout.nodes[&layout.edges[*idx].from]);
            PortSpec {
                at: side_center(r, *s),
                side: *s,
            }
        })
        .collect();
    let mut to_ports: Vec<PortSpec> = raw
        .iter()
        .map(|(idx, _, e, _)| {
            let r = bounds(&layout.nodes[&layout.edges[*idx].to]);
            PortSpec {
                at: side_center(r, *e),
                side: *e,
            }
        })
        .collect();

    for ((node_id, side), mut members) in groups {
        let node = &layout.nodes[node_id];
        if members.len() <= 1 || node.shape == NodeShape::Diamond {
            continue;
        }
        let rect = bounds(node);
        members.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
        let count = members.len();
        let max_span = if side.is_horizontal() {
            (rect.size.height * 0.5).max(0.)
        } else {
            (rect.size.width * 0.5).max(0.)
        };
        let step = if count > 1 {
            (max_span / (count - 1) as f32)
                .clamp(10., 18.)
                .min(max_span / (count - 1) as f32)
        } else {
            0.
        };
        for (i, (pos, is_from, _)) in members.into_iter().enumerate() {
            let offset = (i as f32 - (count - 1) as f32 * 0.5) * step;
            let at = if side.is_horizontal() {
                let c = side_center(rect, side);
                (c.0, c.1 + offset)
            } else {
                let c = side_center(rect, side);
                (c.0 + offset, c.1)
            };
            if is_from {
                from_ports[pos].at = at;
            } else {
                to_ports[pos].at = at;
            }
        }
    }

    let mut wires: Vec<Wire> = raw
        .into_iter()
        .enumerate()
        .map(|(pos, (edge_idx, _, _, priority))| Wire {
            edge_idx,
            from: from_ports[pos],
            to: to_ports[pos],
            priority,
        })
        .collect();
    wires.sort_by_key(|w| (w.priority, w.edge_idx));
    wires
}

fn side_center(rect: Bounds<f32>, side: Side) -> (f32, f32) {
    let p = match side {
        Side::Top => rect.top_center(),
        Side::Bottom => rect.bottom_center(),
        Side::Left => rect.left_center(),
        Side::Right => rect.right_center(),
    };
    (p.x, p.y)
}

fn dedup_coords(mut values: Vec<f32>) -> Vec<f32> {
    values.retain(|v| v.is_finite());
    values.sort_by(f32::total_cmp);
    let mut out: Vec<f32> = Vec::with_capacity(values.len());
    for v in values {
        if out.last().is_none_or(|prev| v - prev > GRID_EPSILON) {
            out.push(v);
        }
    }
    out
}

fn closed_range(v: &[f32], lo: f32, hi: f32) -> (usize, usize) {
    (
        v.partition_point(|&x| x < lo - GRID_EPSILON),
        v.partition_point(|&x| x <= hi + GRID_EPSILON),
    )
}

fn open_range(v: &[f32], lo: f32, hi: f32) -> (usize, usize) {
    (
        v.partition_point(|&x| x <= lo + GRID_EPSILON),
        v.partition_point(|&x| x < hi - GRID_EPSILON),
    )
}

fn line_index(v: &[f32], coord: f32) -> Option<usize> {
    let i = v.partition_point(|&x| x < coord - GRID_EPSILON);
    (i < v.len() && (v[i] - coord).abs() <= GRID_EPSILON).then_some(i)
}

struct RoutingGrid {
    xs: Vec<f32>,
    ys: Vec<f32>,
    blocked: Vec<bool>,
    h_blocked: Vec<bool>,
    v_blocked: Vec<bool>,
    // Track how many routed segments occupy each horizontal / vertical grid edge.
    h_used: Vec<u16>,
    v_used: Vec<u16>,
    // Track whether a vertex is crossed by a horizontal or vertical routed edge.
    cross_h: Vec<u16>,
    cross_v: Vec<u16>,
}

impl RoutingGrid {
    fn build(nodes: &[Bounds<f32>], wires: &[Wire]) -> Self {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        let mut min_x = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for b in nodes {
            let l = b.left() - MARGIN;
            let r = b.right() + MARGIN;
            let t = b.top() - MARGIN;
            let bt = b.bottom() + MARGIN;
            xs.extend([l, r]);
            ys.extend([t, bt]);
            min_x = min_x.min(l);
            max_x = max_x.max(r);
            min_y = min_y.min(t);
            max_y = max_y.max(bt);
        }
        // Add outer ring corridors for clean bypass/return paths.
        if min_x.is_finite() {
            xs.extend([min_x - MARGIN * 1.4, max_x + MARGIN * 1.4]);
            ys.extend([min_y - MARGIN * 1.2, max_y + MARGIN * 1.2]);
        }
        // Add horizontal/vertical corridor midlines between adjacent obstacles.
        let sorted_y = dedup_coords(nodes.iter().flat_map(|b| [b.top(), b.bottom()]).collect());
        for pair in sorted_y.windows(2) {
            let gap = pair[1] - pair[0];
            if gap > MARGIN * 1.2 {
                ys.push((pair[0] + pair[1]) * 0.5);
            }
        }
        let sorted_x = dedup_coords(nodes.iter().flat_map(|b| [b.left(), b.right()]).collect());
        for pair in sorted_x.windows(2) {
            let gap = pair[1] - pair[0];
            if gap > MARGIN * 1.2 {
                xs.push((pair[0] + pair[1]) * 0.5);
            }
        }
        for w in wires {
            let sa = w.from.side.offset(w.from.at, MARGIN);
            let sb = w.to.side.offset(w.to.at, MARGIN);
            xs.extend([sa.0, sb.0]);
            ys.extend([sa.1, sb.1]);
        }

        let xs = dedup_coords(xs);
        let ys = dedup_coords(ys);
        let nx = xs.len();
        let n = nx * ys.len();
        let mut grid = Self {
            xs,
            ys,
            blocked: vec![false; n],
            h_blocked: vec![false; n],
            v_blocked: vec![false; n],
            h_used: vec![0; n],
            v_used: vec![0; n],
            cross_h: vec![0; n],
            cross_v: vec![0; n],
        };
        for b in nodes {
            let (ox_min, oy_min) = (b.left() - MARGIN, b.top() - MARGIN);
            let (ox_max, oy_max) = (b.right() + MARGIN, b.bottom() + MARGIN);
            let (cxa, cxb) = closed_range(&grid.xs, ox_min, ox_max);
            let (cya, cyb) = closed_range(&grid.ys, oy_min, oy_max);
            let (oxa, oxb) = open_range(&grid.xs, ox_min, ox_max);
            let (oya, oyb) = open_range(&grid.ys, oy_min, oy_max);
            for j in oya..oyb {
                for i in cxa..cxb.saturating_sub(1) {
                    grid.h_blocked[j * nx + i] = true;
                }
                for i in oxa..oxb {
                    grid.blocked[j * nx + i] = true;
                }
            }
            for i in oxa..oxb {
                for j in cya..cyb.saturating_sub(1) {
                    grid.v_blocked[j * nx + i] = true;
                }
            }
        }
        grid
    }

    fn nx(&self) -> usize {
        self.xs.len()
    }

    fn vertex(&self, p: (f32, f32)) -> Option<usize> {
        let i = line_index(&self.xs, p.0)?;
        let j = line_index(&self.ys, p.1)?;
        let v = j * self.nx() + i;
        (!self.blocked[v]).then_some(v)
    }

    fn point(&self, v: usize) -> (f32, f32) {
        (self.xs[v % self.nx()], self.ys[v / self.nx()])
    }

    fn step(&self, v: usize, d: Side) -> Option<(usize, usize, bool)> {
        let nx = self.nx();
        let (i, j) = (v % nx, v / nx);
        let (next, edge_idx, horizontal) = match d {
            Side::Left if i > 0 && !self.h_blocked[v - 1] => (v - 1, v - 1, true),
            Side::Right if i + 1 < nx && !self.h_blocked[v] => (v + 1, v, true),
            Side::Top if j > 0 && !self.v_blocked[v - nx] => (v - nx, v - nx, false),
            Side::Bottom if j + 1 < self.ys.len() && !self.v_blocked[v] => (v + nx, v, false),
            _ => return None,
        };
        (!self.blocked[next]).then_some((next, edge_idx, horizontal))
    }

    fn mark_path(&mut self, path: &[usize]) {
        let nx = self.nx();
        for pair in path.windows(2) {
            let (u, v) = (pair[0], pair[1]);
            if v == u + 1 {
                self.h_used[u] = self.h_used[u].saturating_add(1);
                self.cross_h[u] = self.cross_h[u].saturating_add(1);
                self.cross_h[v] = self.cross_h[v].saturating_add(1);
            } else if u == v + 1 {
                self.h_used[v] = self.h_used[v].saturating_add(1);
                self.cross_h[u] = self.cross_h[u].saturating_add(1);
                self.cross_h[v] = self.cross_h[v].saturating_add(1);
            } else if v == u + nx {
                self.v_used[u] = self.v_used[u].saturating_add(1);
                self.cross_v[u] = self.cross_v[u].saturating_add(1);
                self.cross_v[v] = self.cross_v[v].saturating_add(1);
            } else if u == v + nx {
                self.v_used[v] = self.v_used[v].saturating_add(1);
                self.cross_v[u] = self.cross_v[u].saturating_add(1);
                self.cross_v[v] = self.cross_v[v].saturating_add(1);
            }
        }
    }

    fn find(&self, start: usize, first: Side, goal: usize, last: Side) -> Option<Vec<usize>> {
        #[derive(Clone, Copy, PartialEq)]
        struct Open {
            f: f32,
            state: u32,
        }
        impl Eq for Open {}
        impl Ord for Open {
            fn cmp(&self, other: &Self) -> Ordering {
                other
                    .f
                    .total_cmp(&self.f)
                    .then_with(|| other.state.cmp(&self.state))
            }
        }
        impl PartialOrd for Open {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        let states = self.blocked.len() * 4;
        let mut g = vec![f32::INFINITY; states];
        let mut parent = vec![u32::MAX; states];
        let mut done = vec![false; states];
        let mut heap = BinaryHeap::new();

        let target = self.point(goal);
        let h = |v: usize| {
            let p = self.point(v);
            (p.0 - target.0).abs() + (p.1 - target.1).abs()
        };

        let s0 = start * 4 + first.index();
        g[s0] = 0.;
        heap.push(Open {
            f: h(start),
            state: s0 as u32,
        });
        let mut best = (f32::INFINITY, u32::MAX);

        while let Some(Open { f, state }) = heap.pop() {
            if f >= best.0 {
                break;
            }
            let s = state as usize;
            if done[s] {
                continue;
            }
            done[s] = true;
            let (v, d) = (s / 4, Side::ALL[s % 4]);
            let cost_so_far = g[s];
            if v == goal {
                let total = cost_so_far + if d == last { 0. } else { BEND_PENALTY };
                if total < best.0 {
                    best = (total, state);
                }
                continue;
            }
            for nd in Side::ALL {
                if nd == d.opposite() {
                    continue;
                }
                let Some((n, edge_idx, horizontal)) = self.step(v, nd) else {
                    continue;
                };
                let ns = n * 4 + nd.index();
                if done[ns] {
                    continue;
                }
                let a = self.point(v);
                let b = self.point(n);
                let len = (a.0 - b.0).abs() + (a.1 - b.1).abs();
                let bend = if nd == d { 0. } else { BEND_PENALTY };
                let overlap = if horizontal {
                    self.h_used[edge_idx]
                } else {
                    self.v_used[edge_idx]
                } as f32
                    * OVERLAP_PENALTY;
                // Crossing occurs when entering vertex `v` or stepping through a vertex
                // occupied by a perpendicular routed segment.
                let cross = if horizontal {
                    (self.cross_v[v].min(1) + self.cross_v[n].min(1)) as f32
                } else {
                    (self.cross_h[v].min(1) + self.cross_h[n].min(1)) as f32
                } * (CROSSING_PENALTY * 0.5);
                let next_cost = cost_so_far + len + bend + overlap + cross;
                if next_cost < g[ns] {
                    g[ns] = next_cost;
                    parent[ns] = state;
                    heap.push(Open {
                        f: next_cost + h(n),
                        state: ns as u32,
                    });
                }
            }
        }
        if best.1 == u32::MAX {
            return None;
        }
        let mut path = Vec::new();
        let mut cur = best.1;
        while cur != u32::MAX {
            path.push(cur as usize / 4);
            cur = parent[cur as usize];
        }
        path.reverse();
        Some(path)
    }
}

fn simplify_points(points: impl IntoIterator<Item = (f32, f32)>) -> Vec<(f32, f32)> {
    let mut out: Vec<(f32, f32)> = Vec::new();
    for p in points {
        if out
            .last()
            .is_some_and(|l| (l.0 - p.0).abs() <= GRID_EPSILON && (l.1 - p.1).abs() <= GRID_EPSILON)
        {
            continue;
        }
        if let [.., u, v] = out.as_slice() {
            let vertical = (u.0 - v.0).abs() <= GRID_EPSILON && (v.0 - p.0).abs() <= GRID_EPSILON;
            let horizontal = (u.1 - v.1).abs() <= GRID_EPSILON && (v.1 - p.1).abs() <= GRID_EPSILON;
            if vertical || horizontal {
                out.pop();
            }
        }
        out.push(p);
    }
    out
}

fn fallback_points(from: PortSpec, to: PortSpec) -> Vec<(f32, f32)> {
    let sa = from.side.offset(from.at, MARGIN);
    let sb = to.side.offset(to.at, MARGIN);
    let (p, q) = if from.side.is_horizontal() {
        let x = (sa.0 + sb.0) * 0.5;
        ((x, sa.1), (x, sb.1))
    } else {
        let y = (sa.1 + sb.1) * 0.5;
        ((sa.0, y), (sb.0, y))
    };
    simplify_points([from.at, sa, p, q, sb, to.at])
}

/// Spreads overlapping collinear interior segments of different routes apart
/// while keeping port stubs pinned.
fn nudge_parallel_segments(routes: &mut [Vec<(f32, f32)>], routed: &[bool]) {
    #[derive(Clone, Copy)]
    struct Seg {
        route: usize,
        k: usize,
        horizontal: bool,
        at: f32,
        lo: f32,
        hi: f32,
        key: (f32, f32),
    }
    let mut segs = Vec::new();
    for (r, points) in routes.iter().enumerate() {
        if !routed[r] {
            continue;
        }
        for k in 1..points.len().saturating_sub(2) {
            let (a, b) = (points[k], points[k + 1]);
            let (before, after) = (points[k - 1], points[k + 2]);
            let horizontal = (a.1 - b.1).abs() <= GRID_EPSILON;
            let uv = |p: (f32, f32)| if horizontal { (p.0, p.1) } else { (p.1, p.0) };
            let ((ua, va), (ub, _)) = (uv(a), uv(b));
            let turn = |end: (f32, f32), next: (f32, f32)| (uv(next).1 - uv(end).1).signum();
            let (ta, tb) = (turn(a, before), turn(b, after));
            let ((u1, t1), (u2, t2)) = if ua <= ub {
                ((ua, ta), (ub, tb))
            } else {
                ((ub, tb), (ua, ta))
            };
            segs.push(Seg {
                route: r,
                k,
                horizontal,
                at: va,
                lo: u1,
                hi: u2,
                key: (t1 + t2, t1 * u1 - t2 * u2),
            });
        }
    }
    segs.sort_by(|a, b| {
        a.horizontal
            .cmp(&b.horizontal)
            .then(a.at.total_cmp(&b.at))
            .then(a.lo.total_cmp(&b.lo))
            .then(a.route.cmp(&b.route))
            .then(a.k.cmp(&b.k))
    });
    let mut shifts = Vec::new();
    let mut start = 0;
    while start < segs.len() {
        let first = segs[start];
        let mut end = start + 1;
        let mut hi = first.hi;
        while end < segs.len() {
            let s = segs[end];
            if s.horizontal != first.horizontal
                || (s.at - first.at).abs() > GRID_EPSILON
                || s.lo >= hi - GRID_EPSILON
            {
                break;
            }
            hi = hi.max(s.hi);
            end += 1;
        }
        let group = &mut segs[start..end];
        start = end;
        let mut ids: Vec<usize> = group.iter().map(|s| s.route).collect();
        ids.sort_unstable();
        ids.dedup();
        if group.len() < 2 || ids.len() < 2 {
            continue;
        }
        group.sort_by(|a, b| {
            a.key
                .0
                .total_cmp(&b.key.0)
                .then(a.key.1.total_cmp(&b.key.1))
                .then(a.route.cmp(&b.route))
        });
        let n = group.len() as f32;
        let step = NUDGE_SPACING.min(MARGIN / (n - 1.));
        for (m, s) in group.iter().enumerate() {
            let off = (m as f32 - (n - 1.) * 0.5) * step;
            if off.abs() > GRID_EPSILON {
                shifts.push((s.route, s.k, s.horizontal, off));
            }
        }
    }
    for (r, k, horizontal, off) in shifts {
        for p in &mut routes[r][k..k + 2] {
            if horizontal {
                p.1 += off;
            } else {
                p.0 += off;
            }
        }
    }
}

fn segment_hits_rect(a: (f32, f32), b: (f32, f32), rect: Bounds<f32>) -> bool {
    let (x1, x2) = (a.0.min(b.0), a.0.max(b.0));
    let (y1, y2) = (a.1.min(b.1), a.1.max(b.1));
    x2 > rect.left() && x1 < rect.right() && y2 > rect.top() && y1 < rect.bottom()
}

fn label_bounds(
    points: &[(f32, f32)],
    dimensions: Size<f32>,
    occupied: &[Bounds<f32>],
    other_segments: &[Segment2],
) -> Option<Bounds<f32>> {
    points
        .windows(2)
        .enumerate()
        .flat_map(|(seg_idx, segment)| {
            let ((x, y), (u, v)) = (segment[0], segment[1]);
            let horizontal = (y - v).abs() <= GRID_EPSILON;
            let len = if horizontal {
                (u - x).abs()
            } else {
                (v - y).abs()
            };
            let room = if horizontal {
                len - dimensions.width
            } else {
                len - dimensions.height
            };
            let is_last = seg_idx + 2 == points.len();
            let fractions: &[f32] = if is_last {
                &[0.35, 0.5, 0.22]
            } else {
                &[0.5, 0.3, 0.7]
            };
            fractions.iter().map(move |&fraction| {
                let center = point(x + (u - x) * fraction, y + (v - y) * fraction);
                let rect = Bounds::centered_at(center, dimensions);
                let clear_boxes = !occupied.iter().any(|r| r.intersects(&rect.dilate(4.)));
                let hits_other = other_segments
                    .iter()
                    .filter(|&&(a, b)| segment_hits_rect(a, b, rect))
                    .count();
                let fits = room >= 4.;
                let prefers_center = (fraction - 0.5).abs() < 0.01;
                (
                    (
                        clear_boxes,
                        hits_other == 0,
                        fits,
                        room as i32,
                        prefers_center,
                    ),
                    rect,
                )
            })
        })
        .max_by_key(|(score, _)| *score)
        .map(|(_, rect)| rect)
}

pub(super) fn route(layout: &mut Layout) -> Bounds<f32> {
    let nodes: Vec<_> = layout
        .nodes
        .values()
        .filter(|n| !n.hidden)
        .map(bounds)
        .collect();
    let mut frame = nodes
        .iter()
        .copied()
        .reduce(|a, b| a.union(&b))
        .unwrap_or_default();
    if layout.edges.is_empty() {
        return frame;
    }

    let wires = assign_ports(layout, &nodes);
    let mut grid = RoutingGrid::build(&nodes, &wires);
    let mut routed_paths: Vec<Vec<(f32, f32)>> = vec![Vec::new(); layout.edges.len()];
    let mut routed_flags: Vec<bool> = vec![false; layout.edges.len()];

    for wire in &wires {
        let sa = wire.from.side.offset(wire.from.at, MARGIN);
        let sb = wire.to.side.offset(wire.to.at, MARGIN);
        let found = grid
            .vertex(sa)
            .zip(grid.vertex(sb))
            .and_then(|(va, vb)| grid.find(va, wire.from.side, vb, wire.to.side.opposite()));
        if let Some(path) = found {
            grid.mark_path(&path);
            routed_paths[wire.edge_idx] = simplify_points(
                std::iter::once(wire.from.at)
                    .chain(path.into_iter().map(|v| grid.point(v)))
                    .chain(std::iter::once(wire.to.at)),
            );
            routed_flags[wire.edge_idx] = true;
        } else {
            routed_paths[wire.edge_idx] = fallback_points(wire.from, wire.to);
            routed_flags[wire.edge_idx] = false;
        }
    }

    nudge_parallel_segments(&mut routed_paths, &routed_flags);

    for (edge, points) in layout.edges.iter_mut().zip(routed_paths) {
        edge.points = points;
        for &(x, y) in &edge.points {
            frame = frame.union(&Bounds::new(point(x, y), Size::default()));
        }
        edge.label_anchor = None;
    }

    let mut occupied = nodes.clone();
    let all_segments: Vec<(usize, Point2, Point2)> = layout
        .edges
        .iter()
        .enumerate()
        .flat_map(|(i, e)| e.points.windows(2).map(move |w| (i, w[0], w[1])))
        .collect();
    for (idx, edge) in layout.edges.iter_mut().enumerate() {
        let Some(label) = &edge.label else {
            continue;
        };
        let others: Vec<_> = all_segments
            .iter()
            .filter(|(owner, _, _)| *owner != idx)
            .map(|&(_, a, b)| (a, b))
            .collect();
        if let Some(rect) = label_bounds(&edge.points, label_size(label), &occupied, &others) {
            let Point { x, y } = rect.center();
            edge.label_anchor = Some((x, y));
            frame = frame.union(&rect);
            occupied.push(rect);
        }
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;
    use mermaid_rs_renderer::{LayoutConfig, Theme, compute_layout, parse_mermaid_strict};

    fn prepare_with_estimator(source: &str) -> (Layout, Bounds<f32>) {
        let graph = parse_mermaid_strict(source).unwrap().graph;
        let mut theme = Theme::modern();
        theme.font_size = NODE_FONT_SIZE;
        let mut config = LayoutConfig {
            node_padding_x: 20.,
            node_padding_y: 12.,
            rank_spacing: MIN_RANK_SPACING,
            node_spacing: MIN_NODE_SPACING,
            max_label_width_chars: 18,
            ..Default::default()
        };
        config.flowchart.order_passes = 16;
        config.flowchart.auto_spacing.enabled = false;
        config.flowchart.routing.enable_grid_router = false;

        let mut layout = compute_layout(&graph, &theme, &config);
        let node_blocks: HashMap<String, TextBlock> = layout
            .nodes
            .values()
            .filter(|n| !n.hidden)
            .map(|n| {
                let text = graph
                    .nodes
                    .get(&n.id)
                    .map(|raw| raw.label.as_str())
                    .unwrap_or("");
                (
                    n.id.clone(),
                    wrap_and_measure_block(
                        text,
                        NODE_FONT_SIZE,
                        LINE_HEIGHT_FACTOR,
                        max_text_width_for_shape(n.shape),
                        &estimate_text_width,
                    ),
                )
            })
            .collect();
        let edge_blocks: Vec<Option<TextBlock>> = graph
            .edges
            .iter()
            .map(|e| {
                e.label.as_ref().map(|label| {
                    wrap_and_measure_block(
                        label,
                        EDGE_FONT_SIZE,
                        LINE_HEIGHT_FACTOR,
                        EDGE_LABEL_MAX_TEXT_WIDTH,
                        &estimate_text_width,
                    )
                })
            })
            .collect();
        apply_measured_blocks(&mut layout, &node_blocks, &edge_blocks);
        spread_overlapping_nodes(&mut layout);
        untwist_ranks(&mut layout);
        align_columns(&mut layout);
        let frame = route(&mut layout);
        (layout, frame)
    }

    fn count_orthogonal_crossings(layout: &Layout) -> usize {
        let mut segs = Vec::new();
        for (idx, edge) in layout.edges.iter().enumerate() {
            for w in edge.points.windows(2) {
                segs.push((idx, w[0], w[1]));
            }
        }
        let mut crossings = 0;
        for i in 0..segs.len() {
            for j in (i + 1)..segs.len() {
                if segs[i].0 == segs[j].0 {
                    continue;
                }
                let (a1, a2) = (segs[i].1, segs[i].2);
                let (b1, b2) = (segs[j].1, segs[j].2);
                let a_h = (a1.1 - a2.1).abs() <= GRID_EPSILON;
                let b_h = (b1.1 - b2.1).abs() <= GRID_EPSILON;
                if a_h == b_h {
                    continue;
                }
                let (h1, h2, v1, v2) = if a_h {
                    (a1, a2, b1, b2)
                } else {
                    (b1, b2, a1, a2)
                };
                let (hx_lo, hx_hi) = (h1.0.min(h2.0), h1.0.max(h2.0));
                let (vy_lo, vy_hi) = (v1.1.min(v2.1), v1.1.max(v2.1));
                if v1.0 > hx_lo + GRID_EPSILON
                    && v1.0 < hx_hi - GRID_EPSILON
                    && h1.1 > vy_lo + GRID_EPSILON
                    && h1.1 < vy_hi - GRID_EPSILON
                {
                    crossings += 1;
                }
            }
        }
        crossings
    }

    #[test]
    fn long_cjk_and_identifiers_wrap_and_stay_inside_shapes() {
        let (layout, _) = prepare_with_estimator(
            "flowchart TD
             A([这是一段非常长的无空格中文开始节点文本用来验证胶囊圆弧内壁不会溢出]) --> B{判断非常长的没有空格的业务状态是否满足自动提交并触发告警条件？}
             B -->|这是非常长的分支条件说明文本用来确认会自动换行| C[process_very_long_identifier_without_any_spaces_in_rust_module_handler]
             B -->|否| D([结束并展示完整提示信息与下一步操作建议])",
        );

        for node in layout.nodes.values().filter(|n| !n.hidden) {
            assert!(
                node.label.lines.len() >= 2,
                "expected {} ({:?}) to wrap, got {:?}",
                node.id,
                node.shape,
                node.label.lines
            );
            let max_line_w = node
                .label
                .lines
                .iter()
                .map(|l| estimate_text_width(l, NODE_FONT_SIZE))
                .fold(0.0f32, f32::max);
            match node.shape {
                NodeShape::Diamond => {
                    let ratio = max_line_w / node.width + node.label.height / node.height;
                    assert!(
                        ratio < 1.0,
                        "diamond text overflows: ratio={ratio:.3}, w={}, h={}, text_w={max_line_w}, text_h={}",
                        node.width,
                        node.height,
                        node.label.height
                    );
                }
                NodeShape::Stadium => {
                    assert!(
                        max_line_w <= inner_text_width(node) + 0.5,
                        "stadium text overflows: text_w={max_line_w}, inner={}",
                        inner_text_width(node)
                    );
                }
                _ => {
                    assert!(
                        max_line_w + 16. <= node.width,
                        "rect text overflows: text_w={max_line_w}, node_w={}",
                        node.width
                    );
                }
            }
            assert!(node.label.height + 12. <= node.height);
        }
        let long_edge = layout
            .edges
            .iter()
            .find(|e| e.label.as_ref().is_some_and(|l| l.lines.len() >= 2));
        assert!(long_edge.is_some(), "expected long edge condition to wrap");
    }

    #[test]
    fn reroutes_cleanly_with_zero_crossings_for_branch_merge_and_retry() {
        let (layout, frame) = prepare_with_estimator(
            "flowchart TD
             A([点击登录]) --> B{账号和密码正确吗？}
             B -->|是| C[建立会话]
             B -->|否| D[提示错误]
             C --> E([进入首页])
             D -->|重新输入| A",
        );
        assert_eq!(count_orthogonal_crossings(&layout), 0);

        let mut labels = Vec::new();
        for edge in &layout.edges {
            for segment in edge.points.windows(2) {
                let ((x, y), (u, v)) = (segment[0], segment[1]);
                assert!(
                    (x - u).abs().min((y - v).abs()) <= GRID_EPSILON,
                    "{:?}",
                    edge.points
                );
            }
            if let (Some(label), Some((x, y))) = (&edge.label, edge.label_anchor) {
                let rect = Bounds::centered_at(point(x, y), label_size(label));
                assert!(
                    labels
                        .iter()
                        .all(|prev: &Bounds<f32>| !rect.intersects(prev))
                );
                assert!(frame.contains(&rect.origin) && frame.contains(&rect.bottom_right()));
                labels.push(rect);
            }
        }
        assert_eq!(labels.len(), 3);
    }

    #[test]
    fn three_way_decision_keeps_branch_labels_separate_and_avoids_crossings() {
        let (layout, _) = prepare_with_estimator(
            "flowchart TD
             A([Start]) --> B{Result?}
             B -->|Pass| C[Accept]
             B -->|Fail| D[Reject]
             B -->|Review| E[Check]
             E -->|Retry| B",
        );
        assert!(count_orthogonal_crossings(&layout) <= 1);
        let mut labels = Vec::new();
        for edge in layout.edges.iter().filter(|e| e.from == "B") {
            let (x, y) = edge.label_anchor.unwrap();
            let rect = Bounds::centered_at(point(x, y), label_size(edge.label.as_ref().unwrap()));
            assert!(
                labels
                    .iter()
                    .all(|prev: &Bounds<f32>| !rect.intersects(prev))
            );
            labels.push(rect);
        }
        assert_eq!(labels.len(), 3);
    }

    #[test]
    fn short_vertical_gaps_and_bypasses_use_different_ports() {
        let mk = |id: &str, x: f32, y: f32| NodeLayout {
            id: id.into(),
            x,
            y,
            width: 80.,
            height: 30.,
            label: TextBlock {
                lines: vec![id.into()],
                width: 20.,
                height: 14.,
            },
            shape: NodeShape::RoundRect,
            style: Default::default(),
            link: None,
            anchor_subgraph: None,
            hidden: false,
            icon: None,
        };
        let a = mk("A", 0., 0.);
        let b = mk("B", 0., 58.);
        let c = mk("C", 0., 128.);
        let boxes = [bounds(&a), bounds(&b), bounds(&c)];
        let direct = choose_sides(&a, &b, &boxes, &[]);
        assert_eq!((direct.0, direct.1), (Side::Bottom, Side::Top));
        let bypass = choose_sides(&a, &c, &boxes, &[]);
        assert!(bypass.0.is_horizontal() && bypass.0 == bypass.1);
        let retry = choose_sides(&c, &a, &boxes, &[]);
        assert!(retry.0.is_horizontal() && retry.0 == retry.1);
    }
}
