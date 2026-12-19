//! Cross-language contract links beyond HTTP: pairs the per-file facts extraction stored
//! (`sch_store::XlinkFact`) with the contract symbols (`table`, `rpc`, `graphql_field`) and writes
//! one edge kind per contract. Same discipline as the HTTP links: matching is by exact name, a
//! match that could mean several targets stays unlinked with the reason, and every edge carries
//! the confidence of how it was matched.

use crate::xlang::LinkStatus;
use anyhow::Result;
use sch_core::xlink::{
    FAMILY_EVENT_PUBLISH, FAMILY_EVENT_SUBSCRIBE, FAMILY_GRAPHQL_OP, FAMILY_GRAPHQL_RESOLVER,
    FAMILY_GRPC_CLIENT, FAMILY_GRPC_MEMBER, FAMILY_GRPC_REGISTRATION, FAMILY_GRPC_SERVER,
    FAMILY_ORM_MODEL, GRAPHQL_FIELD_KIND, GRAPHQL_MODE_CONVENTION, RPC_KIND, TABLE_KIND,
    normalize_rpc_method, service_candidates, service_in_descriptor,
};
use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, SymbolRecord};
use sch_store::{Store, XlinkFact};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A model whose `__tablename__` equals a table name character for character.
pub const ORM_EXACT_CONFIDENCE: f64 = 0.95;
/// A model whose table name equals one only when case is ignored (Auryn's lenient fold for a
/// dialect it does not know, `packages/orm/.../stitch.py` L124-162).
pub const ORM_FOLDED_CONFIDENCE: f64 = 0.7;
/// A gRPC link where the method is spelled exactly as in the `.proto`.
pub const GRPC_EXACT_CONFIDENCE: f64 = 0.9;
/// An operation or explicitly named resolver whose root coordinate is a schema field.
pub const GRAPHQL_EXACT_CONFIDENCE: f64 = 0.9;
/// A resolver found by class and method naming convention.
pub const GRAPHQL_CONVENTION_CONFIDENCE: f64 = 0.8;
/// A subscriber whose topic literal equals a publisher's.
pub const EVENT_CONFIDENCE: f64 = 0.85;
/// A topic published or subscribed from more call sites than this names nothing in particular
/// (`"data"`, `"message"`): the match is reported ambiguous instead of linking everything.
pub const EVENT_MAX_FANOUT: usize = 16;
/// A gRPC link where only the spelling convention differs (`say_hello` for `SayHello`).
pub const GRPC_NORMALIZED_CONFIDENCE: f64 = 0.8;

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
    out.extend(link_grpc(syms, facts));
    out.extend(link_graphql(syms, facts));
    out.extend(link_events(facts));
    out
}

/// One `rpc` symbol, `pkg.Service/Method`, taken apart.
struct Rpc<'a> {
    sym: &'a SymbolRecord,
    /// `pkg.Service`
    service: &'a str,
    /// `Service`
    short: &'a str,
    method: &'a str,
}

fn parse_rpc(sym: &SymbolRecord) -> Option<Rpc<'_>> {
    let (service, method) = sym.name.split_once('/')?;
    let short = service.rsplit('.').next().unwrap_or(service);
    Some(Rpc {
        sym,
        service,
        short,
        method,
    })
}

