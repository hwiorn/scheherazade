//! Cross-language HTTP links: an outbound request found in one language resolved to the route
//! (and through it the handler) that serves it in another.
//!
//! Port of Auryn's HTTP stitch (`packages/http/src/auryn/ingestors/http/stitch.py`, MIT):
//! a call joins every verb-compatible route whose template matches (L180-190); more than one
//! distinct handler makes the link ambiguous (L66-67); a call matching nothing stays an
//! unresolved external call (L68-70); and a resolved call also gets a direct caller -> handler
//! edge so single-direction traversal crosses the seam (`_build_invokes_edges` L103-125).
//! Confidence is graded by how the path matched, which Auryn does not record.

use anyhow::Result;
use sch_core::routes::verb_compatible;
use sch_core::xlang::{MatchGrade, is_external_call, match_segments};
use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, routes::url_segments};
use sch_store::{HttpCallSite, RouteRecord, Store};
use std::collections::HashSet;

/// Every literal segment equal: as sure as a name-resolved edge.
pub const EXACT_CONFIDENCE: f64 = 0.97;
/// A parameter or an opaque base-URL prefix took part in the match.
pub const PARAMETRIZED_CONFIDENCE: f64 = 0.8;
/// Only a catch-all route accepts the path; the least a link can claim.
pub const CATCH_ALL_CONFIDENCE: f64 = 0.3;
/// Several distinct handlers fit; each candidate edge carries this and none is the answer.
pub const AMBIGUOUS_CONFIDENCE: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkStatus {
    /// Exactly one handler (or one route with no nameable handler) serves the call.
    Resolved,
    /// Several distinct handlers match; `routes` lists the candidates.
    Ambiguous,
    /// No route matches: an external call, recorded and never invented a target for.
    Unresolved,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpLink {
    pub call: HttpCallSite,
    pub status: LinkStatus,
    pub confidence: f64,
    pub routes: Vec<RouteRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HttpLinkCounts {
    pub total: usize,
    pub resolved: usize,
    pub ambiguous: usize,
    pub unresolved: usize,
}

/// A test fixture's mock server belongs to its own file; another test file's route is not a
/// target a test client means, and a real service is never in a test file.
fn is_test_path(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    path.contains("/tests/")
        || path.starts_with("tests/")
        || name.contains("_test.")
        || name.contains("_tests.")
        || name.starts_with("test_")
        || name.contains(".test.")
        || name.contains(".spec.")
}

/// Joins each call to the routes that serve it. Paths are split once, not per pair.
pub fn link_calls(calls: &[HttpCallSite], routes: &[RouteRecord]) -> Vec<HttpLink> {
    let route_segments: Vec<Vec<String>> = routes.iter().map(|r| url_segments(&r.path)).collect();
    calls
        .iter()
        .map(|call| {
            let call_segments = url_segments(&call.path);
            let external = is_external_call(&call.path);
            let mut matched: Vec<(&RouteRecord, MatchGrade)> = routes
                .iter()
                .filter(|_| !external)
                .zip(&route_segments)
                .filter(|(r, _)| verb_compatible(&call.method, &r.method))
                .filter_map(|(r, segs)| match_segments(&call_segments, segs).map(|g| (r, g)))
                .collect();
            if matched.iter().any(|(_, g)| *g != MatchGrade::CatchAll) {
                matched.retain(|(_, g)| *g != MatchGrade::CatchAll);
            }
            let own_file: Vec<_> = matched
                .iter()
                .filter(|(r, _)| r.file_path == call.file_path)
                .cloned()
                .collect();
            if !own_file.is_empty() {
                matched = own_file;
            } else if is_test_path(&call.file_path) {
                matched.retain(|(r, _)| !is_test_path(&r.file_path));
            }
            matched.sort_by_key(|(r, g)| (*g, r.symbol_id));
            let mut distinct: HashSet<i64> = HashSet::new();
            for (r, _) in &matched {
                distinct.insert(r.handler_symbol_id.unwrap_or(-r.symbol_id));
            }
            let (status, confidence) = match (matched.first(), distinct.len()) {
                (None, _) => (LinkStatus::Unresolved, 0.0),
                (Some((_, MatchGrade::CatchAll)), _) => {
                    (LinkStatus::Ambiguous, CATCH_ALL_CONFIDENCE)
                }
                (Some((_, grade)), 1) => (
                    LinkStatus::Resolved,
                    match grade {
                        MatchGrade::Exact => EXACT_CONFIDENCE,
                        MatchGrade::Parametrized | MatchGrade::CatchAll => PARAMETRIZED_CONFIDENCE,
                    },
                ),
                (Some(_), _) => (LinkStatus::Ambiguous, AMBIGUOUS_CONFIDENCE),
            };
            HttpLink {
                call: call.clone(),
                status,
                confidence,
                routes: matched.into_iter().map(|(r, _)| r.clone()).collect(),
            }
        })
        .collect()
}

/// All stored call sites linked against all stored routes.
pub fn http_links(store: &Store) -> Result<Vec<HttpLink>> {
    let calls = store.http_call_sites()?;
    if calls.is_empty() {
        return Ok(Vec::new());
    }
    let routes = store.list_routes(i64::MAX as usize)?;
    Ok(link_calls(&calls, &routes))
}

pub fn count_links(links: &[HttpLink]) -> HttpLinkCounts {
    let mut counts = HttpLinkCounts {
        total: links.len(),
        ..HttpLinkCounts::default()
    };
    for l in links {
        match l.status {
            LinkStatus::Resolved => counts.resolved += 1,
            LinkStatus::Ambiguous => counts.ambiguous += 1,
            LinkStatus::Unresolved => counts.unresolved += 1,
        }
    }
    counts
}

/// Call sites that reach `route_id`, ambiguous ones included (their `status` says so).
pub fn http_callers_of_route(store: &Store, route_id: i64) -> Result<Vec<HttpLink>> {
    Ok(http_links(store)?
        .into_iter()
        .filter(|l| l.routes.iter().any(|r| r.symbol_id == route_id))
        .collect())
}

/// Requests made by `symbol_id`, each with the routes it resolves to (none when external).
pub fn routes_called_by(store: &Store, symbol_id: i64) -> Result<Vec<HttpLink>> {
    Ok(http_links(store)?
        .into_iter()
        .filter(|l| l.call.src_symbol_id == symbol_id)
        .collect())
}

/// Replaces the `http_call` edges in `resolved` with the ones the current routes support:
/// caller -> route for every matched route, and caller -> handler for each matched route that
/// bound one. Must run after `routes::apply_routes`, which writes the routes it reads.
pub fn apply_http_links(store: &Store, resolved: &mut Vec<EdgeRecord>) -> Result<HttpLinkCounts> {
    resolved.retain(|e| e.kind != EdgeKind::HttpCall);
    let links = http_links(store)?;
    let mut seen: HashSet<(i64, i64)> = HashSet::new();
    for link in &links {
        let src = link.call.src_symbol_id;
        for route in &link.routes {
            let targets = [Some(route.symbol_id), route.handler_symbol_id];
            for dst in targets.into_iter().flatten().filter(|d| *d != src) {
                if seen.insert((src, dst)) {
                    resolved.push(EdgeRecord {
                        src_id: src,
                        dst_id: dst,
                        kind: EdgeKind::HttpCall,
                        provenance: EdgeProvenance::Extracted,
                        confidence: link.confidence,
                    });
                }
            }
        }
    }
    Ok(count_links(&links))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GraphEngine;
    use sch_store::RouteStatus;

    fn route(id: i64, method: &str, path: &str, handler: Option<i64>) -> RouteRecord {
        RouteRecord {
            symbol_id: id,
            method: method.into(),
            path: path.into(),
            framework: "test".into(),
            file_path: "srv".into(),
            line: 1,
            handler_ref: None,
            handler_symbol_id: handler,
            handler_name: None,
            handler_file_path: None,
            handler_line: None,
            status: RouteStatus::Resolved,
            reason: None,
        }
    }

    fn call(src: i64, method: &str, path: &str) -> HttpCallSite {
        HttpCallSite {
            src_symbol_id: src,
            file_path: "client".into(),
            src_name: "f".into(),
            line: 1,
            method: method.into(),
            path: path.into(),
        }
    }

    fn link(c: HttpCallSite, routes: &[RouteRecord]) -> HttpLink {
        link_calls(&[c], routes).remove(0)
    }

    #[test]
    fn exact_path_is_high_and_parametrized_is_medium() {
        let routes = [
            route(10, "GET", "/api/health", Some(100)),
            route(11, "GET", "/api/users/:id", Some(101)),
        ];
        let exact = link(call(1, "GET", "/api/health"), &routes);
        assert_eq!(
            (exact.status, exact.confidence),
            (LinkStatus::Resolved, EXACT_CONFIDENCE)
        );
        let param = link(call(1, "GET", "/api/users/{param}"), &routes);
        assert_eq!(param.status, LinkStatus::Resolved);
        assert_eq!(param.confidence, PARAMETRIZED_CONFIDENCE);
        assert_eq!(param.routes[0].symbol_id, 11);
    }

    #[test]
    fn verb_must_be_compatible_and_any_matches() {
        let routes = [
            route(10, "POST", "/api/orders", Some(100)),
            route(11, "ANY", "/api/ping", Some(101)),
        ];
        assert_eq!(
            link(call(1, "GET", "/api/orders"), &routes).status,
            LinkStatus::Unresolved
        );
        assert_eq!(
            link(call(1, "POST", "/api/orders"), &routes).status,
            LinkStatus::Resolved
        );
        assert_eq!(
            link(call(1, "DELETE", "/api/ping"), &routes).status,
            LinkStatus::Resolved
        );
        assert_eq!(
            link(call(1, "ANY", "/api/orders"), &routes).status,
            LinkStatus::Resolved
        );
    }

    #[test]
    fn distinct_handlers_make_it_ambiguous_with_every_candidate() {
        let routes = [
            route(10, "GET", "/users/me", Some(100)),
            route(11, "GET", "/users/:id", Some(101)),
        ];
        let l = link(call(1, "GET", "/users/me"), &routes);
        assert_eq!(
            (l.status, l.confidence),
            (LinkStatus::Ambiguous, AMBIGUOUS_CONFIDENCE)
        );
        assert_eq!(l.routes.len(), 2);
    }

    #[test]
    fn one_handler_behind_two_routes_stays_resolved() {
        let routes = [
            route(10, "GET", "/a/:id", Some(100)),
            route(11, "ANY", "/a/:id", Some(100)),
        ];
        assert_eq!(
            link(call(1, "GET", "/a/{param}"), &routes).status,
            LinkStatus::Resolved
        );
    }

    #[test]
    fn two_routes_without_a_handler_are_not_merged() {
        let routes = [route(10, "GET", "/a", None), route(11, "GET", "/a", None)];
        assert_eq!(
            link(call(1, "GET", "/a"), &routes).status,
            LinkStatus::Ambiguous
        );
    }

    #[test]
    fn catch_all_is_a_fallback_and_never_a_resolved_link() {
        let routes = [route(10, "GET", "/{*path}", Some(100))];
        let l = link(call(1, "GET", "/stream"), &routes);
        assert_eq!(
            (l.status, l.confidence),
            (LinkStatus::Ambiguous, CATCH_ALL_CONFIDENCE)
        );
        let with_real = [
            route(10, "GET", "/{*path}", Some(100)),
            route(11, "GET", "/stream", Some(101)),
        ];
        let l = link(call(1, "GET", "/stream"), &with_real);
        assert_eq!((l.status, l.routes.len()), (LinkStatus::Resolved, 1));
    }

    #[test]
    fn a_route_in_the_callers_own_file_wins_and_test_clients_skip_other_test_files() {
        let mut own = route(10, "GET", "/x", Some(100));
        own.file_path = "client".into();
        let other = route(11, "GET", "/x", Some(101));
        assert_eq!(
            link(call(1, "GET", "/x"), &[own, other]).routes[0].symbol_id,
            10
        );
        let mut test_call = call(1, "GET", "/x");
        test_call.file_path = "src/a_tests.rs".into();
        let mut mock = route(12, "GET", "/x", Some(102));
        mock.file_path = "src/b_tests.rs".into();
        assert_eq!(
            link(test_call.clone(), &[mock]).status,
            LinkStatus::Unresolved
        );
        let real = route(13, "GET", "/x", Some(103));
        assert_eq!(link(test_call, &[real]).status, LinkStatus::Resolved);
    }

    #[test]
    fn a_call_to_a_literal_external_host_never_matches_a_local_route() {
        let routes = [route(10, "GET", "/v1/models", Some(100))];
        let l = link(call(1, "GET", "https://api.example.com/v1/models"), &routes);
        assert_eq!(l.status, LinkStatus::Unresolved);
    }

    #[test]
    fn no_match_is_unresolved_with_no_target() {
        let l = link(
            call(1, "GET", "/external/thing"),
            &[route(10, "GET", "/api/x", Some(100))],
        );
        assert_eq!((l.status, l.confidence), (LinkStatus::Unresolved, 0.0));
        assert!(l.routes.is_empty());
    }

    #[test]
    fn callers_traversal_crosses_the_http_edge_to_the_handler() {
        use sch_core::SymbolRecord;
        let mk = |id: i64, name: &str, kind: &str| SymbolRecord {
            id,
            file_id: id,
            file_path: format!("f{id}"),
            name: name.into(),
            fqname: name.into(),
            kind: kind.into(),
            signature: String::new(),
            start_line: 1,
            end_line: 1,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        };
        let syms = vec![
            mk(1, "loadUser", "function"),
            mk(10, "GET /u", "route"),
            mk(100, "show", "function"),
        ];
        let edge = |s, d, k, c| EdgeRecord {
            src_id: s,
            dst_id: d,
            kind: k,
            provenance: EdgeProvenance::Extracted,
            confidence: c,
        };
        let eng = GraphEngine::from_parts(
            syms,
            vec![
                edge(1, 100, EdgeKind::HttpCall, 0.97),
                edge(10, 100, EdgeKind::Route, 1.0),
            ],
        );
        let names: Vec<String> = eng.callers(100, 1).into_iter().map(|n| n.name).collect();
        assert!(names.contains(&"loadUser".to_string()), "{names:?}");
    }
}
