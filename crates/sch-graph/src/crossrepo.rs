//! Links between projects that each have their own index (a workspace of sibling repositories).
//!
//! Port of the idea behind Auryn's cross-repo linkage (`docs/adr/0004-cross-repo-symbol-resolution.md`,
//! `packages/core/src/auryn/core/linkage.py`, MIT): the half of a contract one repository can
//! only name (an HTTP request, a gRPC client call, a published topic) is recorded when that
//! repository is indexed, and binds once the repository defining the other half is available.
//! The order is local first, then the other repositories (ADR decision 3); a name two
//! repositories define is surfaced as ambiguous and never picked between (decision 6,
//! `reconcile_linkages` L431: more than one canonical definition is "a genuine namespace clash").
//!
//! Auryn does the binding by rewriting nodes of one shared graph. Here every project keeps its
//! own index and nothing of a sibling is stored: the recorded halves already sit in each index
//! (`xlink_fact` and `http_call` hints, routes, contract symbols), so the link is recomputed
//! from them on demand with the existing pure linkers. A sibling that changes is therefore
//! re-resolved by the next query, and a sibling that goes away unlinks.

pub mod plain;

use crate::xlang::{LinkStatus, link_calls};
use crate::xlink::link_facts;
use anyhow::Result;
use sch_core::{EdgeKind, SymbolRecord};
use sch_store::{HttpCallSite, RouteRecord, Store, XlinkFact};
use std::borrow::Borrow;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path};

/// Symbol ids of repository `i` are shifted by `i * ID_STRIDE` so the repositories can be
/// linked as one set. SQLite rowids never get near it.
pub const ID_STRIDE: i64 = 1 << 40;

/// Everything of one project's index that takes part in a cross-repository link.
#[derive(Debug, Clone, Default)]
pub struct RepoData {
    pub name: String,
    pub contracts: Vec<SymbolRecord>,
    pub facts: Vec<XlinkFact>,
    pub calls: Vec<HttpCallSite>,
    pub routes: Vec<RouteRecord>,
    /// Every symbol a link can end at, by its id inside this repository.
    pub symbols: HashMap<i64, SymbolRecord>,
}

impl RepoData {
    pub fn load(name: &str, store: &Store) -> Result<Self> {
        let contracts = store.contract_symbols()?;
        let facts = store.xlink_facts()?;
        let calls = store.http_call_sites()?;
        let routes = store.list_routes(i64::MAX as usize)?;
        let mut ids: Vec<i64> = contracts.iter().map(|s| s.id).collect();
        ids.extend(facts.iter().map(|f| f.src_symbol_id));
        ids.extend(calls.iter().map(|c| c.src_symbol_id));
        for r in &routes {
            ids.push(r.symbol_id);
            ids.extend(r.handler_symbol_id);
        }
        ids.sort_unstable();
        ids.dedup();
        if let Some(bad) = ids.iter().find(|id| !(0..ID_STRIDE).contains(id)) {
            anyhow::bail!(
                "symbol id {bad} is outside 0..{ID_STRIDE}; it would collide with another repository's ids"
            );
        }
        let symbols = store
            .symbols_by_ids(&ids)?
            .into_iter()
            .map(|s| (s.id, s))
            .collect();
        Ok(Self {
            name: name.to_string(),
            contracts,
            facts,
            calls,
            routes,
            symbols,
        })
    }
}

/// One end of a cross-repository link, in the repository that owns it.
#[derive(Debug, Clone, PartialEq)]
pub struct CrossEnd {
    pub repo: String,
    /// 0 is the project the query runs in.
    pub repo_index: usize,
    /// The symbol's id inside its own repository's index.
    pub symbol_id: i64,
    pub name: String,
    /// Relative to the owning repository's root.
    pub path: String,
    pub line: u32,
}

impl CrossEnd {
    pub fn is_local(&self) -> bool {
        self.repo_index == 0
    }

    /// `repo:path:line`.
    pub fn label(&self) -> String {
        format!("{}:{}:{}", self.repo, self.path, self.line)
    }
}

/// What a cross-repository link says: a contract kind a local edge can have too, or a plain
/// reference to a symbol of another repository. The second is no stored edge kind, so it has a
/// name of its own (`plain::SYMBOL_REF`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Contract(EdgeKind),
    SymbolRef,
}

impl LinkKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Contract(kind) => kind.as_str(),
            Self::SymbolRef => plain::SYMBOL_REF,
        }
    }
}

impl From<EdgeKind> for LinkKind {
    fn from(kind: EdgeKind) -> Self {
        Self::Contract(kind)
    }
}

impl std::fmt::Debug for LinkKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Contract(kind) => write!(f, "{kind:?}"),
            Self::SymbolRef => f.write_str("SymbolRef"),
        }
    }
}

/// `from` depends on `to`, as a local edge of the same kind would say.
#[derive(Debug, Clone, PartialEq)]
pub struct CrossLink {
    pub kind: LinkKind,
    pub from: CrossEnd,
    pub to: CrossEnd,
    pub confidence: f64,
    pub subject: String,
}

