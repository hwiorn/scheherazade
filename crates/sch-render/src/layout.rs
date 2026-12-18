//! Deterministic packed layout for large graphs: clusters are shelf-packed as padded squares and
//! each cluster's nodes follow a golden-angle spiral, so no force simulation runs.
//!
//! Ported from Graphify `exporters/html_large.py:54-130` (`_large_layout`).

use crate::{LARGE_GRAPH_NODES, RenderEdge, RenderNode};
use std::collections::{BTreeMap, HashSet};

/// World-unit distance scale (`html_large.py:54`).
const NODE_SPACING: f64 = 10.0;
/// Gap between packed cluster squares (`html_large.py:55`).
const CLUSTER_PAD: f64 = 2.0 * NODE_SPACING;
/// Shelf width relative to the square root of the total area (`html_large.py:56`).
const ROW_WIDTH_FACTOR: f64 = 1.15;
/// A shelf is never narrower than this many node spacings (`html_large.py:99`).
const MIN_ROW_SPACINGS: f64 = 40.0;
/// Spiral radius per `sqrt(index + 0.5)` (`html_large.py:122`).
const SPIRAL_RADIUS_FACTOR: f64 = 0.72;
/// `pi * (3 - sqrt(5))`, the golden angle (`html_large.py:123`).
const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;

/// The most nodes the dashboard will draw (Graphify `MAX_NODES_FOR_VIZ`, `html.py:14`).
pub const MAX_RENDER_NODES: usize = 5_000;
/// The most edges the dashboard will draw.
pub const MAX_RENDER_EDGES: usize = 25_000;

/// Cluster of a file path: `crates/<name>` style two-segment roots, else the first segment.
/// Must match `clusterOf` in `dashboard.js`.
pub fn cluster_of(file_path: &str) -> String {
    let parts: Vec<&str> = file_path.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        [] => "root".to_string(),
        [a, b, ..] if matches!(*a, "crates" | "packages" | "src") => format!("{a}/{b}"),
        [first, ..] => (*first).to_string(),
    }
}

/// One `(x, y)` per node, index-aligned with `nodes`. Hubs sit at the middle of their cluster.
pub fn packed_layout(nodes: &[RenderNode]) -> Vec<(f64, f64)> {
    let mut members: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, n) in nodes.iter().enumerate() {
        members.entry(cluster_of(&n.file_path)).or_default().push(i);
    }
    for list in members.values_mut() {
        list.sort_by(|&a, &b| {
            nodes[b]
                .degree
                .cmp(&nodes[a].degree)
                .then(nodes[a].id.cmp(&nodes[b].id))
        });
    }
    let mut order: Vec<(String, Vec<usize>)> = members.into_iter().collect();
    order.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));

    let sides: Vec<f64> = order
        .iter()
        .map(|(_, list)| 2.0 * NODE_SPACING * (list.len().max(1) as f64).sqrt() + CLUSTER_PAD)
        .collect();
    let total_area: f64 = sides.iter().map(|s| s * s).sum();
    let row_width = (MIN_ROW_SPACINGS * NODE_SPACING).max(total_area.sqrt() * ROW_WIDTH_FACTOR);

    let mut pos = vec![(0.0, 0.0); nodes.len()];
    let (mut x, mut y, mut row_height) = (0.0f64, 0.0f64, 0.0f64);
    for ((_, list), &side) in order.iter().zip(&sides) {
        if x > 0.0 && x + side > row_width {
            x = 0.0;
            y += row_height + CLUSTER_PAD;
            row_height = 0.0;
        }
        let (cx, cy) = (x + side / 2.0, y + side / 2.0);
        x += side + CLUSTER_PAD;
        row_height = row_height.max(side);
        for (rank, &i) in list.iter().enumerate() {
            pos[i] = if list.len() == 1 {
                (cx, cy)
            } else {
                let radius = NODE_SPACING * SPIRAL_RADIUS_FACTOR * (rank as f64 + 0.5).sqrt();
                let angle = rank as f64 * GOLDEN_ANGLE;
                (cx + radius * angle.cos(), cy + radius * angle.sin())
            };
        }
    }
    pos
}

