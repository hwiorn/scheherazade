//! Prints the cross-language HTTP link report of an indexed project: totals by status and a
//! sample of links. Usage: `cargo run -p sch-graph --example http_links -- <index.db> [sample]`.

use sch_graph::xlang::{LinkStatus, count_links, http_links};
use sch_store::Store;

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let db = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("usage: http_links <index.db> [sample]"))?;
    let sample: usize = args.next().map_or(Ok(5), |s| s.parse())?;
    let store = Store::open_readonly(std::path::Path::new(&db))?;
    let links = http_links(&store)?;
    let counts = count_links(&links);
    println!(
        "call sites {} | resolved {} | ambiguous {} | unresolved {}",
        counts.total, counts.resolved, counts.ambiguous, counts.unresolved
    );
    for status in [
        LinkStatus::Resolved,
        LinkStatus::Ambiguous,
        LinkStatus::Unresolved,
    ] {
        for l in links.iter().filter(|l| l.status == status).take(sample) {
            let targets: Vec<String> = l
                .routes
                .iter()
                .map(|r| {
                    format!(
                        "{} {} @ {}:{} -> {}",
                        r.method,
                        r.path,
                        r.file_path,
                        r.line,
                        r.handler_name.as_deref().unwrap_or("?")
                    )
                })
                .collect();
            println!(
                "{status:?} {} {} @ {}:{} ({}) conf {:.2} => {}",
                l.call.method,
                l.call.path,
                l.call.file_path,
                l.call.line,
                l.call.src_name,
                l.confidence,
                targets.join(" | ")
            );
        }
    }
    Ok(())
}
