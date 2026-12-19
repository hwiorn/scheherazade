//! Cross-language contract links beyond HTTP: pairs the per-file facts extraction stored
//! (`sch_store::XlinkFact`) with the contract symbols (`table`, `rpc`, `graphql_field`) and writes
//! one edge kind per contract. Same discipline as the HTTP links: matching is by exact name, a
//! match that could mean several targets stays unlinked with the reason, and every edge carries
//! the confidence of how it was matched.

use crate::xlang::LinkStatus;
use anyhow::Result;
use sch_core::xlink::{FAMILY_ORM_MODEL, TABLE_KIND};
use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, SymbolRecord};
use sch_store::{Store, XlinkFact};
use std::collections::{BTreeSet, HashSet};

/// A model whose `__tablename__` equals a table name character for character.
pub const ORM_EXACT_CONFIDENCE: f64 = 0.95;
/// A model whose table name equals one only when case is ignored (Auryn's lenient fold for a
/// dialect it does not know, `packages/orm/.../stitch.py` L124-162).
pub const ORM_FOLDED_CONFIDENCE: f64 = 0.7;

/// What became of one fact.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub kind: EdgeKind,
    pub src_symbol_id: i64,
    pub file_path: String,
    /// Human description of the fact: `model User -> table users`.
    pub subject: String,
    pub status: LinkStatus,
    /// Why nothing was linked; `None` for a resolved link.
    pub reason: Option<String>,
    pub confidence: f64,
    pub edges: Vec<EdgeRecord>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct XlinkCounts {
    pub total: usize,
    pub resolved: usize,
    pub ambiguous: usize,
    pub unresolved: usize,
}

pub fn count_outcomes(outcomes: &[Outcome]) -> XlinkCounts {
    let mut c = XlinkCounts {
        total: outcomes.len(),
        ..Default::default()
    };
    for o in outcomes {
        match o.status {
            LinkStatus::Resolved => c.resolved += 1,
            LinkStatus::Ambiguous => c.ambiguous += 1,
            LinkStatus::Unresolved => c.unresolved += 1,
        }
    }
    c
}

fn is_xlink_edge(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::OrmMap | EdgeKind::GrpcLink | EdgeKind::GraphqlLink | EdgeKind::EventLink
    )
}

fn edge(
    src: i64,
    dst: i64,
    kind: EdgeKind,
    provenance: EdgeProvenance,
    confidence: f64,
) -> EdgeRecord {
    EdgeRecord {
        src_id: src,
        dst_id: dst,
        kind,
        provenance,
        confidence,
    }
}

fn outcome(
    fact: &XlinkFact,
    kind: EdgeKind,
    subject: String,
    status: LinkStatus,
    reason: Option<String>,
    confidence: f64,
    edges: Vec<EdgeRecord>,
) -> Outcome {
    Outcome {
        kind,
        src_symbol_id: fact.src_symbol_id,
        file_path: fact.file_path.clone(),
        subject,
        status,
        reason,
        confidence,
        edges,
    }
}

/// Pairs every fact with the contract symbols in `syms`.
pub fn link_facts(syms: &[SymbolRecord], facts: &[XlinkFact]) -> Vec<Outcome> {
    let mut out = Vec::new();
    let tables: Vec<&SymbolRecord> = syms.iter().filter(|s| s.kind == TABLE_KIND).collect();
    for fact in facts {
        if fact.family == FAMILY_ORM_MODEL {
            out.extend(link_orm(fact, &tables));
        }
    }
    out
}

