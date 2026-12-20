//! `docbench run <dataset-dir> <result.json> <name> <work-dir> [only,systems]` runs every system (or just
//! the listed systems: `A` is the shipped store path, the others are FTS5 variants) over one dataset;
//! `docbench report <results-dir> <report.md>` renders the per-language results;
//! `docbench techdocs <out-dir> <n-generated> <seed> <file.md>...` builds the technical-docs corpus
//! (`corpus.jsonl`), a `sections.tsv` listing, and sentence queries (`queries.tsv`, `qrels.tsv`).

use anyhow::{Context, Result, bail};
use sch_docbench::{data::Dataset, report::render, run::run_dataset, techdocs};
use std::path::Path;

const BOOTSTRAP_ITERS: usize = 2000;
const BOOTSTRAP_SEED: u64 = 20260;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["run", dataset, out, name, work, rest @ ..] if rest.len() <= 1 => {
            let ds = Dataset::load(Path::new(dataset))?;
            std::fs::create_dir_all(work)?;
            let only: Option<Vec<&str>> = rest.first().map(|s| s.split(',').collect());
            let result = run_dataset(name, &ds, Path::new(work), only.as_deref())?;
            std::fs::write(out, serde_json::to_string(&result)?)?;
            Ok(())
        }
        ["report", dir, out] => {
            let mut files: Vec<_> = std::fs::read_dir(dir)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect();
            files.sort();
            let results = files
                .iter()
                .map(|p| {
                    let text =
                        std::fs::read_to_string(p).with_context(|| p.display().to_string())?;
                    serde_json::from_str(&text).with_context(|| p.display().to_string())
                })
                .collect::<Result<Vec<serde_json::Value>>>()?;
            std::fs::write(out, render(&results, BOOTSTRAP_ITERS, BOOTSTRAP_SEED))?;
            Ok(())
        }
        ["techdocs", out, n, seed, files @ ..] if !files.is_empty() => {
            let out = Path::new(out);
            std::fs::create_dir_all(out)?;
            let mut docs = Vec::new();
            for f in files {
                let md = std::fs::read_to_string(f).with_context(|| f.to_string())?;
                let rel = Path::new(f)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .context("file name")?;
                docs.extend(techdocs::sections_from_markdown(rel, &md)?);
            }
            let mut corpus = String::new();
            let mut listing = String::new();
            for d in &docs {
                corpus.push_str(
                    &serde_json::json!({"docid": d.id, "title": d.title, "text": d.text})
                        .to_string(),
                );
                corpus.push('\n');
                listing.push_str(&format!(
                    "{}\t{}\t{}\n",
                    d.id,
                    d.text.chars().count(),
                    d.title
                ));
            }
            std::fs::write(out.join("corpus.jsonl"), corpus)?;
            std::fs::write(out.join("sections.tsv"), listing)?;
            let generated = techdocs::generate_sentence_queries(&docs, n.parse()?, seed.parse()?);
            let (mut q, mut r) = (String::new(), String::new());
            for (i, g) in generated.iter().enumerate() {
                q.push_str(&format!("g{i}\t{}\n", g.text.replace(['\t', '\n'], " ")));
                r.push_str(&format!("g{i}\t{}\t1\n", g.gold));
            }
            std::fs::write(out.join("queries.tsv"), q)?;
            std::fs::write(out.join("qrels.tsv"), r)?;
            Ok(())
        }
        _ => bail!("usage: docbench run|report|techdocs ... (see the file header)"),
    }
}