/// Fill `x`/`y` with the packed layout when the graph is large enough that the page should not run
/// its force simulation. Smaller graphs are left for the page to lay out.
pub fn apply_layout_for_scale(nodes: &mut [RenderNode]) {
    if nodes.len() <= LARGE_GRAPH_NODES {
        return;
    }
    let pos = packed_layout(nodes);
    for (n, (x, y)) in nodes.iter_mut().zip(pos) {
        n.x = Some(x);
        n.y = Some(y);
    }
}

/// Keep at most [`MAX_RENDER_NODES`] nodes (highest degree first) and only the edges between kept
/// nodes, at most [`MAX_RENDER_EDGES`] of them.
pub fn select_for_render(
    mut nodes: Vec<RenderNode>,
    edges: Vec<RenderEdge>,
) -> (Vec<RenderNode>, Vec<RenderEdge>) {
    if nodes.len() > MAX_RENDER_NODES {
        nodes.sort_by(|a, b| b.degree.cmp(&a.degree).then(a.id.cmp(&b.id)));
        nodes.truncate(MAX_RENDER_NODES);
    }
    let kept: HashSet<i64> = nodes.iter().map(|n| n.id).collect();
    let edges = edges
        .into_iter()
        .filter(|e| kept.contains(&e.src) && kept.contains(&e.dst))
        .take(MAX_RENDER_EDGES)
        .collect();
    (nodes, edges)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: i64, file: &str, degree: usize) -> RenderNode {
        RenderNode {
            id,
            label: format!("n{id}"),
            file_path: file.into(),
            line: 1,
            degree,
            ..Default::default()
        }
    }

    fn edge(src: i64, dst: i64) -> RenderEdge {
        RenderEdge {
            src,
            dst,
            kind: "calls".into(),
            provenance: "EXTRACTED".into(),
            confidence: 1.0,
        }
    }

    #[test]
    fn cluster_of_groups_workspace_members_and_top_level_directories() {
        for (path, want) in [
            ("", "root"),
            ("///", "root"),
            ("main.rs", "main.rs"),
            ("docs/a/b.md", "docs"),
            ("crates/sch-core/src/lib.rs", "crates/sch-core"),
            ("packages/ui/x.ts", "packages/ui"),
            ("src/lib.rs", "src/lib.rs"),
            ("/crates/x", "crates/x"),
        ] {
            assert_eq!(cluster_of(path), want, "{path}");
        }
    }

    #[test]
    fn a_single_cluster_follows_the_golden_angle_spiral_around_its_square() {
        // Reference formula, html_large.py:114-129, one cluster of 5: side = 2*10*sqrt(5) + 20.
        let nodes: Vec<RenderNode> = (0..5)
            .map(|i| node(i, "crates/a/x.rs", 10 - i as usize))
            .collect();
        let side = 2.0 * 10.0 * 5f64.sqrt() + 20.0;
        let (cx, cy) = (side / 2.0, side / 2.0);
        for (i, (x, y)) in packed_layout(&nodes).into_iter().enumerate() {
            let r = 10.0 * 0.72 * (i as f64 + 0.5).sqrt();
            let a = i as f64 * 2.399963229728653;
            assert!((x - (cx + r * a.cos())).abs() < 1e-9, "x of node {i}");
            assert!((y - (cy + r * a.sin())).abs() < 1e-9, "y of node {i}");
        }
    }

    #[test]
    fn a_lone_node_sits_at_the_centre_of_its_square() {
        let pos = packed_layout(&[node(1, "crates/a/x.rs", 0)]);
        let side = 2.0 * 10.0 + 20.0;
        assert_eq!(pos, vec![(side / 2.0, side / 2.0)]);
    }

    #[test]
    fn higher_degree_nodes_take_inner_spiral_slots() {
        let nodes = vec![
            node(1, "crates/a/x.rs", 1),
            node(2, "crates/a/x.rs", 9),
            node(3, "crates/a/x.rs", 5),
        ];
        let pos = packed_layout(&nodes);
        let side = 2.0 * 10.0 * 3f64.sqrt() + 20.0;
        let dist = |p: (f64, f64)| ((p.0 - side / 2.0).powi(2) + (p.1 - side / 2.0).powi(2)).sqrt();
        assert!(dist(pos[1]) < dist(pos[2]) && dist(pos[2]) < dist(pos[0]));
    }

    #[test]
    fn clusters_are_shelf_packed_without_overlapping() {
        let mut nodes = Vec::new();
        for (c, size) in [30usize, 12, 12, 7, 3, 1, 1].iter().enumerate() {
            for i in 0..*size {
                nodes.push(node((c * 100 + i) as i64, &format!("crates/c{c}/x.rs"), i));
            }
        }
        let pos = packed_layout(&nodes);
        let mut boxes: BTreeMap<String, [f64; 4]> = BTreeMap::new();
        for (n, p) in nodes.iter().zip(&pos) {
            let b = boxes.entry(cluster_of(&n.file_path)).or_insert([
                f64::MAX,
                f64::MAX,
                f64::MIN,
                f64::MIN,
            ]);
            *b = [b[0].min(p.0), b[1].min(p.1), b[2].max(p.0), b[3].max(p.1)];
        }
        let list: Vec<_> = boxes.values().collect();
        for i in 0..list.len() {
            for j in i + 1..list.len() {
                let (a, b) = (list[i], list[j]);
                let apart = a[2] < b[0] || b[2] < a[0] || a[3] < b[1] || b[3] < a[1];
                assert!(apart, "clusters {i} and {j} overlap: {a:?} {b:?}");
            }
        }
    }

    #[test]
    fn layout_is_deterministic_and_independent_of_input_order() {
        let nodes: Vec<RenderNode> = (0..200)
            .map(|i| node(i, &format!("crates/c{}/x.rs", i % 7), (i % 5) as usize))
            .collect();
        let mut shuffled = nodes.clone();
        shuffled.reverse();
        let by_id = |ns: &[RenderNode]| -> BTreeMap<i64, (f64, f64)> {
            ns.iter().map(|n| n.id).zip(packed_layout(ns)).collect()
        };
        assert_eq!(packed_layout(&nodes), packed_layout(&nodes));
        assert_eq!(by_id(&nodes), by_id(&shuffled));
    }

    #[test]
    fn only_graphs_above_the_large_threshold_get_positions() {
        let mut small: Vec<RenderNode> = (0..LARGE_GRAPH_NODES as i64)
            .map(|i| node(i, "crates/a/x.rs", 0))
            .collect();
        apply_layout_for_scale(&mut small);
        assert!(small.iter().all(|n| n.x.is_none() && n.y.is_none()));
        let mut large: Vec<RenderNode> = (0..LARGE_GRAPH_NODES as i64 + 1)
            .map(|i| node(i, "crates/a/x.rs", 0))
            .collect();
        apply_layout_for_scale(&mut large);
        assert!(large.iter().all(|n| n.x.is_some() && n.y.is_some()));
    }

    #[test]
    fn select_for_render_drops_the_idlest_nodes_and_any_edge_touching_them() {
        // degree = id % 7, so with 3 surplus nodes the three highest-id degree-0 nodes go:
        // 4998, 4991 and 4984.
        let nodes: Vec<RenderNode> = (0..MAX_RENDER_NODES as i64 + 3)
            .map(|i| node(i, "crates/a/x.rs", (i % 7) as usize))
            .collect();
        let edges = vec![edge(6, 13), edge(4998, 6), edge(0, 1), edge(5, 4984)];
        let (kept, edges) = select_for_render(nodes, edges);
        assert_eq!(kept.len(), MAX_RENDER_NODES);
        let ids: HashSet<i64> = kept.iter().map(|n| n.id).collect();
        assert!([4998, 4991, 4984].iter().all(|id| !ids.contains(id)));
        assert_eq!(
            edges.iter().map(|e| (e.src, e.dst)).collect::<Vec<_>>(),
            vec![(6, 13), (0, 1)]
        );
    }

    #[test]
    fn select_for_render_leaves_small_graphs_in_order() {
        let nodes = vec![node(3, "a", 0), node(1, "a", 9)];
        let (kept, edges) = select_for_render(nodes, vec![edge(1, 3), edge(1, 7)]);
        assert_eq!(kept.iter().map(|n| n.id).collect::<Vec<_>>(), vec![3, 1]);
        assert_eq!(edges.len(), 1);
    }
}