/// The part of `schema.table` after the last dot.
fn bare_table(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// Port of Auryn's ORM stitch table matching (`packages/orm/.../stitch.py` L124-162): an exact
/// name wins, a case-insensitive hit counts only when nothing matches exactly. Unlike Auryn,
/// which links a name found in two schemas to both, a name that is more than one table
/// (`a.accounts`, `b.accounts`) stays unlinked: the model does not say which schema it means.
fn link_orm(fact: &XlinkFact, tables: &[&SymbolRecord]) -> Option<Outcome> {
    let wanted = fact.parts.first()?;
    let subject = format!("model {} -> table {wanted}", fact.src_name);
    let exact: Vec<&&SymbolRecord> = tables
        .iter()
        .filter(|t| t.name == *wanted || bare_table(&t.name) == wanted)
        .collect();
    let (candidates, confidence, provenance) = if exact.is_empty() {
        let folded: Vec<&&SymbolRecord> = tables
            .iter()
            .filter(|t| bare_table(&t.name).eq_ignore_ascii_case(wanted))
            .collect();
        (folded, ORM_FOLDED_CONFIDENCE, EdgeProvenance::Inferred)
    } else {
        (exact, ORM_EXACT_CONFIDENCE, EdgeProvenance::Extracted)
    };
    let distinct: BTreeSet<&str> = candidates.iter().map(|t| t.name.as_str()).collect();
    let (status, reason) = match distinct.len() {
        0 => (
            LinkStatus::Unresolved,
            Some(format!("no CREATE TABLE named {wanted}")),
        ),
        1 => (LinkStatus::Resolved, None),
        _ => (
            LinkStatus::Ambiguous,
            Some(format!(
                "table {wanted} is defined as {}",
                distinct.into_iter().collect::<Vec<_>>().join(", ")
            )),
        ),
    };
    let edges = if status == LinkStatus::Resolved {
        candidates
            .iter()
            .map(|t| {
                edge(
                    fact.src_symbol_id,
                    t.id,
                    EdgeKind::OrmMap,
                    provenance,
                    confidence,
                )
            })
            .collect()
    } else {
        Vec::new()
    };
    let confidence = if status == LinkStatus::Resolved {
        confidence
    } else {
        0.0
    };
    Some(outcome(
        fact,
        EdgeKind::OrmMap,
        subject,
        status,
        reason,
        confidence,
        edges,
    ))
}

/// Every fact's outcome for the stored index, in a stable order.
pub fn xlink_outcomes(store: &Store, syms: &[SymbolRecord]) -> Result<Vec<Outcome>> {
    Ok(link_facts(syms, &store.xlink_facts()?))
}

/// Replaces the contract-link edges in `resolved` with the ones the current facts support.
pub fn apply_xlinks(
    store: &Store,
    syms: &[SymbolRecord],
    resolved: &mut Vec<EdgeRecord>,
) -> Result<XlinkCounts> {
    resolved.retain(|e| !is_xlink_edge(e.kind));
    let outcomes = xlink_outcomes(store, syms)?;
    let mut seen: HashSet<(i64, i64, EdgeKind)> = HashSet::new();
    for e in outcomes.iter().flat_map(|o| &o.edges) {
        if e.src_id != e.dst_id && seen.insert((e.src_id, e.dst_id, e.kind)) {
            resolved.push(e.clone());
        }
    }
    Ok(count_outcomes(&outcomes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(id: i64, name: &str, kind: &str, file: &str) -> SymbolRecord {
        SymbolRecord {
            id,
            file_id: 1,
            file_path: file.into(),
            name: name.into(),
            fqname: format!("{file}::{name}"),
            kind: kind.into(),
            signature: String::new(),
            start_line: 1,
            end_line: 1,
            byte_start: 0,
            byte_end: 100,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    fn fact(id: i64, name: &str, family: &str, parts: &[&str]) -> XlinkFact {
        XlinkFact {
            src_symbol_id: id,
            file_path: "m.py".into(),
            src_name: name.into(),
            family: family.into(),
            parts: parts.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn orm(tables: &[(i64, &str)], wanted: &str) -> Outcome {
        let syms: Vec<SymbolRecord> = tables
            .iter()
            .map(|(id, n)| sym(*id, n, TABLE_KIND, "s.sql"))
            .collect();
        link_facts(&syms, &[fact(100, "User", FAMILY_ORM_MODEL, &[wanted])]).remove(0)
    }

    #[test]
    fn orm_exact_name_links_with_extracted_provenance() {
        let o = orm(&[(1, "users"), (2, "orders")], "users");
        assert_eq!(o.status, LinkStatus::Resolved);
        assert_eq!(o.edges.len(), 1);
        assert_eq!(o.edges[0].dst_id, 1);
        assert_eq!(o.edges[0].kind, EdgeKind::OrmMap);
        assert_eq!(o.edges[0].provenance, EdgeProvenance::Extracted);
        assert_eq!(o.confidence, ORM_EXACT_CONFIDENCE);
    }

    #[test]
    fn orm_case_fold_is_inferred_and_only_without_an_exact_hit() {
        let o = orm(&[(1, "Users")], "users");
        assert_eq!(o.edges[0].provenance, EdgeProvenance::Inferred);
        assert_eq!(o.confidence, ORM_FOLDED_CONFIDENCE);
        let o = orm(&[(1, "Users"), (2, "users")], "users");
        assert_eq!(o.edges.len(), 1);
        assert_eq!(o.edges[0].dst_id, 2);
    }

    #[test]
    fn orm_look_alike_name_is_unresolved_with_a_reason() {
        let o = orm(&[(1, "users")], "user");
        assert_eq!(o.status, LinkStatus::Unresolved);
        assert!(o.edges.is_empty());
        assert!(o.reason.unwrap().contains("user"));
    }

    #[test]
    fn orm_same_table_in_two_schemas_is_ambiguous_but_a_qualified_name_picks_one() {
        let o = orm(&[(1, "a.accounts"), (2, "b.accounts")], "accounts");
        assert_eq!(o.status, LinkStatus::Ambiguous);
        assert!(o.edges.is_empty());
        assert!(o.reason.unwrap().contains("a.accounts, b.accounts"));
        let o = orm(&[(1, "a.accounts"), (2, "b.accounts")], "b.accounts");
        assert_eq!(o.status, LinkStatus::Resolved);
        assert_eq!(o.edges[0].dst_id, 2);
    }

    #[test]
    fn orm_table_defined_in_two_files_under_one_name_links_every_definition() {
        let o = orm(&[(1, "users"), (2, "users")], "users");
        assert_eq!(o.status, LinkStatus::Resolved);
        assert_eq!(o.edges.len(), 2);
    }
}
