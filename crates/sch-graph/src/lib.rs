pub mod crossrepo;
mod name_match;
pub mod resolve;
pub mod routes;
mod store_search;
pub use store_search::{SymbolSearch, search_symbols_in_store, suggest_symbol_in_store};
pub mod xlang;
pub mod xlink;

use anyhow::Result;
use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, SymbolRecord};
use sch_store::Store;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

/// How a call or reference edge was established, weakest first so `min` is the weakest link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EdgeConfidence {
    /// Several definitions carry the callee name; the edge points at one of the candidates.
    Ambiguous,
    /// Resolved by name across files without a qualifier that pins the target.
    Inferred,
    /// Resolved inside one file or through an explicit module qualifier, or confirmed by the LSP.
    Extracted,
}

impl EdgeConfidence {
    /// Compact suffix for a rendered symbol: nothing for extracted, `~` inferred, `?` ambiguous.
    pub fn marker(self) -> &'static str {
        match self {
            Self::Extracted => "",
            Self::Inferred => "~",
            Self::Ambiguous => "?",
        }
    }
}

/// Edges at or above this stored confidence were resolved without guessing (same file 0.98,
/// module-qualified and unique 0.96); lower ones are name matches across files.
const EXTRACTED_MIN_CONFIDENCE: f64 = 0.95;

/// Which way `related` walks from the start symbol (Auryn server.py:608).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Nodes that point at the start symbol: callers, importers, implementors.
    In,
    /// Nodes the start symbol points at: callees, imports.
    Out,
    Both,
}

impl Direction {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "in" => Some(Self::In),
            "out" => Some(Self::Out),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

/// Transitive walks stop here whatever the caller asks (Auryn graph_queries.py:47 `MAX_ALLOWED_DEPTH`).
pub const MAX_RELATED_DEPTH: usize = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedNode {
    pub node: GraphNodeSummary,
    pub direction: Direction,
    /// Kind of the edge that first reached this node.
    pub kind: EdgeKind,
    pub depth: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Related {
    pub total: usize,
    pub truncated: bool,
    pub nodes: Vec<RelatedNode>,
}

/// One step of `path_between`: `reversed` marks an edge walked against its direction.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Hop {
    pub from_id: i64,
    pub to_id: i64,
    pub kind: EdgeKind,
    pub reversed: bool,
    pub confidence: EdgeConfidence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNodeSummary {
    pub id: i64,
    pub name: String,
    pub fqname: String,
    pub file_path: String,
    pub start_line: u32,
    pub degree: usize,
    /// Weakest edge on the path that reached this node; `None` for the query root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<EdgeConfidence>,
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

/// Hasher for the engine's symbol-id keys: one multiply instead of SipHash. The keys are
/// database row ids, not attacker-chosen, and the maps are probed hundreds of thousands of
/// times when the graph is loaded.
#[derive(Default, Clone, Copy)]
pub(crate) struct IdHasher(u64);

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0.rotate_left(8) ^ u64::from(*b)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        }
    }

