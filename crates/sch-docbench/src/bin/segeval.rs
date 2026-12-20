//! `segeval run <dataset-dir> <result.json> <lang> <work-dir> <arm,arm,...>` scores word-segmentation
//! arms (see `arms::build_arm` for the names) over one MIRACL subset;
//! `segeval scripts <dataset-dir> <lang>` counts passages and queries with Han and with Kana;
//! `segeval titlequeries <dataset-dir> <out-dir> <n> <seed>` builds the short entity-lookup query set;
//! `segeval tokens <arm> <text-file>` prints the indexed text of each line of a file;
//! `segeval report <results-dir> <out.md>` renders the per-language tables.

use anyhow::{Context, Result, bail};
use sch_docbench::{arms::build_arm, data::Dataset};
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["run", dataset, out, lang, work, arms] => {
            let ds = Dataset::load(Path::new(dataset))?;
            std::fs::create_dir_all(work)?;
            let names: Vec<&str> = arms.split(',').filter(|a| !a.is_empty()).collect();
            let ckpt = std::env::var_os("SEGEVAL_CKPT");
            let result = sch_docbench::segrun::run_arms_checkpointed(
                lang,
                &ds,
                Path::new(work),
                &names,
                ckpt.as_deref().map(Path::new),
            )?;
            std::fs::write(out, serde_json::to_string(&result)?)?;
            Ok(())
        }
        ["scripts", dataset, lang] => {
            let ds = Dataset::load(Path::new(dataset))?;
            print!("{}", sch_docbench::segrun::script_stats(lang, &ds));
            Ok(())
        }
        ["titlequeries", dataset, out, n, seed] => {
            let ds = Dataset::load(Path::new(dataset))?;
            let kept = sch_docbench::segrun::title_queries(
                Path::new(dataset),
                &ds,
                Path::new(out),
                n.parse()?,
                seed.parse()?,
            )?;
            println!("{kept} title queries");
            Ok(())
        }
        ["tokens", arm, file] => {
            let arm = build_arm(arm).map_err(anyhow::Error::msg)?;
            let text = std::fs::read_to_string(file).with_context(|| file.to_string())?;
            for line in text.lines() {
                println!("{}", arm.prepare(line));
            }
            Ok(())
        }
        ["report", dir, out] => {
            let md = sch_docbench::segreport::render_dir(Path::new(dir))?;
            std::fs::write(out, md)?;
            Ok(())
        }
        _ => bail!("usage: segeval run|tokens|report ... (see the file header)"),
    }
}
