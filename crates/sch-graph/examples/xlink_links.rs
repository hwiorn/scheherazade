//! Prints the cross-language contract-link report of an indexed project (ORM models, gRPC,
//! GraphQL, events): totals by status per edge kind and a sample of each. Usage:
//! `cargo run -p sch-graph --example xlink_links -- <index.db> [sample]`.

use sch_core::EdgeKind;
use sch_graph::xlang::LinkStatus;
use sch_graph::xlink::{count_outcomes, xlink_outcomes};
use sch_store::Store;
use std::collections::BTreeMap;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let db = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("usage: xlink_links <index.db> [sample]"))?;
    let sample: usize = args.next().map_or(Ok(8), |s| s.parse())?;
    let store = Store::open_readonly(std::path::Path::new(&db))?;
    let syms = store.all_symbols()?;
    let names: BTreeMap<i64, String> = syms
        .iter()
        .map(|s| {
            (
                s.id,
                format!("{} ({}:{})", s.name, s.file_path, s.start_line),
            )
        })
        .collect();
    let outcomes = xlink_outcomes(&store, &syms)?;
    let kinds: Vec<EdgeKind> = [
        EdgeKind::OrmMap,
        EdgeKind::GrpcLink,
        EdgeKind::GraphqlLink,
        EdgeKind::EventLink,
    ]
    .into();
    for kind in kinds {
        let of_kind: Vec<_> = outcomes
            .iter()
            .filter(|o| o.kind == kind)
            .cloned()
            .collect();
        let c = count_outcomes(&of_kind);
        println!(
            "{} | facts {} | resolved {} | ambiguous {} | unresolved {}",
            kind.as_str(),
            c.total,
            c.resolved,
            c.ambiguous,
            c.unresolved
        );
        for status in [
            LinkStatus::Resolved,
            LinkStatus::Ambiguous,
            LinkStatus::Unresolved,
        ] {
            for o in of_kind.iter().filter(|o| o.status == status).take(sample) {
                let targets: Vec<String> = o
                    .edges
                    .iter()
                    .map(|e| format!("{} -> {}", names[&e.src_id], names[&e.dst_id]))
                    .collect();
                println!(
                    "  {status:?} {} [{}:{}] conf {:.2} {} {}",
                    o.subject,
                    o.file_path,
                    o.src_symbol_id,
                    o.confidence,
                    o.reason.as_deref().unwrap_or(""),
                    targets.join(" | ")
                );
            }
        }
    }
    Ok(())
}