    fn write_i64(&mut self, id: i64) {
        self.0 = (id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

type IdMap<V> = HashMap<i64, V, std::hash::BuildHasherDefault<IdHasher>>;

/// Edges keyed by one endpoint, each key's list allocated once at its final size.
fn group_edges(edges: &[EdgeRecord], key: fn(&EdgeRecord) -> i64) -> IdMap<Vec<EdgeRecord>> {
    let mut degree: IdMap<usize> = IdMap::default();
    for e in edges {
        *degree.entry(key(e)).or_default() += 1;
    }
    let mut grouped: IdMap<Vec<EdgeRecord>> =
        IdMap::with_capacity_and_hasher(degree.len(), Default::default());
    grouped.extend(
        degree
            .into_iter()
            .map(|(id, n)| (id, Vec::with_capacity(n))),
    );
    for e in edges {
        if let Some(list) = grouped.get_mut(&key(e)) {
            list.push(e.clone());
        }
    }
    grouped
}

pub struct GraphEngine {
    symbols: IdMap<SymbolRecord>,
    outgoing: IdMap<Vec<EdgeRecord>>,
    incoming: IdMap<Vec<EdgeRecord>>,
    file_revs: HashMap<i64, String>,
    impact_cycles: OnceLock<Vec<Vec<String>>>,
}

impl GraphEngine {
    pub fn from_parts(all_syms: Vec<SymbolRecord>, all_edges: Vec<EdgeRecord>) -> Self {
        let mut symbols = IdMap::with_capacity_and_hasher(all_syms.len(), Default::default());
        for s in all_syms {
            symbols.insert(s.id, s);
        }
        let outgoing = group_edges(&all_edges, |e| e.src_id);
        let incoming = group_edges(&all_edges, |e| e.dst_id);
        Self {
            symbols,
            outgoing,
            incoming,
            file_revs: HashMap::new(),
            impact_cycles: OnceLock::new(),
        }
    }

    /// Approximate heap retained by both adjacency lists, symbols and revisions.
    /// Reserve space for the lazy cycle names even before the first impact query.
    pub fn estimated_bytes(&self) -> usize {
        let symbols = self.symbols.capacity() * size_of::<(i64, SymbolRecord)>()
            + self
                .symbols
                .values()
                .map(|s| {
                    s.file_path.capacity()
                        + s.name.capacity()
                        + 2 * s.fqname.capacity()
                        + s.kind.capacity()
                        + s.signature.capacity()
                        + 2 * size_of::<String>()
                })
                .sum::<usize>();
        let edges = [&self.incoming, &self.outgoing]
            .into_iter()
            .map(|list| {
                list.capacity() * size_of::<(i64, Vec<EdgeRecord>)>()
                    + list
                        .values()
                        .map(|v| v.capacity() * size_of::<EdgeRecord>())
                        .sum::<usize>()
            })
            .sum::<usize>();
        symbols
            + edges
            + self.file_revs.capacity() * size_of::<(i64, String)>()
            + self.file_revs.values().map(String::capacity).sum::<usize>()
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
    /// Best match first: see `name_score` for the tiers.
    pub fn search_symbols_in_snapshot(&self, query: &str, limit: usize) -> Vec<SymbolRecord> {
        if limit == 0 {
            return Vec::new();
        }
        let probe = name_match::NameProbe::new(query);
        let mut hits: Vec<(u32, SymbolRecord)> = self
            .symbols
            .values()
            .filter_map(|s| {
                probe
                    .score(&s.name, &s.fqname, &s.signature)
                    .map(|score| (score, s.clone()))
            })
            .collect();
        hits.sort_by(|(sa, a), (sb, b)| {
            sb.cmp(sa)
                .then_with(|| {
                    b.deprioritize_weight
                        .partial_cmp(&a.deprioritize_weight)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        hits.truncate(limit);
        hits.into_iter().map(|(_, s)| s).collect()
    }

    /// The symbol whose name is closest to `query` by edit distance, for a "did you mean" hint
    /// when nothing matched. A guess to verify, never a result.
    pub fn suggest_symbol(&self, query: &str) -> Option<SymbolRecord> {
        let mut suggester = Suggester::new(query)?;
        self.symbols
            .values()
            .filter_map(|s| suggester.distance(&s.name).map(|dist| (dist, s)))
            .min_by(|(da, a), (db, b)| {
                da.cmp(db)
                    .then_with(|| a.name.len().cmp(&b.name.len()))
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.id.cmp(&b.id))
            })
            .map(|(_, s)| s.clone())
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
            confidence: None,
        })
    }

    pub fn callers(&self, target_id: i64, max_depth: usize) -> Vec<GraphNodeSummary> {
        self.bfs_neighbors(target_id, max_depth, false)
    }

    /// Callers up to `max_depth` with a hard visit budget, returning `(node, hop_depth)` pairs
    /// and whether the traversal stopped early because `node_budget` was exhausted.
    pub fn bounded_callers(
        &self,
        target_id: i64,
        max_depth: usize,
        node_budget: usize,
    ) -> (Vec<(GraphNodeSummary, usize)>, bool) {
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        visited.insert(target_id);
        queue.push_back((target_id, 0usize, EdgeConfidence::Extracted));
        let mut results = Vec::new();
        let mut capped = false;

        while let Some((cur, depth, path_conf)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }
            if let Some(edges) = self.incoming.get(&cur) {
                for e in edges {
                    let next = e.src_id;
                    if visited.contains(&next) {
                        continue;
                    }
                    if results.len() >= node_budget {
                        capped = true;
                        return (results, capped);
                    }
                    visited.insert(next);
                    let conf = path_conf.min(self.classify_edge(e));
                    if let Some(mut sum) = self.summarize(next) {
                        sum.confidence = Some(conf);
                        results.push((sum, depth + 1));
                    }
                    queue.push_back((next, depth + 1, conf));
                }
            }
        }
        (results, capped)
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
        queue.push_back((start_id, 0usize, EdgeConfidence::Extracted));
        let mut results = Vec::new();

        while let Some((cur, depth, path_conf)) = queue.pop_front() {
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
                        let conf = path_conf.min(self.classify_edge(e));
                        if let Some(mut sum) = self.summarize(next) {
                            sum.confidence = Some(conf);
                            results.push(sum);
                        }
                        queue.push_back((next, depth + 1, conf));
                    }
                }
            }
        }
        results
    }

    /// Grade one edge from its stored confidence and from how many same-named definitions its
    /// source also points at (several means the resolver could not pick one).
    fn classify_edge(&self, e: &EdgeRecord) -> EdgeConfidence {
        let dst_name = self.symbols.get(&e.dst_id).map(|s| s.name.as_str());
        let rivals = self.outgoing.get(&e.src_id).map_or(0, |edges| {
            edges
                .iter()
                .filter(|o| o.kind == e.kind && o.dst_id != e.dst_id)
                .filter(|o| self.symbols.get(&o.dst_id).map(|s| s.name.as_str()) == dst_name)
                .count()
        });
        if rivals > 0 {
            EdgeConfidence::Ambiguous
        } else if e.provenance == EdgeProvenance::LspResolved
            || e.provenance == EdgeProvenance::Scip
            || e.confidence >= EXTRACTED_MIN_CONFIDENCE
        {
            EdgeConfidence::Extracted
        } else {
            EdgeConfidence::Inferred
        }
    }

    /// Every node connected to `start_id` within `max_depth` hops over `kinds` (empty = any edge
    /// kind), walking incoming edges, outgoing edges or both (Auryn graph_queries.py:1050
    /// `related`). A node reached in both directions is reported once with `Direction::Both`.
    /// `truncated` is set when more than `limit` nodes qualified.
    pub fn related(
        &self,
        start_id: i64,
        direction: Direction,
        kinds: &[EdgeKind],
        max_depth: usize,
        limit: usize,
    ) -> Option<Related> {
        self.symbols.get(&start_id)?;
        let depth_cap = max_depth.clamp(1, MAX_RELATED_DEPTH);
        let mut merged: HashMap<i64, RelatedNode> = HashMap::new();
        for dir in [Direction::In, Direction::Out] {
            if direction != Direction::Both && direction != dir {
                continue;
            }
            for node in self.walk(start_id, dir == Direction::Out, kinds, depth_cap) {
                merged
                    .entry(node.node.id)
                    .and_modify(|seen| {
                        if seen.direction != dir {
                            seen.direction = Direction::Both;
                        }
                    })
                    .or_insert(RelatedNode {
                        direction: dir,
                        ..node
                    });
            }
        }
        let mut nodes: Vec<RelatedNode> = merged.into_values().collect();
        nodes.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.node.file_path.cmp(&b.node.file_path))
                .then_with(|| a.node.start_line.cmp(&b.node.start_line))
                .then_with(|| a.node.id.cmp(&b.node.id))
        });
        let total = nodes.len();
        nodes.truncate(limit.max(1));
        Some(Related {
            total,
            truncated: total > nodes.len(),
            nodes,
        })
    }

    fn walk(
        &self,
        start_id: i64,
        forward: bool,
        kinds: &[EdgeKind],
        max_depth: usize,
    ) -> Vec<RelatedNode> {
        let mut visited = HashSet::from([start_id]);
        let mut queue = VecDeque::from([(start_id, 0usize, EdgeConfidence::Extracted)]);
        let mut found = Vec::new();
        while let Some((cur, depth, path_conf)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }
            let adj = if forward {
                self.outgoing.get(&cur)
            } else {
                self.incoming.get(&cur)
            };
            for e in adj
                .into_iter()
                .flatten()
                .filter(|e| kinds.is_empty() || kinds.contains(&e.kind))
            {
                let next = if forward { e.dst_id } else { e.src_id };
                if !visited.insert(next) {
                    continue;
                }
                let conf = path_conf.min(self.classify_edge(e));
                if let Some(mut node) = self.summarize(next) {
                    node.confidence = Some(conf);
                    found.push(RelatedNode {
                        node,
                        direction: if forward {
                            Direction::Out
                        } else {
                            Direction::In
                        },
                        kind: e.kind,
                        depth: depth + 1,
                    });
                }
                queue.push_back((next, depth + 1, conf));
            }
        }
        found
    }

    /// Shortest chain of edges from `from_id` to `to_id` within `max_depth` hops, each hop
    /// carrying its edge kind (Auryn graph_queries.py:1846 `shortest_path`, Graphify terse.py:581
    /// `cmd_chain`). `directed` follows edge direction; otherwise edges may be walked either way.
    /// `Some(empty)` is never returned: no chain is `None`.
    pub fn path_between(
        &self,
        from_id: i64,
        to_id: i64,
        max_depth: usize,
        directed: bool,
        kinds: &[EdgeKind],
    ) -> Option<Vec<Hop>> {
        if from_id == to_id
            || !self.symbols.contains_key(&from_id)
            || !self.symbols.contains_key(&to_id)
        {
            return None;
        }
        let depth_cap = max_depth.clamp(1, MAX_RELATED_DEPTH);
        let mut prev: HashMap<i64, (i64, EdgeRecord, bool)> = HashMap::new();
        let mut visited = HashSet::from([from_id]);
        let mut queue = VecDeque::from([(from_id, 0usize)]);
        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= depth_cap {
                continue;
            }
            let mut steps: Vec<(i64, &EdgeRecord, bool)> = Vec::new();
            for e in self.outgoing.get(&cur).into_iter().flatten() {
                steps.push((e.dst_id, e, false));
            }
            if !directed {
                for e in self.incoming.get(&cur).into_iter().flatten() {
                    steps.push((e.src_id, e, true));
                }
            }
            steps.retain(|(_, e, _)| kinds.is_empty() || kinds.contains(&e.kind));
            steps.sort_by_key(|(next, e, reversed)| (*next, e.kind.as_str(), *reversed));
            for (next, e, reversed) in steps {
                if !visited.insert(next) {
                    continue;
                }
                prev.insert(next, (cur, e.clone(), reversed));
                if next == to_id {
                    return Some(self.unwind(&prev, from_id, to_id));
                }
                queue.push_back((next, depth + 1));
            }
        }
        None
    }

    fn unwind(
        &self,
        prev: &HashMap<i64, (i64, EdgeRecord, bool)>,
        from_id: i64,
        to_id: i64,
    ) -> Vec<Hop> {
        let mut hops = Vec::new();
        let mut cur = to_id;
        while cur != from_id {
            let (parent, edge, reversed) = &prev[&cur];
            hops.push(Hop {
                from_id: *parent,
                to_id: cur,
                kind: edge.kind,
                reversed: *reversed,
                confidence: self.classify_edge(edge),
            });
            cur = *parent;
        }
        hops.reverse();
        hops
    }

    /// Definitions a user-typed reference names, never more than the exact name asks for
    /// (terse.py:200 `resolve`): `#id`, `name`, `name()`, `Class.method` or `Class::method`,
    /// `path/file.rs:name` (file basename or stem). Sorted by file, line, name, id so the order is
    /// byte-stable; several results mean the caller must fail closed and ask for a `#id`.
    pub fn resolve_ref(&self, reference: &str) -> Vec<SymbolRecord> {
        let reference = reference.trim();
        if let Some(id) = reference
            .strip_prefix('#')
            .and_then(|n| n.parse::<i64>().ok())
        {
            return self.symbols.get(&id).cloned().into_iter().collect();
        }
        let (file_filter, rest) = match reference.rsplit_once(':') {
            Some((file, rest))
                if !file.ends_with(':') && !rest.is_empty() && !rest.starts_with(':') =>
            {
                (Some(file), rest)
            }
            _ => (None, reference),
        };
        let wanted = rest.trim_end_matches("()").replace("::", ".");
        let (class_part, method) = match wanted.rsplit_once('.') {
            Some((class, method)) => (Some(class), method),
            None => (None, wanted.as_str()),
        };
        let file_names: Option<(String, String)> = file_filter.map(|f| {
            let base = f.rsplit('/').next().unwrap_or(f).to_string();
            let stem = base
                .rsplit_once('.')
                .map_or(base.clone(), |(s, _)| s.to_string());
            (base, stem)
        });
        let mut hits: Vec<SymbolRecord> =
            self.symbols
                .values()
                .filter(|s| s.name == method || s.fqname == wanted)
                .filter(|s| match class_part {
                    None => true,
                    Some(class) => {
                        s.fqname == wanted
                            || s.fqname
                                .replace("::", ".")
                                .ends_with(&format!("{class}.{method}"))
                            || s.parent_id.and_then(|p| self.symbols.get(&p)).is_some_and(
                                |parent| parent.name == class.rsplit('.').next().unwrap_or(class),
                            )
                    }
                })
                .filter(|s| match &file_names {
                    None => true,
                    Some((base, stem)) => {
                        let file = s.file_path.rsplit('/').next().unwrap_or(&s.file_path);
                        file == base
                            || file == stem
                            || file.rsplit_once('.').is_some_and(|(st, _)| st == stem)
                    }
                })
                .cloned()
                .collect();
        hits.sort_by(|a, b| {
            a.file_path
                .cmp(&b.file_path)
                .then_with(|| a.start_line.cmp(&b.start_line))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.id.cmp(&b.id))
        });
        hits
    }

    pub fn symbol(&self, id: i64) -> Option<&SymbolRecord> {
        self.symbols.get(&id)
    }

    /// Callers within `max_depth` that are tests: living in a test path (terse.py:753 `cmd_tests`
    /// uses direct callers, depth 1) or flagged `is_test` by the extractor, which also covers
    /// Rust `#[cfg(test)]` modules that sit inside ordinary source files.
    pub fn tests_for(&self, target_id: i64, max_depth: usize) -> Vec<GraphNodeSummary> {
        self.callers(target_id, max_depth)
            .into_iter()
            .filter(|n| is_test_path(&n.file_path) || self.is_test_symbol(n.id))
            .collect()
    }

    pub fn is_test_node(&self, id: i64) -> bool {
        self.symbols
            .get(&id)
            .is_some_and(|s| is_test_path(&s.file_path) || self.is_test_symbol(id))
    }

    /// A symbol the extractor flagged as a test, or one nested in a module named `tests`/`test`
    /// (the Rust `#[cfg(test)] mod tests` convention; nothing in Graphify's path rules sees it
    /// because those tests share a file with production code).
    fn is_test_symbol(&self, id: i64) -> bool {
        let mut cur = self.symbols.get(&id);
        for _ in 0..MAX_ANCESTOR_HOPS {
            let Some(sym) = cur else { return false };
            if sym.is_test || (sym.id != id && matches!(sym.name.as_str(), "tests" | "test")) {
                return true;
            }
            cur = sym.parent_id.and_then(|p| self.symbols.get(&p));
        }
        false
    }

    /// Longest call chain connecting matched seed symbols via bounded BFS (at most `max_hops`
    /// hops, at most `max_bridge` consecutive non-seed intermediates, capped at `visit_cap`
    /// visited states). Returns non-empty only when the chain connects >= 2 distinct seeds and
    /// has length >= 3.
    pub fn auto_flow(
        &self,
        seeds: &[i64],
        max_hops: usize,
        max_bridge: usize,
        visit_cap: usize,
    ) -> Vec<GraphNodeSummary> {
        let mut seed_list: Vec<i64> = Vec::new();
        let mut seed_set: HashSet<i64> = HashSet::new();
        for &id in seeds.iter().take(8) {
            if seed_set.insert(id) {
                seed_list.push(id);
            }
        }
        if seed_list.len() < 2 || max_hops == 0 || visit_cap == 0 {
            return Vec::new();
        }

        let mut best: Vec<i64> = Vec::new();
        let mut best_seeds = 0usize;
        let mut total_visits = 0usize;

        for (seed_idx, &start) in seed_list.iter().enumerate() {
            let remaining_seeds = seed_list.len() - seed_idx;
            let seed_cap = (visit_cap.saturating_sub(total_visits) / remaining_seeds).max(1);
            let mut seed_visits = 0usize;
            let mut queue: VecDeque<(i64, usize, usize, Vec<i64>)> = VecDeque::new();
            queue.push_back((start, 0, 0, vec![start]));

            while let Some((cur, depth, bridge_run, path)) = queue.pop_front() {
                if total_visits >= visit_cap || seed_visits >= seed_cap {
                    break;
                }
                total_visits += 1;
                seed_visits += 1;
                if depth >= max_hops {
                    continue;
                }
                let Some(edges) = self.outgoing.get(&cur) else {
                    continue;
                };
                let mut seen_dst = HashSet::new();
                for e in edges {
                    if !matches!(
                        e.kind,
                        EdgeKind::Calls
                            | EdgeKind::HttpCall
                            | EdgeKind::GrpcLink
                            | EdgeKind::GraphqlLink
                            | EdgeKind::EventLink
                            | EdgeKind::Ipc
                            | EdgeKind::Route
                    ) {
                        continue;
                    }
                    let next = e.dst_id;
                    if !seen_dst.insert(next) || path.contains(&next) {
                        continue;
                    }
                    let is_seed = seed_set.contains(&next);
                    let next_bridge = if is_seed { 0 } else { bridge_run + 1 };
                    if next_bridge > max_bridge {
                        continue;
                    }
                    let mut next_path = path.clone();
                    next_path.push(next);
                    if is_seed && next_path.len() >= 3 {
                        let hit_seeds = next_path.iter().filter(|id| seed_set.contains(id)).count();
                        if hit_seeds >= 2
                            && (hit_seeds > best_seeds
                                || (hit_seeds == best_seeds
                                    && (best.is_empty() || next_path.len() < best.len())))
                        {
                            best_seeds = hit_seeds;
                            best = next_path.clone();
                        }
                    }
                    queue.push_back((next, depth + 1, next_bridge, next_path));
                }
            }
        }

        if best.len() < 3 {
            return Vec::new();
        }
        best.into_iter()
            .filter_map(|id| self.summarize(id))
            .collect()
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

    /// Iterative Tarjan traversal: a long call chain must not overflow the server stack.
    pub fn detect_cycles(&self) -> Vec<Vec<String>> {
        let mut keys: Vec<_> = self.symbols.keys().copied().collect();
        keys.sort_unstable();
        let mut indices = IdMap::with_capacity_and_hasher(keys.len(), Default::default());
        let mut low = Vec::with_capacity(keys.len());
        let mut active = Vec::new();
        let mut frames = Vec::new();
        let mut cycles = Vec::new();

        for root in keys {
            if indices.contains_key(&root) {
                continue;
            }
            frames.push((root, 0));
            while let Some((node, next)) = frames.last_mut() {
                let v = *node;
                if *next == 0 {
                    indices.insert(v, low.len());
                    low.push(low.len());
                    active.push(v);
                }
                let index = indices[&v];
                if let Some(edge) = self.outgoing.get(&v).and_then(|edges| edges.get(*next)) {
                    *next += 1;
                    if let Some(&other) = indices.get(&edge.dst_id) {
                        // A finished component is no longer on the active stack.
                        if low[other] != usize::MAX {
                            low[index] = low[index].min(other);
                        }
                    } else {
                        frames.push((edge.dst_id, 0));
                    }
                    continue;
                }

                frames.pop();
                if low[index] == index {
                    let mut component = Vec::new();
                    while let Some(w) = active.pop() {
                        low[indices[&w]] = usize::MAX;
                        if w == v && component.is_empty() {
                            break;
                        }
                        if let Some(symbol) = self.symbols.get(&w) {
                            component.push(symbol.fqname.clone());
                        }
                        if w == v {
                            break;
                        }
                    }
                    if !component.is_empty() {
                        cycles.push(component);
                    }
                } else if let Some((parent, _)) = frames.last() {
                    let parent = indices[parent];
                    low[parent] = low[parent].min(low[index]);
                }
            }
        }
        cycles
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
            .impact_cycles
            .get_or_init(|| self.detect_cycles())
            .iter()
            .filter(|cyc| cyc.iter().any(|fq| relevant_fqnames.contains(fq)))
            .take(10)
            .cloned()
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

const MIN_SUGGEST_CHARS: usize = 3;
const MAX_ANCESTOR_HOPS: usize = 8;
const SCORE_EXACT: u32 = 1000;
const SCORE_NORMALIZED: u32 = 800;
const SCORE_QUALIFIED: u32 = 500;
const SCORE_PREFIX: u32 = 100;
const SCORE_WORDS: u32 = 10;
const SCORE_NAME_SUBSTRING: u32 = 2;
const SCORE_OTHER_SUBSTRING: u32 = 1;

/// Lowercase with word separators removed, so `validateArgs` and `validate_args` agree.
fn squash(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Split `snake_case`, `kebab-case` and `camelCase` identifiers into lowercase words.
fn split_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            prev_lower = false;
            continue;
        }
        if c.is_uppercase() && prev_lower && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        cur.extend(c.to_lowercase());
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

/// Edit distance from a fixed query to many names, for the "did you mean" guess. Buffers are
/// reused across names, and a name is dropped as soon as no alignment can stay within `allowed`.
pub(crate) struct Suggester {
    wanted: Vec<char>,
    allowed: usize,
    name: Vec<char>,
    prev: Vec<usize>,
    cur: Vec<usize>,
}

impl Suggester {
    /// `None` when the query is too short to guess from.
    pub(crate) fn new(query: &str) -> Option<Self> {
        let wanted: Vec<char> = squash(query).chars().collect();
        if wanted.len() < MIN_SUGGEST_CHARS {
            return None;
        }
        let allowed = (wanted.len() / 3).max(1);
        Some(Self {
            wanted,
            allowed,
            name: Vec::new(),
            prev: Vec::new(),
            cur: Vec::new(),
        })
    }

    /// Distance of `name` (squashed) from the query when it is within the allowed distance.
    pub(crate) fn distance(&mut self, name: &str) -> Option<usize> {
        self.name.clear();
        self.name.extend(
            name.chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase),
        );
        if self.name.len().abs_diff(self.wanted.len()) > self.allowed {
            return None;
        }
        self.prev.clear();
        self.prev.extend(0..=self.name.len());
        for (i, ca) in self.wanted.iter().enumerate() {
            self.cur.clear();
            self.cur.push(i + 1);
            for (j, cb) in self.name.iter().enumerate() {
                let cost = usize::from(ca != cb);
                let best = (self.prev[j] + cost)
                    .min(self.prev[j + 1] + 1)
                    .min(self.cur[j] + 1);
                self.cur.push(best);
            }
            if self.cur.iter().all(|d| *d > self.allowed) {
                return None;
            }
            std::mem::swap(&mut self.prev, &mut self.cur);
        }
        let dist = self.prev[self.name.len()];
        (dist <= self.allowed).then_some(dist)
    }
}

/// Directory names that mark everything below them as tests (paths.py:349 `_TEST_DIR_SEGMENTS`).
const TEST_DIR_SEGMENTS: [&str; 5] = ["tests", "test", "spec", "specs", "__tests__"];

/// True when `path` is a test file. Segment-aware and conservative like Graphify's
/// `_is_test_path` (paths.py:375): a whole directory segment named tests/test/spec/specs/__tests__,
/// or a file name shaped `test_*`, `*_test.*`, `*.test.*`, `*.spec.*`, `*_spec.*`, `*.tests.ps1`,
/// `*Test.java`, `*Tests.java`, `*Tests.cs`. Never a raw substring, so `latest.rs` and
/// `src/contest.rs` are not tests.
pub fn is_test_path(path: &str) -> bool {
    let norm = path.replace('\\', "/");
    let mut segments: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    let Some(file) = segments.pop() else {
        return false;
    };
    if segments
        .iter()
        .any(|seg| TEST_DIR_SEGMENTS.contains(&seg.to_lowercase().as_str()))
    {
        return true;
    }
    let lower = file.to_lowercase();
    let dotted_after = |marker: &str| lower.contains(marker) && !lower.ends_with(marker);
    lower.starts_with("test_")
        || dotted_after("_test.")
        || dotted_after(".test.")
        || dotted_after(".spec.")
        || dotted_after("_spec.")
        || lower.ends_with(".tests.ps1")
        || file.ends_with("Test.java")
        || file.ends_with("Tests.java")
        || file.ends_with("Tests.cs")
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

    fn sym(id: i64, path: &str, name: &str, is_test: bool) -> SymbolRecord {
        SymbolRecord {
            id,
            file_id: id,
            file_path: path.into(),
            name: name.into(),
            fqname: format!("{path}::{name}"),
            kind: "function".into(),
            signature: format!("fn {name}()"),
            start_line: 1,
            end_line: 2,
            byte_start: 0,
            byte_end: 10,
            parent_id: None,
            is_test,
            deprioritize_weight: 1.0,
        }
    }

    fn call(src_id: i64, dst_id: i64, confidence: f64, provenance: EdgeProvenance) -> EdgeRecord {
        EdgeRecord {
            src_id,
            dst_id,
            kind: EdgeKind::Calls,
            provenance,
            confidence,
        }
    }

    #[test]
    fn cycles_on_deep_call_chains_do_not_depend_on_process_stack_size() {
        let n = 20_000;
        let symbols = (1..=n)
            .map(|i| sym(i, "a.rs", &format!("f{i}"), false))
            .collect();
        let mut edges: Vec<_> = (1..n)
            .map(|i| call(i, i + 1, 1.0, EdgeProvenance::Extracted))
            .collect();
        edges.push(call(n, n - 1, 1.0, EdgeProvenance::Extracted));
        let graph = GraphEngine::from_parts(symbols, edges);
        assert_eq!(
            graph.detect_cycles(),
            vec![vec!["a.rs::f20000", "a.rs::f19999"]]
        );
    }

    #[test]
    fn cycles_preserve_discovery_order_and_do_not_merge_completed_components() {
        let symbols = (1..=6)
            .map(|i| sym(i, "a.rs", &format!("f{i}"), false))
            .collect();
        let edges = [
            (1, 2),
            (2, 1),
            (2, 3),
            (3, 4),
            (4, 3),
            (5, 3),
            (5, 6),
            (6, 5),
            (6, 6),
        ]
        .into_iter()
        .map(|(u, v)| call(u, v, 1.0, EdgeProvenance::Extracted))
        .collect();
        let graph = GraphEngine::from_parts(symbols, edges);
        assert_eq!(
            graph.detect_cycles(),
            vec![
                vec!["a.rs::f4", "a.rs::f3"],
                vec!["a.rs::f2", "a.rs::f1"],
                vec!["a.rs::f6", "a.rs::f5"]
            ]
        );
        let first = graph.analyze_impact(2, 1).unwrap();
        let second = graph.analyze_impact(6, 1).unwrap();
        assert_eq!(first.cycles, vec![vec!["a.rs::f2", "a.rs::f1"]]);
        assert_eq!(second.cycles, vec![vec!["a.rs::f6", "a.rs::f5"]]);
    }

    #[test]
    fn edge_confidence_is_extracted_inferred_or_ambiguous() {
        let syms = vec![
            sym(1, "src/a.rs", "caller", false),
            sym(2, "src/a.rs", "local", false),
            sym(3, "src/b.rs", "remote", false),
            sym(4, "src/c.rs", "dup", false),
            sym(5, "src/d.rs", "dup", false),
            sym(6, "src/e.rs", "lsp", false),
        ];
        let edges = vec![
            call(1, 2, 0.98, EdgeProvenance::Extracted),
            call(1, 3, 0.92, EdgeProvenance::Extracted),
            call(1, 4, 0.7, EdgeProvenance::Extracted),
            call(1, 5, 0.7, EdgeProvenance::Extracted),
            call(1, 6, 0.5, EdgeProvenance::LspResolved),
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let by_name: HashMap<String, Option<EdgeConfidence>> = eng
            .callees(1, 1)
            .into_iter()
            .map(|n| (format!("{}:{}", n.name, n.file_path), n.confidence))
            .collect();
        assert_eq!(by_name["local:src/a.rs"], Some(EdgeConfidence::Extracted));
        assert_eq!(by_name["remote:src/b.rs"], Some(EdgeConfidence::Inferred));
        assert_eq!(by_name["dup:src/c.rs"], Some(EdgeConfidence::Ambiguous));
        assert_eq!(by_name["dup:src/d.rs"], Some(EdgeConfidence::Ambiguous));
        assert_eq!(by_name["lsp:src/e.rs"], Some(EdgeConfidence::Extracted));
        assert_eq!(EdgeConfidence::Extracted.marker(), "");
        assert_eq!(EdgeConfidence::Inferred.marker(), "~");
        assert_eq!(EdgeConfidence::Ambiguous.marker(), "?");
    }

    #[test]
    fn transitive_confidence_is_the_weakest_edge_on_the_path() {
        let syms = vec![
            sym(1, "src/a.rs", "root", false),
            sym(2, "src/a.rs", "mid", false),
            sym(3, "src/b.rs", "top", false),
        ];
        let edges = vec![
            call(2, 1, 0.98, EdgeProvenance::Extracted),
            call(3, 2, 0.92, EdgeProvenance::Extracted),
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let callers = eng.callers(1, 3);
        let conf = |name: &str| callers.iter().find(|n| n.name == name).unwrap().confidence;
        assert_eq!(conf("mid"), Some(EdgeConfidence::Extracted));
        assert_eq!(conf("top"), Some(EdgeConfidence::Inferred));
    }

    #[test]
    fn test_paths_are_segment_aware_and_conservative() {
        for yes in [
            "tests/a.rs",
            "crates/x/tests/it.rs",
            "src/test/Foo.java",
            "web/__tests__/a.js",
            "src/a_test.go",
            "src/a_spec.rb",
            "pkg/test_util.py",
            "web/a.test.ts",
            "web/a.spec.tsx",
            "spec/models/user.rb",
            "docs/Specs/a.md",
            "src/FooTest.java",
            "src/FooTests.cs",
            "t/Run.Tests.ps1",
            "SRC/TESTS/A.rs",
        ] {
            assert!(is_test_path(yes), "{yes} should be a test path");
        }
        for no in [
            "src/latest/a.rs",
            "src/contest.rs",
            "src/attestation.rs",
            "src/protest/a.rs",
            "src/testing.rs",
            "src/a.rs",
            "src/greatest.cs",
            "src/Latest.java",
            "src/a_test",
            "src/spectrum.rs",
        ] {
            assert!(!is_test_path(no), "{no} must not be a test path");
        }
    }

    #[test]
    fn tests_for_returns_test_callers_through_the_call_chain() {
        let syms = vec![
            sym(1, "src/a.rs", "target", false),
            sym(2, "src/a.rs", "helper", false),
            sym(3, "tests/it.rs", "checks_target", false),
            sym(4, "src/a.rs", "inline_case", true),
            sym(5, "src/b.rs", "plain_caller", false),
        ];
        let edges = vec![
            call(2, 1, 0.98, EdgeProvenance::Extracted),
            call(3, 2, 0.92, EdgeProvenance::Extracted),
            call(4, 1, 0.98, EdgeProvenance::Extracted),
            call(5, 1, 0.92, EdgeProvenance::Extracted),
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let mut names: Vec<String> = eng.tests_for(1, 1).into_iter().map(|n| n.name).collect();
        names.sort();
        assert_eq!(
            names,
            ["inline_case"],
            "direct callers only: checks_target reaches target through helper"
        );
        let mut deep: Vec<String> = eng.tests_for(1, 3).into_iter().map(|n| n.name).collect();
        deep.sort();
        assert_eq!(deep, ["checks_target", "inline_case"]);
    }

    #[test]
    fn name_scoring_orders_exact_qualified_prefix_then_substring() {
        let syms = vec![
            sym(1, "src/a.rs", "open_store_cache", false),
            sym(2, "src/b.rs", "reopen", false),
            sym(3, "src/c.rs", "open", false),
            sym(4, "src/d.rs", "opener", false),
        ];
        let eng = GraphEngine::from_parts(syms, vec![]);
        let names: Vec<String> = eng
            .search_symbols_in_snapshot("open", 10)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["open", "open_store_cache", "opener", "reopen"]);
        let qualified = eng.search_symbols_in_snapshot("src/d.rs::opener", 10);
        assert_eq!(qualified[0].name, "opener");
    }

    #[test]
    fn camel_and_snake_case_names_find_each_other() {
        let syms = vec![
            sym(1, "src/a.rs", "validate_args", false),
            sym(2, "src/b.rs", "unrelated", false),
        ];
        let eng = GraphEngine::from_parts(syms, vec![]);
        let hits = eng.search_symbols_in_snapshot("validateArgs", 10);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "validate_args");
        let words = eng.search_symbols_in_snapshot("args validate", 10);
        assert_eq!(words[0].name, "validate_args");
    }

    fn full_edit_distance(a: &str, b: &str) -> usize {
        let b: Vec<char> = b.chars().collect();
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.chars().enumerate() {
            let mut cur = vec![i + 1];
            for (j, cb) in b.iter().enumerate() {
                let cost = usize::from(ca != *cb);
                cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
            }
            prev = cur;
        }
        prev[b.len()]
    }

    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn pick(&mut self, alphabet: &[char]) -> char {
            alphabet[(self.next() % alphabet.len() as u64) as usize]
        }

        fn word(&mut self, alphabet: &[char], len: usize) -> String {
            (0..len).map(|_| self.pick(alphabet)).collect()
        }

        /// `text` with up to four random insertions, deletions and substitutions.
        fn edit(&mut self, alphabet: &[char], text: &str) -> String {
            let mut chars: Vec<char> = text.chars().collect();
            for _ in 0..(self.next() % 5) {
                let at = (self.next() % (chars.len() as u64 + 1)) as usize;
                let c = self.pick(alphabet);
                match self.next() % 3 {
                    0 => chars.insert(at, c),
                    1 if at < chars.len() => {
                        chars.remove(at);
                    }
                    _ if at < chars.len() => chars[at] = c,
                    _ => {}
                }
            }
            chars.into_iter().collect()
        }
    }

    #[test]
    fn bounded_distance_equals_the_full_distance_whenever_it_is_within_range() {
        let alphabet: Vec<char> = "abcAB_é1".chars().collect();
        let mut rng = Xorshift(0x2545_f491);
        let (mut within, mut beyond) = (0, 0);
        for round in 0..4000 {
            let query = rng.word(&alphabet, 3 + round % 8);
            let name = if round % 2 == 0 {
                rng.word(&alphabet, 2 + (round * 7) % 11)
            } else {
                rng.edit(&alphabet, &query)
            };
            let Some(mut suggester) = Suggester::new(&query) else {
                continue;
            };
            let full = full_edit_distance(&squash(&query), &squash(&name));
            match suggester.distance(&name) {
                Some(d) => {
                    assert_eq!(d, full, "{query:?} vs {name:?}");
                    within += 1;
                }
                None => {
                    assert!(full > suggester.allowed, "{query:?} vs {name:?} = {full}");
                    beyond += 1;
                }
            }
        }
        assert!(
            within > 100 && beyond > 100,
            "{within} within, {beyond} beyond"
        );
    }

    #[test]
    fn suggestion_is_the_closest_name_within_a_small_edit_distance() {
        let syms = vec![
            sym(1, "src/a.rs", "validate_args", false),
            sym(2, "src/b.rs", "render", false),
        ];
        let eng = GraphEngine::from_parts(syms, vec![]);
        assert_eq!(
            eng.suggest_symbol("valdiate_args").unwrap().name,
            "validate_args"
        );
        assert_eq!(
            eng.suggest_symbol("validate_arg").unwrap().name,
            "validate_args"
        );
        assert!(eng.suggest_symbol("zzzzzzzzz").is_none());
        assert!(eng.suggest_symbol("ab").is_none());
    }

    #[test]
    fn related_walks_in_out_or_both_filtered_by_kind_and_depth() {
        let syms = vec![
            sym(1, "src/a.rs", "mid", false),
            sym(2, "src/b.rs", "caller", false),
            sym(3, "src/c.rs", "outer_caller", false),
            sym(4, "src/d.rs", "callee", false),
            sym(5, "src/e.rs", "importer", false),
        ];
        let mut imp = call(5, 1, 0.98, EdgeProvenance::Extracted);
        imp.kind = EdgeKind::Imports;
        let edges = vec![
            call(2, 1, 0.98, EdgeProvenance::Extracted),
            call(3, 2, 0.98, EdgeProvenance::Extracted),
            call(1, 4, 0.98, EdgeProvenance::Extracted),
            imp,
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let names = |r: Related| r.nodes.into_iter().map(|n| n.node.name).collect::<Vec<_>>();
        assert_eq!(
            names(
                eng.related(1, Direction::In, &[EdgeKind::Calls], 1, 50)
                    .unwrap()
            ),
            ["caller"]
        );
        assert_eq!(
            names(
                eng.related(1, Direction::In, &[EdgeKind::Calls], 2, 50)
                    .unwrap()
            ),
            ["caller", "outer_caller"]
        );
        assert_eq!(
            names(eng.related(1, Direction::Out, &[], 1, 50).unwrap()),
            ["callee"]
        );
        assert_eq!(
            names(
                eng.related(1, Direction::In, &[EdgeKind::Imports], 3, 50)
                    .unwrap()
            ),
            ["importer"]
        );
        let both = eng.related(1, Direction::Both, &[], 1, 50).unwrap();
        assert_eq!(both.total, 3);
        let capped = eng.related(1, Direction::Both, &[], 1, 2).unwrap();
        assert!(capped.truncated && capped.nodes.len() == 2 && capped.total == 3);
        assert!(eng.related(99, Direction::In, &[], 1, 5).is_none());
        assert_eq!(Direction::parse("IN"), Some(Direction::In));
        assert_eq!(Direction::parse("sideways"), None);
    }

    #[test]
    fn path_between_reports_the_edge_kind_of_every_hop_and_honours_direction() {
        let syms = vec![
            sym(1, "src/a.rs", "start", false),
            sym(2, "src/b.rs", "middle", false),
            sym(3, "src/c.rs", "goal", false),
        ];
        let mut imp = call(2, 3, 0.98, EdgeProvenance::Extracted);
        imp.kind = EdgeKind::Imports;
        let eng =
            GraphEngine::from_parts(syms, vec![call(1, 2, 0.98, EdgeProvenance::Extracted), imp]);
        let hops = eng.path_between(1, 3, 8, true, &[]).unwrap();
        assert_eq!(hops.len(), 2);
        assert_eq!(
            (hops[0].kind, hops[1].kind),
            (EdgeKind::Calls, EdgeKind::Imports)
        );
        assert!(
            eng.path_between(1, 3, 8, true, &[EdgeKind::Calls])
                .is_none()
        );
        assert!(eng.path_between(1, 3, 1, true, &[]).is_none());
        assert!(eng.path_between(3, 1, 8, true, &[]).is_none());
        let back = eng.path_between(3, 1, 8, false, &[]).unwrap();
        assert!(back.iter().all(|h| h.reversed));
        assert!(eng.path_between(1, 1, 8, true, &[]).is_none());
    }

    #[test]
    fn resolve_ref_accepts_ids_qualified_names_and_file_filters() {
        let mut m = sym(3, "src/a.rs", "run", false);
        m.parent_id = Some(1);
        let syms = vec![
            sym(1, "src/a.rs", "Engine", false),
            m,
            sym(2, "src/b.rs", "run", false),
        ];
        let eng = GraphEngine::from_parts(syms, vec![]);
        let ids = |r: Vec<SymbolRecord>| r.into_iter().map(|s| s.id).collect::<Vec<_>>();
        assert_eq!(ids(eng.resolve_ref("run")), [3, 2]);
        assert_eq!(ids(eng.resolve_ref("run()")), [3, 2]);
        assert_eq!(ids(eng.resolve_ref("#2")), [2]);
        assert!(eng.resolve_ref("#99").is_empty());
        assert_eq!(ids(eng.resolve_ref("Engine.run")), [3]);
        assert_eq!(ids(eng.resolve_ref("Engine::run")), [3]);
        assert_eq!(ids(eng.resolve_ref("b.rs:run")), [2]);
        assert_eq!(ids(eng.resolve_ref("src/a.rs:run")), [3]);
        assert!(
            eng.resolve_ref("runn").is_empty(),
            "resolve_ref never matches substrings"
        );
    }

    #[test]
    fn symbols_inside_a_tests_module_count_as_tests_in_any_file() {
        let mut module = sym(2, "src/a.rs", "tests", false);
        module.kind = "module".into();
        let mut case = sym(3, "src/a.rs", "checks_it", false);
        case.parent_id = Some(2);
        let syms = vec![
            sym(1, "src/a.rs", "target", false),
            module,
            case,
            sym(4, "src/a.rs", "prod", false),
        ];
        let edges = vec![
            call(3, 1, 0.98, EdgeProvenance::Extracted),
            call(4, 1, 0.98, EdgeProvenance::Extracted),
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let names: Vec<String> = eng.tests_for(1, 1).into_iter().map(|n| n.name).collect();
        assert_eq!(names, ["checks_it"]);
    }

    #[test]
    fn bounded_callers_returns_depth_and_honors_node_budget() {
        let syms = vec![
            sym(1, "src/core.rs", "leaf", false),
            sym(2, "src/svc.rs", "mid1", false),
            sym(3, "src/api.rs", "mid2", false),
            sym(4, "tests/e2e.rs", "test_e2e", true),
        ];
        let edges = vec![
            call(2, 1, 0.98, EdgeProvenance::Extracted),
            call(3, 2, 0.98, EdgeProvenance::Extracted),
            call(4, 3, 0.98, EdgeProvenance::Extracted),
        ];
        let eng = GraphEngine::from_parts(syms, edges);
        let (rows, capped) = eng.bounded_callers(1, 3, 64);
        assert!(!capped);
        let pairs: Vec<(i64, usize)> = rows.iter().map(|(n, d)| (n.id, *d)).collect();
        assert_eq!(pairs, [(2, 1), (3, 2), (4, 3)]);
        assert!(eng.is_test_node(4));
        assert!(!eng.is_test_node(2));

        let (small, small_capped) = eng.bounded_callers(1, 3, 2);
        assert!(small_capped);
        assert_eq!(small.len(), 2);
    }

    #[test]
    fn auto_flow_connects_seeds_through_bridge_and_respects_caps() {
        let syms = vec![
            sym(1, "src/a.rs", "entry", false),
            sym(2, "src/mid.rs", "bridge", false),
            sym(3, "src/b.rs", "handle", false),
            sym(4, "src/c.rs", "commit", false),
            sym(10, "src/x.rs", "far_a", false),
            sym(11, "src/x.rs", "b1", false),
            sym(12, "src/x.rs", "b2", false),
            sym(13, "src/y.rs", "far_b", false),
            sym(20, "src/p.rs", "direct_a", false),
            sym(21, "src/q.rs", "direct_b", false),
        ];
        let edges = vec![
            call(1, 2, 0.98, EdgeProvenance::Extracted),
            call(2, 3, 0.98, EdgeProvenance::Extracted),
            call(3, 4, 0.98, EdgeProvenance::Extracted),
            call(10, 11, 0.98, EdgeProvenance::Extracted),
            call(11, 12, 0.98, EdgeProvenance::Extracted),
            call(12, 13, 0.98, EdgeProvenance::Extracted),
            call(20, 21, 0.98, EdgeProvenance::Extracted),
            call(21, 20, 0.98, EdgeProvenance::Extracted), // 2-node cycle
        ];
        let eng = GraphEngine::from_parts(syms, edges);

        let flow = eng.auto_flow(&[1, 3, 4], 7, 1, 1500);
        let ids: Vec<i64> = flow.iter().map(|n| n.id).collect();
        assert_eq!(ids, [1, 2, 3, 4]);

        assert!(eng.auto_flow(&[10, 13], 7, 1, 1500).is_empty());
        assert!(eng.auto_flow(&[20, 21], 7, 1, 1500).is_empty());
    }

    #[test]
    fn auto_flow_prefers_direct_chain_over_bridged_and_shares_budget_across_seeds() {
        let mut syms = vec![
            sym(1, "src/a.rs", "a", false),
            sym(2, "src/b.rs", "b", false),
            sym(3, "src/c.rs", "c", false),
            sym(4, "src/m.rs", "b1", false),
            sym(5, "src/m.rs", "b2", false),
        ];
        let mut edges = vec![
            call(1, 2, 0.98, EdgeProvenance::Extracted),
            call(2, 3, 0.98, EdgeProvenance::Extracted),
            call(1, 4, 0.98, EdgeProvenance::Extracted),
            call(4, 2, 0.98, EdgeProvenance::Extracted),
            call(2, 5, 0.98, EdgeProvenance::Extracted),
            call(5, 3, 0.98, EdgeProvenance::Extracted),
        ];
        let eng = GraphEngine::from_parts(syms.clone(), edges.clone());
        let direct: Vec<i64> = eng
            .auto_flow(&[1, 2, 3], 7, 1, 1500)
            .into_iter()
            .map(|n| n.id)
            .collect();
        assert_eq!(direct, [1, 2, 3]);

        syms.push(sym(100, "src/hub.rs", "hub", false));
        for k in 101..120 {
            syms.push(sym(k, "src/hub.rs", &format!("leaf_{k}"), false));
            edges.push(call(100, k, 0.98, EdgeProvenance::Extracted));
        }
        let eng_hub = GraphEngine::from_parts(syms, edges);
        assert_eq!(
            eng_hub
                .auto_flow(&[100, 1, 2, 3], 7, 1, 24)
                .into_iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn scip_provenance_edge_is_classified_as_extracted() {
        let syms = vec![
            sym(1, "src/a.rs", "caller", false),
            sym(2, "src/b.rs", "callee", false),
        ];
        let edges = vec![call(1, 2, 0.5, EdgeProvenance::Scip)];
        let eng = GraphEngine::from_parts(syms, edges);
        let callees = eng.callees(1, 1);
        assert_eq!(callees.len(), 1);
        assert_eq!(callees[0].confidence, Some(EdgeConfidence::Extracted));
    }
}
