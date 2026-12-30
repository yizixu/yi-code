use gpui::{Bounds, Point, Size, point, size};
use mermaid_rs_renderer::{Layout, NodeLayout, layout::TextBlock};
use ortho_router::{Connector, Options, Port, Rect, Router, Side};
use std::collections::HashMap;

const MARGIN: f32 = 15.;
// The router merges grid coordinates within a thousandth of a logical pixel.
const GRID_EPSILON: f32 = 0.001;

fn bounds(node: &NodeLayout) -> Bounds<f32> {
    Bounds::new(point(node.x, node.y), size(node.width, node.height))
}

pub(super) fn label_size(label: &TextBlock) -> Size<f32> {
    size(label.width + 12., label.height + 2.)
}

// Align the centers of simple chains before applying the saved manual positions.
pub(super) fn align_columns(layout: &mut Layout) {
    let mut edges: Vec<_> = layout.edges.iter().collect();
    edges.sort_by(|a, b| layout.nodes[&a.from].y.total_cmp(&layout.nodes[&b.from].y));
    for edge in edges {
        let from = bounds(&layout.nodes[&edge.from]);
        let to = bounds(&layout.nodes[&edge.to]);
        let dx = from.center().x - to.center().x;
        if from.bottom() > to.top() || dx.abs() > from.size.width.min(to.size.width) * 0.5 {
            continue;
        }
        let aligned = Bounds::centered_at(point(from.center().x, to.center().y), to.size);
        let clearance = aligned.dilate(MARGIN);
        if !layout
            .nodes
            .values()
            .any(|n| n.id != edge.to && bounds(n).intersects(&clearance))
            && let Some(node) = layout.nodes.get_mut(&edge.to)
        {
            node.x = aligned.left();
        }
    }
}

fn port(rect: Bounds<f32>, side: Side) -> Port {
    let p = match side {
        Side::Top => rect.top_center(),
        Side::Bottom => rect.bottom_center(),
        Side::Left => rect.left_center(),
        Side::Right => rect.right_center(),
    };
    Port::new([p.x, p.y], side)
}

fn connector(from: Bounds<f32>, to: Bounds<f32>, obstacles: &[Bounds<f32>]) -> Connector {
    let source = from.center();
    let target = to.center();
    let (start, end) = if from == to {
        (Side::Right, Side::Top)
    } else if to.top() >= from.bottom() {
        // A branch skipping a step in the same column gets its own side entry.
        let lane = Bounds::from_corners(
            point(source.x.min(target.x), from.bottom()),
            point(source.x.max(target.x), to.top()),
        );
        if (source.x - target.x).abs() < MARGIN && obstacles.iter().any(|b| b.intersects(&lane)) {
            (Side::Left, Side::Left)
        } else {
            (Side::Bottom, Side::Top)
        }
    } else if to.bottom() <= from.top() {
        // Return along the outside of the branch, clear of the downward path.
        let side = if source.x < target.x {
            Side::Left
        } else {
            Side::Right
        };
        (side, side)
    } else if source.x < target.x {
        (Side::Right, Side::Left)
    } else {
        (Side::Left, Side::Right)
    };
    Connector::new(port(from, start), port(to, end))
}

// Put a simple fork halfway across the free space between rows. Retain obstacle detours.
fn center_elbow(points: &mut [(f32, f32)], obstacles: &[Bounds<f32>], wide_fork: bool) {
    let [start, a, b, end] = points else { return };
    if (start.0 - a.0).abs() > GRID_EPSILON
        || (b.0 - end.0).abs() > GRID_EPSILON
        || end.1 <= start.1
    {
        return;
    }
    let mid = if wide_fork {
        start.1 + MARGIN
    } else {
        (start.1 + end.1) * 0.5
    };
    let sweep = Bounds::from_corners(
        point(a.0.min(b.0), a.1.min(mid)),
        point(a.0.max(b.0), a.1.max(mid)),
    );
    if !obstacles.iter().any(|r| r.intersects(&sweep.dilate(10.))) {
        a.1 = mid;
        b.1 = mid;
    }
}