/// A local fact the other repositories could not settle, with why.
#[derive(Debug, Clone, PartialEq)]
pub struct CrossUnlinked {
    pub kind: LinkKind,
    pub at: CrossEnd,
    pub subject: String,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CrossReport {
    pub links: Vec<CrossLink>,
    pub unlinked: Vec<CrossUnlinked>,
    /// Links not shown because an end is gone from its index or names a path outside its
    /// repository.
    pub dropped: usize,
}

impl CrossReport {
    /// The links with `local_id` (a symbol of the project the query runs in) at either end.
    pub fn links_of(&self, local_id: i64) -> Vec<&CrossLink> {
        self.links
            .iter()
            .filter(|l| {
                (l.from.is_local() && l.from.symbol_id == local_id)
                    || (l.to.is_local() && l.to.symbol_id == local_id)
            })
            .collect()
    }

    pub fn unlinked_of(&self, local_id: i64) -> Vec<&CrossUnlinked> {
        self.unlinked
            .iter()
            .filter(|u| u.at.symbol_id == local_id)
            .collect()
    }
}

/// A path a sibling index may name: relative, no `..`, nothing that could break a line of
/// output. Paths are only displayed, never opened.
pub fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\0', '\n', '\r'])
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn shift(idx: usize, id: i64) -> i64 {
    idx as i64 * ID_STRIDE + id
}

fn split(id: i64) -> (usize, i64) {
    ((id / ID_STRIDE) as usize, id % ID_STRIDE)
}

/// The path the combined set sees: the repository name in front keeps same-named files of two
/// repositories apart (the same-file rules of the linkers) and leaves test-path detection intact.
fn scoped(repo: &str, path: &str) -> String {
    format!("{repo}/{path}")
}

fn end(repos: &[&RepoData], shifted: i64, line: Option<u32>) -> Option<CrossEnd> {
    let (idx, id) = split(shifted);
    let repo = repos.get(idx)?;
    let sym = repo.symbols.get(&id)?;
    if !is_safe_relative_path(&sym.file_path) {
        return None;
    }
    Some(CrossEnd {
        repo: repo.name.clone(),
        repo_index: idx,
        symbol_id: id,
        name: sym.name.clone(),
        path: sym.file_path.clone(),
        line: line.unwrap_or(sym.start_line),
    })
}

type FactKey = (i64, EdgeKind, String);

/// Links `repos[0]` (the project queried) with its siblings. A fact or call that its own
/// repository already links, or finds ambiguous, is left alone; only what stayed unlinked is
/// offered to the other repositories. The repositories are only read, so owned values and
/// shared references (a sibling kept in a cache) both work and none is copied.
pub fn cross_links<R: Borrow<RepoData>>(repos: &[R]) -> CrossReport {
    let mut report = CrossReport::default();
    if repos.len() < 2 {
        return report;
    }
    let repos: Vec<&RepoData> = repos.iter().map(Borrow::borrow).collect();
    link_contracts(&repos, &mut report);
    link_http(&repos, &mut report);
    report
}

fn link_contracts(repos: &[&RepoData], report: &mut CrossReport) {
    let mut contracts = Vec::new();
    let mut facts = Vec::new();
    let mut settled: HashSet<FactKey> = HashSet::new();
    for (idx, repo) in repos.iter().enumerate() {
        for o in link_facts(&repo.contracts, &repo.facts) {
            if o.status != LinkStatus::Unresolved {
                settled.insert((shift(idx, o.src_symbol_id), o.kind, o.subject));
            }
        }
        contracts.extend(repo.contracts.iter().map(|s| SymbolRecord {
            id: shift(idx, s.id),
            parent_id: s.parent_id.map(|p| shift(idx, p)),
            file_path: scoped(&repo.name, &s.file_path),
            ..s.clone()
        }));
        facts.extend(repo.facts.iter().map(|f| XlinkFact {
            src_symbol_id: shift(idx, f.src_symbol_id),
            file_path: scoped(&repo.name, &f.file_path),
            ..f.clone()
        }));
    }
    let mut contract_key: HashMap<i64, (String, String)> = HashMap::new();
    let mut definers: HashMap<(String, String), BTreeSet<usize>> = HashMap::new();
    for c in &contracts {
        let key = (c.kind.clone(), c.name.clone());
        definers
            .entry(key.clone())
            .or_default()
            .insert(split(c.id).0);
        contract_key.insert(c.id, key);
    }
    let mut seen: HashSet<(EdgeKind, i64, i64)> = HashSet::new();
    for o in link_facts(&contracts, &facts) {
        if settled.contains(&(o.src_symbol_id, o.kind, o.subject.clone())) {
            continue;
        }
        match o.status {
            LinkStatus::Resolved => {
                let owner = split(o.src_symbol_id).0;
                // The linkers bind a name several definitions share to the first of them;
                // across repositories that would be a guess, so every definer is counted.
                let defining: HashSet<usize> = o
                    .edges
                    .iter()
                    .flat_map(|e| [e.src_id, e.dst_id])
                    .filter_map(|id| contract_key.get(&id))
                    .flat_map(|key| definers[key].iter().copied())
                    .filter(|r| *r != owner)
                    .collect();
                if defining.len() > 1 {
                    if owner == 0 {
                        let mut names: Vec<&str> = defining
                            .iter()
                            .filter_map(|r| repos.get(*r))
                            .map(|r| r.name.as_str())
                            .collect();
                        names.sort_unstable();
                        match end(repos, o.src_symbol_id, None) {
                            Some(at) => report.unlinked.push(CrossUnlinked {
                                kind: o.kind.into(),
                                at,
                                subject: o.subject.clone(),
                                reason: format!(
                                    "defined in more than one repository: {}",
                                    names.join(", ")
                                ),
                            }),
                            None => report.dropped += 1,
                        }
                    }
                    continue;
                }
                for e in &o.edges {
                    let (from_repo, _) = split(e.src_id);
                    let (to_repo, _) = split(e.dst_id);
                    if from_repo == to_repo || (from_repo != 0 && to_repo != 0) {
                        continue;
                    }
                    if !seen.insert((e.kind, e.src_id, e.dst_id)) {
                        continue;
                    }
                    match (end(repos, e.src_id, None), end(repos, e.dst_id, None)) {
                        (Some(from), Some(to)) => report.links.push(CrossLink {
                            kind: e.kind.into(),
                            from,
                            to,
                            confidence: e.confidence,
                            subject: o.subject.clone(),
                        }),
                        _ => report.dropped += 1,
                    }
                }
            }
            LinkStatus::Ambiguous if split(o.src_symbol_id).0 == 0 => {
                match end(repos, o.src_symbol_id, None) {
                    Some(at) => report.unlinked.push(CrossUnlinked {
                        kind: o.kind.into(),
                        at,
                        subject: o.subject.clone(),
                        reason: o.reason.clone().unwrap_or_default(),
                    }),
                    None => report.dropped += 1,
                }
            }
            _ => {}
        }
    }
}

fn link_http(repos: &[&RepoData], report: &mut CrossReport) {
    let mut pending = Vec::new();
    let mut routes = Vec::new();
    for (idx, repo) in repos.iter().enumerate() {
        let own = link_calls(&repo.calls, &repo.routes);
        pending.extend(
            own.iter()
                .filter(|l| l.status == LinkStatus::Unresolved)
                .map(|l| HttpCallSite {
                    src_symbol_id: shift(idx, l.call.src_symbol_id),
                    file_path: scoped(&repo.name, &l.call.file_path),
                    ..l.call.clone()
                }),
        );
        routes.extend(repo.routes.iter().map(|r| RouteRecord {
            symbol_id: shift(idx, r.symbol_id),
            handler_symbol_id: r.handler_symbol_id.map(|h| shift(idx, h)),
            file_path: scoped(&repo.name, &r.file_path),
            handler_file_path: r.handler_file_path.as_ref().map(|p| scoped(&repo.name, p)),
            ..r.clone()
        }));
    }
    let mut seen: HashSet<(i64, i64)> = HashSet::new();
    for link in link_calls(&pending, &routes) {
        let call_repo = split(link.call.src_symbol_id).0;
        let subject = format!("{} {}", link.call.method, link.call.path);
        match link.status {
            LinkStatus::Unresolved => {}
            LinkStatus::Ambiguous => {
                let touches_local =
                    call_repo == 0 || link.routes.iter().any(|r| split(r.symbol_id).0 == 0);
                if !touches_local {
                    continue;
                }
                let candidates: Vec<String> = link
                    .routes
                    .iter()
                    .filter_map(|r| {
                        end(repos, r.symbol_id, None)
                            .map(|e| format!("{} {} ({})", r.method, r.path, e.label()))
                    })
                    .collect();
                let reason = format!("{subject} fits {}", candidates.join(", "));
                match end(repos, link.call.src_symbol_id, Some(link.call.line)) {
                    Some(at) if call_repo == 0 => report.unlinked.push(CrossUnlinked {
                        kind: EdgeKind::HttpCall.into(),
                        at,
                        subject,
                        reason,
                    }),
                    Some(_) => {}
                    None => report.dropped += 1,
                }
            }
            LinkStatus::Resolved => {
                for route in &link.routes {
                    let route_repo = split(route.symbol_id).0;
                    if route_repo == call_repo || (route_repo != 0 && call_repo != 0) {
                        continue;
                    }
                    let targets = [Some(route.symbol_id), route.handler_symbol_id];
                    for dst in targets.into_iter().flatten() {
                        if !seen.insert((link.call.src_symbol_id, dst)) {
                            continue;
                        }
                        match (
                            end(repos, link.call.src_symbol_id, Some(link.call.line)),
                            end(repos, dst, None),
                        ) {
                            (Some(from), Some(to)) => report.links.push(CrossLink {
                                kind: EdgeKind::HttpCall.into(),
                                from,
                                to,
                                confidence: link.confidence,
                                subject: subject.clone(),
                            }),
                            _ => report.dropped += 1,
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
