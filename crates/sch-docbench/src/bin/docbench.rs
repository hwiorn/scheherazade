//! `docbench run <dataset-dir> <result.json> <name> <work-dir>` runs every system over one dataset;
//! `docbench report <results-dir> <report.md>` renders the per-language results.

use anyhow::{Context, Result, bail};
use sch_docbench::{data::Dataset, report::render, run::run_dataset};
use std::path::Path;

const BOOTSTRAP_ITERS: usize = 2000;
const BOOTSTRAP_SEED: u64 = 20260;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["run", dataset, out, name, work] => {
            let ds = Dataset::load(Path::new(dataset))?;
            std::fs::create_dir_all(work)?;
            let result = run_dataset(name, &ds, Path::new(work))?;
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
                    let text = std::fs::read_to_string(p).with_context(|| p.display().to_string())?;
                    serde_json::from_str(&text).with_context(|| p.display().to_string())
                })
                .collect::<Result<Vec<serde_json::Value>>>()?;
            std::fs::write(out, render(&results, BOOTSTRAP_ITERS, BOOTSTRAP_SEED))?;
            Ok(())
        }
        _ => bail!("usage: docbench run <dataset-dir> <result.json> <name> <work-dir> | docbench report <results-dir> <report.md>"),
    }
}