fn label_bounds(
    points: &[(f32, f32)],
    dimensions: Size<f32>,
    occupied: &[Bounds<f32>],
    wide_fork: bool,
) -> Option<Bounds<f32>> {
    // On a shared branch bar, keep each condition directly above its own destination.
    if wide_fork
        && let [.., before, end] = points
        && before.1 < end.1
    {
        let center_y = end.1 - dimensions.height * 0.5 - MARGIN;
        let rect = Bounds::centered_at(point(end.0, center_y), dimensions);
        if !occupied.iter().any(|r| r.intersects(&rect.dilate(4.))) {
            return Some(rect);
        }
    }
    points
        .windows(2)
        .flat_map(|segment| {
            let ((x, y), (u, v)) = (segment[0], segment[1]);
            let horizontal = (y - v).abs() <= GRID_EPSILON;
            let room = if horizontal {
                (u - x).abs() - dimensions.width
            } else {
                (v - y).abs() - dimensions.height
            };
            [0.5, 0.25, 0.75].into_iter().map(move |fraction| {
                let center = point(x + (u - x) * fraction, y + (v - y) * fraction);
                let rect = Bounds::centered_at(center, dimensions);
                let clear = !occupied.iter().any(|r| r.intersects(&rect.dilate(4.)));
                let fits_bar = horizontal && room > 2. * MARGIN;
                ((clear, fits_bar, room as i32, fraction == 0.5), rect)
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
    let mut outlets = HashMap::new();
    let connectors: Vec<_> = layout
        .edges
        .iter()
        .map(|edge| {
            let wire = connector(
                bounds(&layout.nodes[&edge.from]),
                bounds(&layout.nodes[&edge.to]),
                &nodes,
            );
            if wire.from.side == Side::Bottom {
                let (count, long_label) = outlets.entry(edge.from.clone()).or_insert((0, false));
                *count += 1;
                if let Some(label) = &edge.label {
                    let span = (wire.to.at.x - wire.from.at.x).abs();
                    *long_label |= label_size(label).width + 2. * MARGIN > span;
                }
            }
            wire
        })
        .collect();
    let mut router = Router::new(Options {
        margin: MARGIN,
        ..Default::default()
    })
    .with_obstacles(
        nodes
            .iter()
            .map(|b| Rect::from_corners([b.left(), b.top()], [b.right(), b.bottom()])),
    );
    let mut occupied = nodes.clone();
    let routes = router.route_all(&connectors);
    for ((edge, route), connector) in layout.edges.iter_mut().zip(routes).zip(connectors) {
        let wide_fork = connector.from.side == Side::Bottom
            && matches!(outlets[&edge.from], (3.., _) | (2, true));
        edge.points = route.points.into_iter().map(|p| (p.x, p.y)).collect();
        center_elbow(&mut edge.points, &nodes, wide_fork);
        for &(x, y) in &edge.points {
            frame = frame.union(&Bounds::new(point(x, y), Size::default()));
        }
        edge.label_anchor = None;
        if let Some(label) = &edge.label
            && let Some(rect) = label_bounds(&edge.points, label_size(label), &occupied, wide_fork)
        {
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

    #[test]
    fn reroutes_moved_nodes_and_keeps_branch_labels_separate() {
        let graph = parse_mermaid_strict(
            "flowchart TD
             A([Start]) --> B{Result?}
             B -->|Pass| C[Accept]
             B -->|Fail| D[Reject]
             B -->|Review| E[Check]
             E -->|Retry| B",
        )
        .unwrap()
        .graph;
        let mut layout = compute_layout(&graph, &Theme::modern(), &LayoutConfig::default());
        align_columns(&mut layout);
        route(&mut layout);
        let first = layout.edges.iter().find(|e| e.from == "A").unwrap();
        assert_eq!(first.points.len(), 2);
        let decision = layout.nodes.get_mut("B").unwrap();
        decision.x += 28.;
        decision.y += 4.;
        let frame = route(&mut layout);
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
            if edge.from == "B" {
                let (x, y) = edge.label_anchor.unwrap();
                let rect =
                    Bounds::centered_at(point(x, y), label_size(edge.label.as_ref().unwrap()));
                assert!(labels.iter().all(|prev| !rect.intersects(prev)));
                assert!(frame.contains(&rect.origin) && frame.contains(&rect.bottom_right()));
                labels.push(rect);
            }
        }
        assert_eq!(labels.len(), 3);
    }

    #[test]
    fn long_condition_leaves_the_arrowhead_clear() {
        let graph = parse_mermaid_strict(
            "flowchart TD\nA{Valid?} -->|Yes| B[OK]\nA -->|Invalid credentials| C[Retry]",
        )
        .unwrap()
        .graph;
        let mut layout = compute_layout(
            &graph,
            &Theme::modern(),
            &LayoutConfig {
                rank_spacing: 62.,
                ..Default::default()
            },
        );
        route(&mut layout);
        for edge in &layout.edges {
            let (_, y) = edge.label_anchor.unwrap();
            let bottom = y + label_size(edge.label.as_ref().unwrap()).height * 0.5;
            assert!(layout.nodes[&edge.to].y - bottom >= MARGIN - GRID_EPSILON);
        }
    }

    #[test]
    fn short_vertical_gaps_and_bypasses_use_different_ports() {
        let a = Bounds::new(point(0., 0.), size(80., 30.));
        let b = Bounds::new(point(0., 58.), a.size);
        let c = Bounds::new(point(0., 128.), a.size);
        let boxes = [a, b, c];
        let direct = connector(a, b, &boxes);
        assert_eq!(
            (direct.from.side, direct.to.side),
            (Side::Bottom, Side::Top)
        );
        let bypass = connector(a, c, &boxes);
        assert_eq!((bypass.from.side, bypass.to.side), (Side::Left, Side::Left));
        let retry = connector(c, a, &boxes);
        assert_eq!((retry.from.side, retry.to.side), (Side::Right, Side::Right));
    }
}