/// The facts that call one name from one client function, with the rpcs the name could mean.
type Called<'a> = (&'a XlinkFact, Vec<(&'a str, &'a Rpc<'a>)>);

fn grpc_confidence(written: &str, method: &str) -> (f64, EdgeProvenance) {
    if written == method {
        (GRPC_EXACT_CONFIDENCE, EdgeProvenance::Extracted)
    } else {
        (GRPC_NORMALIZED_CONFIDENCE, EdgeProvenance::Inferred)
    }
}

/// Port of Auryn's gRPC stitch (`packages/grpc/.../stitch.py`): a handler is bound through the
/// service its base names (`_stitch_servers` L180-290) and a client through the service its
/// stub names (`_stitch_clients` L293-325), methods compared in the normalised spelling
/// (`_norm_method` L386-390). Auryn links a service name found in two packages to both; here
/// such a link stays unresolved, the code does not say which package it means.
fn link_grpc(syms: &[SymbolRecord], facts: &[XlinkFact]) -> Vec<Outcome> {
    let rpcs: Vec<Rpc<'_>> = syms
        .iter()
        .filter(|s| s.kind == RPC_KIND)
        .filter_map(parse_rpc)
        .collect();
    if rpcs.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // rpc symbol id -> handlers bound to it, with the confidence of each binding.
    let mut handlers: HashMap<i64, Vec<(i64, f64)>> = HashMap::new();
    for fact in facts.iter().filter(|f| f.family == FAMILY_GRPC_SERVER) {
        let Some(base) = fact.parts.first() else {
            continue;
        };
        let wanted = normalize_rpc_method(&fact.src_name);
        let Some(candidates) = service_candidates(base)
            .into_iter()
            .map(|c| {
                rpcs.iter()
                    .filter(|r| r.short == c && normalize_rpc_method(r.method) == wanted)
                    .collect::<Vec<_>>()
            })
            .find(|m| !m.is_empty())
        else {
            continue;
        };
        let services: BTreeSet<&str> = candidates.iter().map(|r| r.service).collect();
        let subject = format!("handler {} of {base}", fact.src_name);
        if services.len() > 1 {
            out.push(outcome(
                fact,
                EdgeKind::GrpcLink,
                subject,
                LinkStatus::Ambiguous,
                Some(format!(
                    "service is defined as {}",
                    services.into_iter().collect::<Vec<_>>().join(", ")
                )),
                0.0,
                Vec::new(),
            ));
            continue;
        }
        let rpc = candidates[0];
        let (confidence, provenance) = grpc_confidence(&fact.src_name, rpc.method);
        handlers
            .entry(rpc.sym.id)
            .or_default()
            .push((fact.src_symbol_id, confidence));
        out.push(outcome(
            fact,
            EdgeKind::GrpcLink,
            subject,
            LinkStatus::Resolved,
            None,
            confidence,
            vec![edge(
                rpc.sym.id,
                fact.src_symbol_id,
                EdgeKind::GrpcLink,
                provenance,
                confidence,
            )],
        ));
    }
    out.extend(link_method_sets(&rpcs, facts, &mut handlers));
    out.extend(link_registrations(&rpcs, facts, &mut handlers));
    // One outcome per (client function, called name): the same name reaching two stubs of
    // different packages cannot be told apart.
    let mut calls: BTreeMap<(i64, &str), Called<'_>> = BTreeMap::new();
    for fact in facts.iter().filter(|f| f.family == FAMILY_GRPC_CLIENT) {
        let Some((service, called)) = fact.parts.split_first() else {
            continue;
        };
        for name in called {
            let wanted = normalize_rpc_method(name);
            let hits: Vec<(&str, &Rpc<'_>)> = rpcs
                .iter()
                .filter(|r| r.short == service && normalize_rpc_method(r.method) == wanted)
                .map(|r| (name.as_str(), r))
                .collect();
            if hits.is_empty() {
                continue;
            }
            calls
                .entry((fact.src_symbol_id, name.as_str()))
                .or_insert_with(|| (fact, Vec::new()))
                .1
                .extend(hits);
        }
    }
    for ((client, name), (fact, hits)) in calls {
        let services: BTreeSet<&str> = hits.iter().map(|(_, r)| r.service).collect();
        let subject = format!("client {} calls {name}", fact.src_name);
        if services.len() > 1 {
            out.push(outcome(
                fact,
                EdgeKind::GrpcLink,
                subject,
                LinkStatus::Ambiguous,
                Some(format!(
                    "{name} is an rpc of {}",
                    services.into_iter().collect::<Vec<_>>().join(", ")
                )),
                0.0,
                Vec::new(),
            ));
            continue;
        }
        let (written, rpc) = hits[0];
        let (confidence, provenance) = grpc_confidence(written, rpc.method);
        let mut edges = vec![edge(
            client,
            rpc.sym.id,
            EdgeKind::GrpcLink,
            provenance,
            confidence,
        )];
        for (handler, handler_conf) in handlers.get(&rpc.sym.id).into_iter().flatten() {
            edges.push(edge(
                client,
                *handler,
                EdgeKind::GrpcLink,
                provenance,
                confidence.min(*handler_conf),
            ));
        }
        out.push(outcome(
            fact,
            EdgeKind::GrpcLink,
            subject,
            LinkStatus::Resolved,
            None,
            confidence,
            edges,
        ));
    }
    out
}

/// The part of `schema.table` after the last dot.
/// Port of Auryn's method-set fallback (`_stitch_servers` L274-281, `_build_contract` L139): a
/// concrete type that defines, in the normalised spelling, every rpc of a service with at least
/// two rpcs implements it, whatever it inherits. A method already bound to the rpc through its
/// base (`handlers`) is not linked twice. Auryn links a service name found in two packages to
/// both; here such a type is ambiguous, as for a base.
fn link_method_sets(
    rpcs: &[Rpc<'_>],
    facts: &[XlinkFact],
    handlers: &mut HashMap<i64, Vec<(i64, f64)>>,
) -> Vec<Outcome> {
    // service -> its rpcs by normalised method; only services with two or more count.
    let mut services: BTreeMap<&str, BTreeMap<String, &Rpc<'_>>> = BTreeMap::new();
    for rpc in rpcs {
        services
            .entry(rpc.service)
            .or_default()
            .insert(normalize_rpc_method(rpc.method), rpc);
    }
    services.retain(|_, methods| methods.len() >= 2);
    if services.is_empty() {
        return Vec::new();
    }
    // (file, type) -> the member facts of that type.
    let mut types: BTreeMap<(&str, &str), Vec<&XlinkFact>> = BTreeMap::new();
    for fact in facts.iter().filter(|f| f.family == FAMILY_GRPC_MEMBER) {
        if let Some(ty) = fact.parts.first() {
            types
                .entry((fact.file_path.as_str(), ty.as_str()))
                .or_default()
                .push(fact);
        }
    }
    let mut out = Vec::new();
    for ((_, ty), members) in types {
        let defined: BTreeSet<String> = members
            .iter()
            .map(|m| normalize_rpc_method(&m.src_name))
            .collect();
        let mut matched: BTreeMap<&str, Vec<&BTreeMap<String, &Rpc<'_>>>> = BTreeMap::new();
        for methods in services.values() {
            if methods.keys().all(|m| defined.contains(m)) {
                let short = methods.values().next().map_or("", |r| r.short);
                matched.entry(short).or_default().push(methods);
            }
        }
        for (short, candidates) in matched {
            if candidates.len() > 1 {
                let names: BTreeSet<&str> = candidates
                    .iter()
                    .filter_map(|m| m.values().next().map(|r| r.service))
                    .collect();
                out.push(outcome(
                    members[0],
                    EdgeKind::GrpcLink,
                    format!("type {ty} implements {short}"),
                    LinkStatus::Ambiguous,
                    Some(format!(
                        "service is defined as {}",
                        names.into_iter().collect::<Vec<_>>().join(", ")
                    )),
                    0.0,
                    Vec::new(),
                ));
                continue;
            }
            for member in &members {
                let Some(rpc) = candidates[0].get(&normalize_rpc_method(&member.src_name)) else {
                    continue;
                };
                let bound = handlers.entry(rpc.sym.id).or_default();
                if bound.iter().any(|(h, _)| *h == member.src_symbol_id) {
                    continue;
                }
                let (confidence, provenance) = grpc_confidence(&member.src_name, rpc.method);
                bound.push((member.src_symbol_id, confidence));
                out.push(outcome(
                    member,
                    EdgeKind::GrpcLink,
                    format!("handler {} of {ty} by method set", member.src_name),
                    LinkStatus::Resolved,
                    None,
                    confidence,
                    vec![edge(
                        rpc.sym.id,
                        member.src_symbol_id,
                        EdgeKind::GrpcLink,
                        provenance,
                        confidence,
                    )],
                ));
            }
        }
    }
    out
}

/// Port of Auryn's `_stitch_registrations` (`stitch.py` L328-355): a handler wired by
/// `server.addService(pkg.Foo.service, {bar: handler})` implements the rpc `Foo.bar`. The
/// service is read out of the descriptor (`service_in_descriptor`), the method key compared in
/// the normalised spelling. A service defined in two packages is ambiguous, as for a base.
fn link_registrations(
    rpcs: &[Rpc<'_>],
    facts: &[XlinkFact],
    handlers: &mut HashMap<i64, Vec<(i64, f64)>>,
) -> Vec<Outcome> {
    let known = |name: &str| rpcs.iter().any(|r| r.short.to_lowercase() == name);
    let mut out = Vec::new();
    for fact in facts
        .iter()
        .filter(|f| f.family == FAMILY_GRPC_REGISTRATION)
    {
        let [target, binding] = fact.parts.as_slice() else {
            continue;
        };
        let Some(service) = service_in_descriptor(target, &known) else {
            continue;
        };
        let wanted = normalize_rpc_method(binding);
        let hits: Vec<&Rpc<'_>> = rpcs
            .iter()
            .filter(|r| {
                r.short.to_lowercase() == service && normalize_rpc_method(r.method) == wanted
            })
            .collect();
        if hits.is_empty() {
            continue;
        }
        let subject = format!(
            "handler {} registered as {binding} of {target}",
            fact.src_name
        );
        let services: BTreeSet<&str> = hits.iter().map(|r| r.service).collect();
        if services.len() > 1 {
            out.push(outcome(
                fact,
                EdgeKind::GrpcLink,
                subject,
                LinkStatus::Ambiguous,
                Some(format!(
                    "service is defined as {}",
                    services.into_iter().collect::<Vec<_>>().join(", ")
                )),
                0.0,
                Vec::new(),
            ));
            continue;
        }
        let rpc = hits[0];
        let bound = handlers.entry(rpc.sym.id).or_default();
        if bound.iter().any(|(h, _)| *h == fact.src_symbol_id) {
            continue;
        }
        let (confidence, provenance) = grpc_confidence(binding, rpc.method);
        bound.push((fact.src_symbol_id, confidence));
        out.push(outcome(
            fact,
            EdgeKind::GrpcLink,
            subject,
            LinkStatus::Resolved,
            None,
            confidence,
            vec![edge(
                rpc.sym.id,
                fact.src_symbol_id,
                EdgeKind::GrpcLink,
                provenance,
                confidence,
            )],
        ));
    }
    out
}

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

/// Port of Auryn's GraphQL stitch (`packages/graphql/.../stitch.py`): an operation reaches the
/// schema root field it selects (`_client_edges` L485-496, exact and case-sensitive, only when
/// the schema declares the field), a resolver reaches the field it implements
/// (`_resolver_*_edges` L554-690; naming conventions only when the field exists), and an
/// operation reaches the resolver through the field (`_build_invokes_edges` L803-816). With two
/// resolvers for one field the operation-to-resolver link is ambiguous and is not written.
fn link_graphql(syms: &[SymbolRecord], facts: &[XlinkFact]) -> Vec<Outcome> {
    let mut fields: HashMap<&str, Vec<&SymbolRecord>> = HashMap::new();
    for s in syms.iter().filter(|s| s.kind == GRAPHQL_FIELD_KIND) {
        fields.entry(s.name.as_str()).or_default().push(s);
    }
    if fields.is_empty() {
        return Vec::new();
    }
    let mut folded: HashMap<String, Vec<&str>> = HashMap::new();
    for name in fields.keys() {
        folded.entry(name.to_lowercase()).or_default().push(name);
    }
    let mut out = Vec::new();
    // coordinate -> resolver symbol ids with their confidence
    let mut resolvers: HashMap<String, Vec<(i64, f64, EdgeProvenance)>> = HashMap::new();
    for fact in facts.iter().filter(|f| f.family == FAMILY_GRAPHQL_RESOLVER) {
        let [mode, root, candidates @ ..] = fact.parts.as_slice() else {
            continue;
        };
        let convention = mode == GRAPHQL_MODE_CONVENTION;
        // A convention also finds a field that differs in case (`get_convention`, stitch.py
        // L311-312: Go's `Todos` for `todos`), as long as exactly one does.
        let Some(field) = candidates.iter().find_map(|c| {
            let exact = format!("{root}.{c}");
            if fields.contains_key(exact.as_str()) {
                return Some(c.clone());
            }
            match folded.get(exact.to_lowercase().as_str()).map(Vec::as_slice) {
                Some([only]) if convention => {
                    only.strip_prefix(&format!("{root}.")).map(String::from)
                }
                _ => None,
            }
        }) else {
            if !convention {
                let wanted = candidates.first().map_or("", String::as_str);
                out.push(outcome(
                    fact,
                    EdgeKind::GraphqlLink,
                    format!("resolver {} of {root}.{wanted}", fact.src_name),
                    LinkStatus::Unresolved,
                    Some(format!("the schema declares no {root}.{wanted}")),
                    0.0,
                    Vec::new(),
                ));
            }
            continue;
        };
        let coordinate = format!("{root}.{field}");
        let (confidence, provenance) = if convention {
            (GRAPHQL_CONVENTION_CONFIDENCE, EdgeProvenance::Inferred)
        } else {
            (GRAPHQL_EXACT_CONFIDENCE, EdgeProvenance::Extracted)
        };
        let edges: Vec<EdgeRecord> = fields[coordinate.as_str()]
            .iter()
            .map(|f| {
                edge(
                    f.id,
                    fact.src_symbol_id,
                    EdgeKind::GraphqlLink,
                    provenance,
                    confidence,
                )
            })
            .collect();
        resolvers.entry(coordinate.clone()).or_default().push((
            fact.src_symbol_id,
            confidence,
            provenance,
        ));
        out.push(outcome(
            fact,
            EdgeKind::GraphqlLink,
            format!("resolver {} of {coordinate}", fact.src_name),
            LinkStatus::Resolved,
            None,
            confidence,
            edges,
        ));
    }
    for fact in facts.iter().filter(|f| f.family == FAMILY_GRAPHQL_OP) {
        let [root, field] = fact.parts.as_slice() else {
            continue;
        };
        let coordinate = format!("{root}.{field}");
        let subject = format!("operation {} selects {coordinate}", fact.src_name);
        let Some(targets) = fields.get(coordinate.as_str()) else {
            out.push(outcome(
                fact,
                EdgeKind::GraphqlLink,
                subject,
                LinkStatus::Unresolved,
                Some(format!("the schema declares no {coordinate}")),
                0.0,
                Vec::new(),
            ));
            continue;
        };
        let mut edges: Vec<EdgeRecord> = targets
            .iter()
            .map(|t| {
                edge(
                    fact.src_symbol_id,
                    t.id,
                    EdgeKind::GraphqlLink,
                    EdgeProvenance::Extracted,
                    GRAPHQL_EXACT_CONFIDENCE,
                )
            })
            .collect();
        let bound = resolvers.get(&coordinate).map(Vec::as_slice).unwrap_or(&[]);
        match bound {
            [] => {}
            [(resolver, conf, provenance)] => edges.push(edge(
                fact.src_symbol_id,
                *resolver,
                EdgeKind::GraphqlLink,
                *provenance,
                GRAPHQL_EXACT_CONFIDENCE.min(*conf),
            )),
            many => out.push(outcome(
                fact,
                EdgeKind::GraphqlLink,
                format!(
                    "operation {} reaches a resolver of {coordinate}",
                    fact.src_name
                ),
                LinkStatus::Ambiguous,
                Some(format!("{} resolvers implement {coordinate}", many.len())),
                0.0,
                Vec::new(),
            )),
        }
        out.push(outcome(
            fact,
            EdgeKind::GraphqlLink,
            subject,
            LinkStatus::Resolved,
            None,
            GRAPHQL_EXACT_CONFIDENCE,
            edges,
        ));
    }
    out
}

/// Port of Auryn's events seam (`packages/events/.../stitch.py` L313-340): publisher and
/// subscriber meet on the literal topic name, one subscriber to every publisher of it. The edge
/// runs subscriber -> publisher, like a call from the dependent to what it depends on, so an
/// impact query on a publisher reaches its subscribers. Two differences from Auryn, both found
/// by running it on real code: a publisher and subscriber in the same file are not linked (an
/// in-process bus and the tests of it publish and subscribe side by side, which says nothing
/// about two components), and a topic past [`EVENT_MAX_FANOUT`] on either side stays unlinked.
fn link_events(facts: &[XlinkFact]) -> Vec<Outcome> {
    let mut by_topic: BTreeMap<&str, (Vec<&XlinkFact>, Vec<&XlinkFact>)> = BTreeMap::new();
    for f in facts {
        let Some(topic) = f.parts.first() else {
            continue;
        };
        match f.family.as_str() {
            FAMILY_EVENT_PUBLISH => by_topic.entry(topic).or_default().0.push(f),
            FAMILY_EVENT_SUBSCRIBE => by_topic.entry(topic).or_default().1.push(f),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (topic, (pubs, subs)) in by_topic {
        if pubs.is_empty() || subs.is_empty() {
            continue;
        }
        let too_wide = pubs.len() > EVENT_MAX_FANOUT || subs.len() > EVENT_MAX_FANOUT;
        for sub in &subs {
            let subject = format!("subscriber {} of topic {topic}", sub.src_name);
            if too_wide {
                out.push(outcome(
                    sub,
                    EdgeKind::EventLink,
                    subject,
                    LinkStatus::Ambiguous,
                    Some(format!(
                        "topic {topic} has {} publishers and {} subscribers",
                        pubs.len(),
                        subs.len()
                    )),
                    0.0,
                    Vec::new(),
                ));
                continue;
            }
            let edges: Vec<EdgeRecord> = pubs
                .iter()
                .filter(|p| p.file_path != sub.file_path)
                .map(|p| {
                    edge(
                        sub.src_symbol_id,
                        p.src_symbol_id,
                        EdgeKind::EventLink,
                        EdgeProvenance::Extracted,
                        EVENT_CONFIDENCE,
                    )
                })
                .collect();
            if edges.is_empty() {
                continue;
            }
            out.push(outcome(
                sub,
                EdgeKind::EventLink,
                subject,
                LinkStatus::Resolved,
                None,
                EVENT_CONFIDENCE,
                edges,
            ));
        }
    }
    out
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

    fn rpc_sym(id: i64, name: &str) -> SymbolRecord {
        sym(id, name, RPC_KIND, "a.proto")
    }

    fn client(id: i64, service: &str, calls: &[&str]) -> XlinkFact {
        let mut parts = vec![service];
        parts.extend_from_slice(calls);
        fact(id, "fn_c", FAMILY_GRPC_CLIENT, &parts)
    }

    fn server(id: i64, method: &str, base: &str) -> XlinkFact {
        fact(id, method, FAMILY_GRPC_SERVER, &[base])
    }

    fn dsts(o: &[Outcome]) -> Vec<(i64, i64)> {
        let mut v: Vec<(i64, i64)> = o
            .iter()
            .flat_map(|o| o.edges.iter().map(|e| (e.src_id, e.dst_id)))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn grpc_client_reaches_the_rpc_and_the_handler_bound_to_it() {
        let syms = [
            rpc_sym(1, "p.Greeter/SayHello"),
            rpc_sym(2, "p.Other/SayHello"),
        ];
        let facts = [
            client(10, "Greeter", &["say_hello", "close"]),
            server(20, "SayHello", "pb.GreeterServicer"),
        ];
        let out = link_grpc(&syms, &facts);
        assert_eq!(dsts(&out), vec![(1, 20), (10, 1), (10, 20)]);
        let c = out
            .iter()
            .find(|o| o.subject.starts_with("client"))
            .unwrap();
        assert_eq!(c.confidence, GRPC_NORMALIZED_CONFIDENCE);
        assert_eq!(c.edges[0].provenance, EdgeProvenance::Inferred);
        let h = out
            .iter()
            .find(|o| o.subject.starts_with("handler"))
            .unwrap();
        assert_eq!(h.confidence, GRPC_EXACT_CONFIDENCE);
    }

    #[test]
    fn grpc_service_in_two_packages_leaves_client_and_handler_unlinked_with_a_reason() {
        let syms = [rpc_sym(1, "a.G/Go"), rpc_sym(2, "b.G/Go")];
        let facts = [client(10, "G", &["Go"]), server(20, "Go", "GServicer")];
        let out = link_grpc(&syms, &facts);
        assert!(dsts(&out).is_empty());
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|o| o.status == LinkStatus::Ambiguous));
        assert!(out[0].reason.as_ref().unwrap().contains("a.G, b.G"));
    }

    #[test]
    fn grpc_facts_naming_no_known_service_or_method_make_no_outcome() {
        let syms = [rpc_sym(1, "p.Greeter/SayHello")];
        let facts = [
            client(10, "Http", &["say_hello"]),
            client(11, "Greeter", &["close"]),
            server(20, "SayHello", "Display"),
            server(21, "other", "GreeterServicer"),
        ];
        assert!(link_grpc(&syms, &facts).is_empty());
        assert!(link_grpc(&[], &facts).is_empty());
    }

    fn member(id: i64, file: &str, ty: &str, method: &str) -> XlinkFact {
        let mut f = fact(id, method, FAMILY_GRPC_MEMBER, &[ty]);
        f.file_path = file.into();
        f
    }

    fn two_rpc_service(pkg: &str, first_id: i64) -> [SymbolRecord; 2] {
        [
            rpc_sym(first_id, &format!("{pkg}.Greeter/SayHello")),
            rpc_sym(first_id + 1, &format!("{pkg}.Greeter/Chat")),
        ]
    }

    #[test]
    fn a_type_defining_every_rpc_of_a_service_implements_it_by_its_method_set() {
        let syms = two_rpc_service("p", 1);
        let facts = [
            member(20, "s.go", "server", "SayHello"),
            member(21, "s.go", "server", "chat"),
            member(22, "s.go", "server", "helper"),
        ];
        let out = link_grpc(&syms, &facts);
        assert_eq!(dsts(&out), vec![(1, 20), (2, 21)]);
        let chat = out.iter().find(|o| o.subject.contains("chat")).unwrap();
        assert_eq!(chat.confidence, GRPC_NORMALIZED_CONFIDENCE);
        let hello = out.iter().find(|o| o.subject.contains("SayHello")).unwrap();
        assert_eq!(hello.confidence, GRPC_EXACT_CONFIDENCE);
    }

    #[test]
    fn a_partial_method_set_a_one_rpc_service_and_members_of_two_types_link_nothing() {
        let syms = two_rpc_service("p", 1);
        assert!(link_grpc(&syms, &[member(20, "s.go", "server", "SayHello")]).is_empty());
        let split = [
            member(20, "s.go", "a", "SayHello"),
            member(21, "s.go", "b", "Chat"),
            member(22, "t.go", "a", "Chat"),
        ];
        assert!(link_grpc(&syms, &split).is_empty());
        let single = [rpc_sym(1, "p.Solo/Only")];
        assert!(link_grpc(&single, &[member(20, "s.go", "t", "Only")]).is_empty());
    }

    #[test]
    fn a_method_already_bound_through_its_base_gets_one_edge_not_two() {
        let syms = two_rpc_service("p", 1);
        let facts = [
            server(20, "SayHello", "pb.UnimplementedGreeterServer"),
            member(20, "s.go", "server", "SayHello"),
            member(21, "s.go", "server", "Chat"),
        ];
        assert_eq!(dsts(&link_grpc(&syms, &facts)), vec![(1, 20), (2, 21)]);
    }

    #[test]
    fn a_method_set_matching_a_service_defined_in_two_packages_is_ambiguous() {
        let mut syms = two_rpc_service("a", 1).to_vec();
        syms.extend(two_rpc_service("b", 3));
        let facts = [
            member(20, "s.go", "server", "SayHello"),
            member(21, "s.go", "server", "Chat"),
        ];
        let out = link_grpc(&syms, &facts);
        assert!(dsts(&out).is_empty());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, LinkStatus::Ambiguous);
        assert!(
            out[0]
                .reason
                .as_ref()
                .unwrap()
                .contains("a.Greeter, b.Greeter")
        );
    }

    #[test]
    fn a_client_reaches_the_handler_bound_by_a_method_set() {
        let syms = two_rpc_service("p", 1);
        let facts = [
            member(20, "s.go", "server", "SayHello"),
            member(21, "s.go", "server", "Chat"),
            client(10, "Greeter", &["SayHello"]),
        ];
        assert_eq!(
            dsts(&link_grpc(&syms, &facts)),
            vec![(1, 20), (2, 21), (10, 1), (10, 20)]
        );
    }

    fn registration(id: i64, handler: &str, target: &str, binding: &str) -> XlinkFact {
        fact(id, handler, FAMILY_GRPC_REGISTRATION, &[target, binding])
    }

    #[test]
    fn a_registered_handler_implements_the_rpc_its_descriptor_and_key_name() {
        let syms = [
            rpc_sym(1, "p.Greeter/SayHello"),
            rpc_sym(2, "p.Greeter/Chat"),
            rpc_sym(3, "p.Other/SayHello"),
        ];
        let facts = [
            registration(20, "handleHi", "pkg.Greeter.service", "sayHello"),
            registration(21, "Chat", "pkg.greeter.getServiceDescriptor()", "Chat"),
            client(10, "Greeter", &["Chat"]),
        ];
        let out = link_grpc(&syms, &facts);
        assert_eq!(dsts(&out), vec![(1, 20), (2, 21), (10, 2), (10, 21)]);
        let hi = out.iter().find(|o| o.subject.contains("handleHi")).unwrap();
        assert_eq!(hi.confidence, GRPC_NORMALIZED_CONFIDENCE);
        let chat = out
            .iter()
            .find(|o| o.subject.contains("registered as Chat"))
            .unwrap();
        assert_eq!(chat.confidence, GRPC_EXACT_CONFIDENCE);
    }

    #[test]
    fn a_registration_without_a_marker_for_a_known_service_or_naming_no_rpc_links_nothing() {
        let syms = [rpc_sym(1, "p.Greeter/SayHello")];
        let facts = [
            registration(20, "h", "'Greeter'", "sayHello"),
            registration(21, "h", "pkg.Unknown.service", "sayHello"),
            registration(22, "h", "pkg.Greeter.service", "other"),
            registration(23, "h", "pkg.Greeter.client", "sayHello"),
        ];
        assert!(link_grpc(&syms, &facts).is_empty());
    }

    #[test]
    fn a_registration_of_a_service_in_two_packages_is_ambiguous_and_a_bound_handler_is_not_doubled()
    {
        let syms = [rpc_sym(1, "a.G/Go"), rpc_sym(2, "b.G/Go")];
        let out = link_grpc(&syms, &[registration(20, "h", "x.G.service", "go")]);
        assert!(dsts(&out).is_empty());
        assert_eq!(out[0].status, LinkStatus::Ambiguous);
        let one = [rpc_sym(1, "a.G/Go")];
        let facts = [
            server(20, "Go", "GServicer"),
            registration(20, "Go", "x.G.service", "Go"),
        ];
        assert_eq!(dsts(&link_grpc(&one, &facts)), vec![(1, 20)]);
    }

    fn field_sym(id: i64, name: &str) -> SymbolRecord {
        sym(id, name, GRAPHQL_FIELD_KIND, "s.graphql")
    }

    fn op(id: i64, root: &str, field: &str) -> XlinkFact {
        fact(id, "load", FAMILY_GRAPHQL_OP, &[root, field])
    }

    fn resolver(id: i64, mode: &str, root: &str, fields: &[&str]) -> XlinkFact {
        let mut parts = vec![mode, root];
        parts.extend_from_slice(fields);
        fact(id, "res", FAMILY_GRAPHQL_RESOLVER, &parts)
    }

    #[test]
    fn graphql_operation_reaches_field_and_its_single_resolver() {
        let syms = [field_sym(1, "Query.user"), field_sym(2, "Query.me")];
        let facts = [
            op(10, "Query", "user"),
            resolver(20, "explicit", "Query", &["user"]),
            resolver(21, "convention", "Query", &["user_list", "userList"]),
        ];
        let out = link_graphql(&syms, &facts);
        assert_eq!(dsts(&out), vec![(1, 20), (10, 1), (10, 20)]);
    }

    #[test]
    fn graphql_two_resolvers_make_the_operation_to_resolver_link_ambiguous() {
        let syms = [field_sym(1, "Query.me")];
        let facts = [
            op(10, "Query", "me"),
            resolver(20, "explicit", "Query", &["me"]),
            resolver(21, "convention", "Query", &["me"]),
        ];
        let out = link_graphql(&syms, &facts);
        assert_eq!(dsts(&out), vec![(1, 20), (1, 21), (10, 1)]);
        let amb: Vec<&Outcome> = out
            .iter()
            .filter(|o| o.status == LinkStatus::Ambiguous)
            .collect();
        assert_eq!(amb.len(), 1);
        assert!(amb[0].reason.as_ref().unwrap().contains("2 resolvers"));
    }

    #[test]
    fn a_convention_resolver_matches_a_field_ignoring_case_but_an_explicit_one_does_not() {
        let syms = [field_sym(1, "Query.user")];
        let facts = [
            resolver(20, "convention", "Query", &["User"]),
            resolver(21, "explicit", "Query", &["User"]),
        ];
        let out = link_graphql(&syms, &facts);
        assert_eq!(dsts(&out), vec![(1, 20)]);
        let kinds: Vec<LinkStatus> = out.iter().map(|o| o.status).collect();
        assert!(kinds.contains(&LinkStatus::Unresolved), "{kinds:?}");
    }

    #[test]
    fn a_case_insensitive_match_of_two_fields_is_not_guessed_but_an_exact_one_wins() {
        let syms = [field_sym(1, "Query.user"), field_sym(2, "Query.User")];
        let facts = [
            resolver(20, "convention", "Query", &["USER"]),
            resolver(21, "convention", "Query", &["user"]),
        ];
        assert_eq!(dsts(&link_graphql(&syms, &facts)), vec![(1, 21)]);
    }

    #[test]
    fn graphql_unknown_coordinates_are_unresolved_and_conventions_stay_silent() {
        let syms = [field_sym(1, "Query.user")];
        let facts = [
            op(10, "Query", "userz"),
            resolver(20, "explicit", "Query", &["ghost"]),
            resolver(21, "convention", "Query", &["helper"]),
        ];
        let out = link_graphql(&syms, &facts);
        assert!(dsts(&out).is_empty());
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|o| o.status == LinkStatus::Unresolved));
        assert!(link_graphql(&[], &facts).is_empty());
    }

    fn evt(id: i64, name: &str, family: &str, topic: &str) -> XlinkFact {
        let mut f = fact(id, name, family, &[topic]);
        f.file_path = format!("file{id}.py");
        f
    }

    #[test]
    fn events_link_each_subscriber_to_every_publisher_of_the_topic_in_another_file() {
        let facts = [
            evt(1, "pub_a", FAMILY_EVENT_PUBLISH, "t"),
            evt(2, "pub_b", FAMILY_EVENT_PUBLISH, "t"),
            evt(3, "sub", FAMILY_EVENT_SUBSCRIBE, "t"),
            evt(1, "pub_a", FAMILY_EVENT_SUBSCRIBE, "t"),
            evt(4, "lonely", FAMILY_EVENT_SUBSCRIBE, "other"),
            evt(5, "lonely_pub", FAMILY_EVENT_PUBLISH, "t2"),
        ];
        let out = link_events(&facts);
        assert_eq!(dsts(&out), vec![(1, 2), (3, 1), (3, 2)]);
        assert!(
            out.iter()
                .all(|o| o.edges.iter().all(|e| e.kind == EdgeKind::EventLink))
        );
    }

    #[test]
    fn events_topic_past_the_fan_out_limit_is_ambiguous() {
        let mut facts: Vec<XlinkFact> = (0..=EVENT_MAX_FANOUT as i64)
            .map(|i| evt(100 + i, "p", FAMILY_EVENT_PUBLISH, "busy"))
            .collect();
        facts.push(evt(1, "s", FAMILY_EVENT_SUBSCRIBE, "busy"));
        let out = link_events(&facts);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, LinkStatus::Ambiguous);
        assert!(out[0].edges.is_empty());
    }

    #[test]
    fn events_in_one_file_are_an_in_process_bus_and_stay_unlinked() {
        let mut p = evt(1, "pub", FAMILY_EVENT_PUBLISH, "t");
        let mut s = evt(2, "sub", FAMILY_EVENT_SUBSCRIBE, "t");
        p.file_path = "same.rb".into();
        s.file_path = "same.rb".into();
        assert!(link_events(&[p, s]).is_empty());
    }
}
