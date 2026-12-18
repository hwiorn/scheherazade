pub mod routes;

use anyhow::Result;
use sch_core::{EdgeKind, EdgeRecord, SymbolRecord};
use sch_store::Store;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNodeSummary {
    pub id: i64,
    pub name: String,
    pub fqname: String,
    pub file_path: String,
    pub start_line: u32,
    pub degree: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PathResult {
    pub found: bool,
    pub nodes: Vec<GraphNodeSummary>,
    pub weakest_confidence: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactReport {
    pub root: GraphNodeSummary,
    pub total_affected_symbols: usize,
    pub total_affected_files: usize,
    pub truncated: bool,
    pub affected_symbols: Vec<GraphNodeSummary>,
    pub affected_files: Vec<String>,
    pub cycles: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subgraph {
    pub nodes: Vec<GraphNodeSummary>,
    pub edges: Vec<EdgeRecord>,
}

pub struct GraphEngine {
    symbols: HashMap<i64, SymbolRecord>,
    outgoing: HashMap<i64, Vec<EdgeRecord>>,
    incoming: HashMap<i64, Vec<EdgeRecord>>,
    file_revs: HashMap<i64, String>,
}

impl GraphEngine {
    pub fn from_parts(all_syms: Vec<SymbolRecord>, all_edges: Vec<EdgeRecord>) -> Self {
        let mut symbols = HashMap::with_capacity(all_syms.len());
        for s in all_syms {
            symbols.insert(s.id, s);
        }
        let mut outgoing: HashMap<i64, Vec<EdgeRecord>> = HashMap::new();
        let mut incoming: HashMap<i64, Vec<EdgeRecord>> = HashMap::new();
        for e in all_edges {
            outgoing.entry(e.src_id).or_default().push(e.clone());
            incoming.entry(e.dst_id).or_default().push(e);
        }
        Self {
            symbols,
            outgoing,
            incoming,
            file_revs: HashMap::new(),
        }
    }

    pub fn from_store(store: &Store) -> Result<Self> {
        let (eng, _) = Self::from_store_with_stale(store)?;
        Ok(eng)
    }

    pub fn from_store_with_stale(store: &Store) -> Result<(Self, bool)> {
        let snap = store.load_graph_snapshot_with_meta()?;
        let stale = snap.is_stale();
        let mut eng = Self::from_parts(snap.symbols, snap.edges);
        eng.file_revs = snap.file_revs;
        Ok((eng, stale))
    }

    /// Returns the file revision captured in the same SQLite snapshot as the symbols.
    pub fn file_rev(&self, file_id: i64) -> Option<&str> {
        self.file_revs.get(&file_id).map(String::as_str)
    }

    /// Resolve symbols with exact `name` or `fqname` match directly from the loaded snapshot.
    pub fn exact_symbols_in_snapshot(&self, symbol: &str) -> Vec<SymbolRecord> {
        let mut hits: Vec<SymbolRecord> = self
            .symbols
            .values()
            .filter(|s| s.name == symbol || s.fqname == symbol)
            .cloned()
            .collect();
        hits.sort_by(|a, b| a.file_path.cmp(&b.file_path).then_with(|| a.id.cmp(&b.id)));
        hits
    }

    /// Resolve all symbols belonging to `rel_path` from the already-loaded snapshot.
    pub fn symbols_in_file(&self, rel_path: &str) -> Vec<SymbolRecord> {
        let mut hits: Vec<SymbolRecord> = self
            .symbols
            .values()
            .filter(|s| s.file_path == rel_path)
            .cloned()
            .collect();
        hits.sort_by_key(|s| s.start_line);
        hits
    }

    /// Search symbols by name, signature, or fqname directly inside the already-loaded snapshot
    /// so symbol IDs are guaranteed to match the graph edges from the same transaction.
    pub fn search_symbols_in_snapshot(&self, query: &str, limit: usize) -> Vec<SymbolRecord> {
        if limit == 0 {
            return Vec::new();
        }
        let q_lower = query.to_lowercase();
        let mut hits: Vec<SymbolRecord> = self
            .symbols
            .values()
            .filter(|s| {
                s.name.to_lowercase().contains(&q_lower)
                    || s.signature.to_lowercase().contains(&q_lower)
                    || s.fqname.to_lowercase().contains(&q_lower)
            })
            .cloned()
            .collect();
        hits.sort_by(|a, b| {
            let a_exact = a.name == query;
            let b_exact = b.name == query;
            b_exact
                .cmp(&a_exact)
                .then_with(|| {
                    b.deprioritize_weight
                        .partial_cmp(&a.deprioritize_weight)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        hits.truncate(limit);
        hits
    }

    fn degree(&self, id: i64) -> usize {
        self.outgoing.get(&id).map_or(0, Vec::len) + self.incoming.get(&id).map_or(0, Vec::len)
    }

    fn summarize(&self, id: i64) -> Option<GraphNodeSummary> {
        let s = self.symbols.get(&id)?;
        Some(GraphNodeSummary {
            id: s.id,
            name: s.name.clone(),
            fqname: s.fqname.clone(),
            file_path: s.file_path.clone(),
            start_line: s.start_line,
            degree: self.degree(id),
        })
    }

    pub fn callers(&self, target_id: i64, max_depth: usize) -> Vec<GraphNodeSummary> {
        self.bfs_neighbors(target_id, max_depth, false)
    }

    /// Route symbols bound to a handler by a `Route` edge: the URL patterns and methods that
    /// reach it. Depth one only; routes never chain.
    pub fn routes_to(&self, handler_id: i64) -> Vec<GraphNodeSummary> {
        self.incoming
            .get(&handler_id)
            .into_iter()
            .flatten()
            .filter(|e| e.kind == EdgeKind::Route)
            .filter_map(|e| self.summarize(e.src_id))
            .collect()
    }

    pub fn callees(&self, source_id: i64, max_depth: usize) -> Vec<GraphNodeSummary> {
        self.bfs_neighbors(source_id, max_depth, true)
    }

    fn bfs_neighbors(
        &self,
        start_id: i64,
        max_depth: usize,
        forward: bool,
    ) -> Vec<GraphNodeSummary> {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(start_id);
        queue.push_back((start_id, 0usize));
        let mut results = Vec::new();

        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }
            let adj = if forward {
                self.outgoing.get(&cur)
            } else {
                self.incoming.get(&cur)
            };
            if let Some(edges) = adj {
                for e in edges {
                    let next = if forward { e.dst_id } else { e.src_id };
                    if visited.insert(next) {
                        if let Some(sum) = self.summarize(next) {
                            results.push(sum);
                        }
                        queue.push_back((next, depth + 1));
                    }
                }
            }
        }
        results
    }

    pub fn shortest_path(&self, src_id: i64, dst_id: i64) -> PathResult {
        if !self.symbols.contains_key(&src_id) || !self.symbols.contains_key(&dst_id) {
            return PathResult {
                found: false,
                nodes: Vec::new(),
                weakest_confidence: 0.0,
            };
        }
        if src_id == dst_id {
            return PathResult {
                found: true,
                nodes: self.summarize(src_id).into_iter().collect(),
                weakest_confidence: 1.0,
            };
        }
        let mut visited = HashSet::new();
        let mut parent: HashMap<i64, (i64, f64)> = HashMap::new();
        let mut queue = VecDeque::new();
        visited.insert(src_id);
        queue.push_back(src_id);

        while let Some(cur) = queue.pop_front() {
            if let Some(edges) = self.outgoing.get(&cur) {
                for e in edges {
                    if visited.insert(e.dst_id) {
                        parent.insert(e.dst_id, (cur, e.confidence));
                        if e.dst_id == dst_id {
                            let mut chain = vec![dst_id];
                            let mut weakest = 1.0f64;
                            let mut node = dst_id;
                            while let Some(&(p, conf)) = parent.get(&node) {
                                weakest = weakest.min(conf);
                                chain.push(p);
                                node = p;
                                if node == src_id {
                                    break;
                                }
                            }
                            chain.reverse();
                            let nodes = chain
                                .into_iter()
                                .filter_map(|id| self.summarize(id))
                                .collect();
                            return PathResult {
                                found: true,
                                nodes,
                                weakest_confidence: weakest,
                            };
                        }
                        queue.push_back(e.dst_id);
                    }
                }
            }
        }

        PathResult {
            found: false,
            nodes: Vec::new(),
            weakest_confidence: 0.0,
        }
    }

    pub fn god_nodes(&self, limit: usize) -> Vec<GraphNodeSummary> {
        let mut list: Vec<GraphNodeSummary> = self
            .symbols
            .keys()
            .filter_map(|&id| self.summarize(id))
            .collect();
        list.sort_by(|a, b| {
            b.degree
                .cmp(&a.degree)
                .then_with(|| a.fqname.cmp(&b.fqname))
        });
        list.truncate(limit);
        list
    }

    /// Tarjan Strongly Connected Components for cycle detection.
    pub fn detect_cycles(&self) -> Vec<Vec<String>> {
        let mut index = 0usize;
        let mut indices: HashMap<i64, usize> = HashMap::new();
        let mut lowlink: HashMap<i64, usize> = HashMap::new();
        let mut stack = Vec::new();
        let mut on_stack = HashSet::new();
        let mut sccs = Vec::new();

        #[allow(clippy::too_many_arguments)]
        fn strongconnect(
            v: i64,
            engine: &GraphEngine,
            index: &mut usize,
            indices: &mut HashMap<i64, usize>,
            lowlink: &mut HashMap<i64, usize>,
            stack: &mut Vec<i64>,
            on_stack: &mut HashSet<i64>,
            sccs: &mut Vec<Vec<i64>>,
        ) {
            indices.insert(v, *index);
            lowlink.insert(v, *index);
            *index += 1;
            stack.push(v);
            on_stack.insert(v);

            if let Some(edges) = engine.outgoing.get(&v) {
                for e in edges {
                    let w = e.dst_id;
                    if !indices.contains_key(&w) {
                        strongconnect(w, engine, index, indices, lowlink, stack, on_stack, sccs);
                        let lw = lowlink[&w];
                        let lv = lowlink[&v];
                        lowlink.insert(v, lv.min(lw));
                    } else if on_stack.contains(&w) {
                        let iw = indices[&w];
                        let lv = lowlink[&v];
                        lowlink.insert(v, lv.min(iw));
                    }
                }
            }

            if lowlink[&v] == indices[&v] {
                let mut comp = Vec::new();
                while let Some(w) = stack.pop() {
                    on_stack.remove(&w);
                    comp.push(w);
                    if w == v {
                        break;
                    }
                }
                if comp.len() > 1 {
                    sccs.push(comp);
                }
            }
        }

        let mut keys: Vec<i64> = self.symbols.keys().copied().collect();
        keys.sort_unstable();
        for v in keys {
            if !indices.contains_key(&v) {
                strongconnect(
                    v,
                    self,
                    &mut index,
                    &mut indices,
                    &mut lowlink,
                    &mut stack,
                    &mut on_stack,
                    &mut sccs,
                );
            }
        }

        sccs.into_iter()
            .map(|comp| {
                comp.into_iter()
                    .filter_map(|id| self.symbols.get(&id).map(|s| s.fqname.clone()))
                    .collect()
            })
            .collect()
    }

    pub fn analyze_impact(&self, root_id: i64, max_depth: usize) -> Option<ImpactReport> {
        self.analyze_impact_capped(root_id, max_depth, 50)
    }

    pub fn analyze_impact_capped(
        &self,
        root_id: i64,
        max_depth: usize,
        limit: usize,
    ) -> Option<ImpactReport> {
        let root = self.summarize(root_id)?;
        let all_affected = self.callers(root_id, max_depth);
        let total_affected_symbols = all_affected.len();

        let mut relevant_fqnames: HashSet<String> =
            HashSet::with_capacity(total_affected_symbols + 1);
        relevant_fqnames.insert(root.fqname.clone());
        let mut files: Vec<String> = all_affected
            .iter()
            .map(|s| {
                relevant_fqnames.insert(s.fqname.clone());
                s.file_path.clone()
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        files.sort();
        let total_affected_files = files.len();

        let cap = limit.max(1);
        let mut affected_symbols = all_affected;
        affected_symbols.sort_by(|a, b| {
            b.degree
                .cmp(&a.degree)
                .then_with(|| a.fqname.cmp(&b.fqname))
        });
        let truncated = total_affected_symbols > cap || total_affected_files > cap;
        affected_symbols.truncate(cap);
        files.truncate(cap);

        // Only return cycles that actually intersect the impacted blast radius (capped at 10)
        let cycles: Vec<Vec<String>> = self
            .detect_cycles()
            .into_iter()
            .filter(|cyc| cyc.iter().any(|fq| relevant_fqnames.contains(fq)))
            .take(10)
            .collect();

        Some(ImpactReport {
            root,
            total_affected_symbols,
            total_affected_files,
            truncated,
            affected_symbols,
            affected_files: files,
            cycles,
        })
    }

    /// Label-propagation community clustering (Leiden-style lightweight deterministic partitioning).
    pub fn detect_communities(&self) -> Vec<(i64, i64, f64)> {
        let mut labels: HashMap<i64, i64> = self.symbols.keys().map(|&id| (id, id)).collect();
        let mut ids: Vec<i64> = self.symbols.keys().copied().collect();
        ids.sort_unstable();

        for _ in 0..8 {
            let mut changed = false;
            for &id in &ids {
                let mut counts: HashMap<i64, usize> = HashMap::new();
                if let Some(edges) = self.outgoing.get(&id) {
                    for e in edges {
                        if let Some(&lbl) = labels.get(&e.dst_id) {
                            *counts.entry(lbl).or_default() += 1;
                        }
                    }
                }
                if let Some(edges) = self.incoming.get(&id) {
                    for e in edges {
                        if let Some(&lbl) = labels.get(&e.src_id) {
                            *counts.entry(lbl).or_default() += 1;
                        }
                    }
                }
                if let Some((&best_lbl, _)) = counts
                    .iter()
                    .max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0)))
                    && labels[&id] != best_lbl
                {
                    labels.insert(id, best_lbl);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        let max_deg = self
            .symbols
            .keys()
            .map(|&id| self.degree(id))
            .max()
            .unwrap_or(1)
            .max(1) as f64;
        ids.into_iter()
            .map(|id| (id, labels[&id], self.degree(id) as f64 / max_deg))
            .collect()
    }

    pub fn subgraph(
        &self,
        root_id: i64,
        depth: usize,
        edge_kinds: Option<&[EdgeKind]>,
    ) -> Subgraph {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(root_id);
        queue.push_back((root_id, 0usize));
        let mut edges = Vec::new();

        while let Some((cur, d)) = queue.pop_front() {
            if d >= depth {
                continue;
            }
            for adj in [self.outgoing.get(&cur), self.incoming.get(&cur)]
                .into_iter()
                .flatten()
            {
                for e in adj {
                    if let Some(kinds) = edge_kinds
                        && !kinds.contains(&e.kind)
                    {
                        continue;
                    }
                    edges.push(e.clone());
                    let next = if e.src_id == cur { e.dst_id } else { e.src_id };
                    if visited.insert(next) {
                        queue.push_back((next, d + 1));
                    }
                }
            }
        }

        let nodes = visited
            .into_iter()
            .filter_map(|id| self.summarize(id))
            .collect();
        Subgraph { nodes, edges }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::{EdgeProvenance, FileKind, FileStat};

    #[test]
    fn route_edges_surface_in_callers_and_routes_to_but_calls_do_not() {
        let sym = |id: i64, name: &str, kind: &str| SymbolRecord {
            id,
            file_id: 1,
            file_path: "app.py".into(),
            name: name.into(),
            fqname: format!("app.py::{name}"),
            kind: kind.into(),
            signature: name.into(),
            start_line: id as u32,
            end_line: id as u32,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        };
        let edge = |src, dst, kind| EdgeRecord {
            src_id: src,
            dst_id: dst,
            kind,
            provenance: EdgeProvenance::Extracted,
            confidence: 1.0,
        };
        let eng = GraphEngine::from_parts(
            vec![
                sym(1, "GET /users", "route"),
                sym(2, "list_users", "function"),
                sym(3, "main", "function"),
            ],
            vec![edge(1, 2, EdgeKind::Route), edge(3, 2, EdgeKind::Calls)],
        );
        let routes: Vec<String> = eng.routes_to(2).into_iter().map(|n| n.name).collect();
        assert_eq!(routes, vec!["GET /users"]);
        let mut callers: Vec<String> = eng.callers(2, 1).into_iter().map(|n| n.name).collect();
        callers.sort();
        assert_eq!(callers, vec!["GET /users", "main"]);
        assert!(eng.routes_to(1).is_empty());
    }

    #[test]
    fn graph_engine_computes_shortest_path_impact_and_tarjan_cycles() {
        let mut store = Store::open_in_memory().unwrap();
        let stat = FileStat {
            size: 100,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        };
        let fid = store
            .upsert_file("src/a.rs", FileKind::Code, "rust", &stat, "h", "r")
            .unwrap();
        let mk = |name: &str| SymbolRecord {
            id: 0,
            file_id: fid,
            file_path: "src/a.rs".into(),
            name: name.into(),
            fqname: format!("src/a.rs::{name}"),
            kind: "function".into(),
            signature: format!("fn {name}()"),
            start_line: 1,
            end_line: 2,
            byte_start: 0,
            byte_end: 10,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        };
        let ids = store
            .replace_file_symbols(fid, "src/a.rs", &[mk("a"), mk("b"), mk("c")])
            .unwrap();
        store
            .upsert_edge(&EdgeRecord {
                src_id: ids[0],
                dst_id: ids[1],
                kind: EdgeKind::Calls,
                provenance: EdgeProvenance::Extracted,
                confidence: 1.0,
            })
            .unwrap();
        store
            .upsert_edge(&EdgeRecord {
                src_id: ids[1],
                dst_id: ids[2],
                kind: EdgeKind::Calls,
                provenance: EdgeProvenance::Inferred,
                confidence: 0.7,
            })
            .unwrap();
        store
            .upsert_edge(&EdgeRecord {
                src_id: ids[2],
                dst_id: ids[0],
                kind: EdgeKind::Calls,
                provenance: EdgeProvenance::Extracted,
                confidence: 1.0,
            })
            .unwrap();

        let eng = GraphEngine::from_store(&store).unwrap();
        let path = eng.shortest_path(ids[0], ids[2]);
        assert!(path.found);
        assert_eq!(path.nodes.len(), 3);
        assert!((path.weakest_confidence - 0.7).abs() < 1e-6);

        let cycles = eng.detect_cycles();
        assert_eq!(cycles.len(), 1);
        assert_eq!(cycles[0].len(), 3);

        let comms = eng.detect_communities();
        assert_eq!(comms.len(), 3);
    }

    #[test]
    fn analyze_impact_caps_results_and_filters_unrelated_cycles() {
        let make = |id: i64, name: &str| SymbolRecord {
            id,
            file_id: id,
            file_path: format!("src/f{id}.rs"),
            name: name.into(),
            fqname: format!("src/f{id}.rs::{name}"),
            kind: "function".into(),
            signature: format!("fn {name}()"),
            start_line: 1,
            end_line: 2,
            byte_start: 0,
            byte_end: 10,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        };
        // Root (1) called by 2, 3, 4; unrelated cycle between 10 and 11
        let syms = vec![
            make(1, "root"),
            make(2, "c1"),
            make(3, "c2"),
            make(4, "c3"),
            make(10, "cyc_a"),
            make(11, "cyc_b"),
        ];
        let edge = |src_id, dst_id| EdgeRecord {
            src_id,
            dst_id,
            kind: EdgeKind::Calls,
            provenance: EdgeProvenance::Extracted,
            confidence: 1.0,
        };
        let edges = vec![
            edge(2, 1),
            edge(3, 1),
            edge(4, 1),
            edge(10, 11),
            edge(11, 10),
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let rep = eng.analyze_impact_capped(1, 3, 2).unwrap();
        assert_eq!(rep.total_affected_symbols, 3);
        assert_eq!(rep.total_affected_files, 3);
        assert!(rep.truncated);
        assert_eq!(rep.affected_symbols.len(), 2);
        assert_eq!(rep.affected_files.len(), 2);
        assert!(
            rep.cycles.is_empty(),
            "unrelated cycle (10<->11) must not pollute root(1) impact report"
        );
    }
}
