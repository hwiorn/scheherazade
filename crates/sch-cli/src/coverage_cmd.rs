//! `scheherazade coverage ...`: record which tests ran which functions, then ask which tests a
//! change needs. Thin CLI over the `sch-coverage` crate.

use crate::indexer;
use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use sch_core::Config;
use sch_coverage::collect::{self, CommandOpts, PytestOpts};
use sch_coverage::diff;
use sch_coverage::model::Granularity;
use sch_coverage::select::{Target, TestsForSpec, tests_for};
use sch_coverage::store::{IngestMeta, ingest};
use sch_store::Store;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Subcommand)]
pub enum CoverageAction {
    /// Run tests with per-test coverage and store which functions each test ran
    Collect(CollectArgs),
    /// Print the tests a change needs
    #[command(
        long_about = "Print the tests a change needs: one `test_id  (direct|via-callers|stale)` line per test.\n\
\n\
direct       the test ran a changed function (or the change is outside any function of a file it ran)\n\
via-callers  the changed function is new code (or in a file no coverage run measured) and no test ran it;\n\
             the test ran its nearest caller over CALLS edges (at most 8 hops)\n\
stale        the test's coverage was collected at a git rev other than HEAD\n\
\n\
Existing code that no test ran is not walked to its callers: it is listed as uncovered (see --json).\n\
\n\
Exit codes: 0 success; 2 with --fail-on-uncovered when a changed function no test runs;\n\
3 when the change needs every test (a build file at the repo top): stdout is then empty."
    )]
    TestsFor(TestsForArgs),
}

#[derive(Args)]
pub struct CollectArgs {
    /// pytest | lcov-dir | command  (cargo, jest, vitest, go: use `command`, see --help)
    #[arg(long)]
    runner: String,
    /// lcov-dir: directory of per-test coverage files named after the tests
    #[arg(long)]
    dir: Option<PathBuf>,
    /// `test` (one test) or `file` (one test file); default test
    #[arg(long, default_value = "test")]
    granularity: String,
    /// pytest: python interpreter that has pytest and pytest-cov
    #[arg(long, default_value = "python3")]
    python: String,
    /// command: JSON argv array that prints one test id per line, e.g. '["go","test","-list",".","./..."]'
    #[arg(long)]
    list_json: Option<String>,
    /// Seconds each spawned process may run
    #[arg(long, default_value_t = 1800)]
    timeout: u64,
    /// Do not re-sync the index before ingesting
    #[arg(long)]
    no_sync: bool,
    /// pytest: extra pytest args. lcov-dir: optional command to run first. command: the per-test
    /// run argv, with {id} and {coverage_out} replaced (runs without a shell)
    #[arg(last = true)]
    cmd: Vec<String>,
}

#[derive(Args)]
pub struct TestsForArgs {
    /// Diff from where this branch left REF (e.g. origin/main) to the working tree
    #[arg(long, group = "target")]
    merge_base: Option<String>,
    /// Comma-separated repo-relative files, all treated as changed
    #[arg(long, group = "target", value_delimiter = ',')]
    files: Vec<String>,
    /// Comma-separated index symbol ids
    #[arg(long, group = "target", value_delimiter = ',')]
    symbols: Vec<i64>,
    /// Exit 2 when a changed function has no test that runs it
    #[arg(long)]
    fail_on_uncovered: bool,
    /// Do not re-sync the index first
    #[arg(long)]
    no_sync: bool,
}

/// Opens the store and brings the index up to the files on disk. The 5 s TTL skip of `sync_index`
/// is bypassed on purpose: lines are mapped to spans, so a span from a moment ago is wrong.
/// Returns whether another process holds the index (spans may lag behind the files).
fn open_synced(config: &Config, no_sync: bool) -> Result<(Store, bool)> {
    let mut store = Store::open(&config.db_path)?;
    let mut lagging = false;
    if !no_sync {
        lagging = indexer::sync_index_force(config, &mut store)?
            .stale_files
            .iter()
            .any(|f| f == "<indexing_in_progress>");
    }
    Ok((store, lagging))
}

/// Runs the subcommand; returns the process exit code.
pub fn run(config: &Config, action: CoverageAction, json_out: bool) -> Result<i32> {
    match action {
        CoverageAction::Collect(a) => collect(config, a, json_out).map(|_| 0),
        CoverageAction::TestsFor(a) => tests_for_cmd(config, a, json_out),
    }
}

fn collect(config: &Config, a: CollectArgs, json_out: bool) -> Result<()> {
    let root = &config.project_root;
    let granularity = Granularity::parse(&a.granularity).with_context(|| {
        format!(
            "--granularity must be `test` or `file`, got `{}`",
            a.granularity
        )
    })?;
    let timeout = Duration::from_secs(a.timeout.max(1));
    let (store, lagging) = open_synced(config, a.no_sync)?;
    if lagging {
        bail!("the index is being updated by another process; retry once it finishes");
    }
    let tests = match a.runner.as_str() {
        "pytest" => collect::collect_pytest(&PytestOpts {
            cwd: root.clone(),
            python: a.python.clone(),
            args: a.cmd.clone(),
            timeout,
        })?,
        "lcov-dir" => {
            let dir = root.join(a.dir.clone().context("--runner lcov-dir needs --dir")?);
            if !a.cmd.is_empty() {
                let r = collect::run_argv(&a.cmd, root, &[], timeout)?;
                if r.code != Some(0) {
                    bail!("coverage command exited with {:?}: {}", r.code, r.tail);
                }
            }
            collect::collect_lcov_dir(&dir, granularity)?
        }
        "command" => {
            let list: Vec<String> = serde_json::from_str(
                a.list_json
                    .as_deref()
                    .context("--runner command needs --list-json")?,
            )
            .context("--list-json must be a JSON array of strings")?;
            if a.cmd.is_empty() {
                bail!("--runner command needs the per-test run argv after `--`");
            }
            collect::collect_command(&CommandOpts {
                cwd: root.clone(),
                list,
                run: a.cmd.clone(),
                granularity,
                timeout,
            })?
        }
        other @ ("cargo" | "jest" | "vitest" | "go") => bail!(
            "no built-in collector for `{other}`: use `--runner command` (list tests, run one test writing LCOV/Cobertura/istanbul/Go/JaCoCo to {{coverage_out}}) or `--runner lcov-dir`"
        ),
        other => bail!("unknown runner `{other}` (expected pytest, lcov-dir or command)"),
    };
    let rev = diff::collection_rev(root).ok();
    let report = ingest(
        &store,
        &tests,
        root,
        &IngestMeta {
            rev: rev.clone(),
            at: Store::now_unix(),
        },
    )?;
    let granularity_str = tests
        .first()
        .map(|t| t.granularity.as_str())
        .unwrap_or("test");
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "runner": a.runner, "tests": report.tests, "rows": report.rows,
                "granularity": granularity_str, "collected_rev": rev,
                "skipped_files": report.skipped_files,
            }))?
        );
    } else {
        println!(
            "collected {} tests ({} rows, granularity {granularity_str}) at {}",
            report.tests,
            report.rows,
            rev.as_deref().unwrap_or("unknown rev")
        );
        if !report.skipped_files.is_empty() {
            println!(
                "skipped {} files not in the index",
                report.skipped_files.len()
            );
        }
    }
    Ok(())
}

fn tests_for_cmd(config: &Config, a: TestsForArgs, json_out: bool) -> Result<i32> {
    let target = match (a.merge_base, a.files.is_empty(), a.symbols.is_empty()) {
        (Some(r), true, true) => Target::MergeBase(r),
        (None, false, true) => Target::Files(a.files),
        (None, true, false) => Target::Symbols(a.symbols),
        _ => bail!("give exactly one of --merge-base REF, --files a,b or --symbols id,id"),
    };
    let (store, lagging) = open_synced(config, a.no_sync)?;
    if lagging {
        eprintln!(
            "warning: the index is being updated by another process; symbol spans may lag the files"
        );
    }
    let res = tests_for(
        &store,
        &TestsForSpec {
            repo_root: config.project_root.clone(),
            target,
            head_rev: None,
        },
    )?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        print!("{}", res.render_text());
        for u in &res.uncovered {
            eprintln!("uncovered: {} ({}:{})", u.symbol, u.file, u.line);
        }
    }
    Ok(res.exit_code(a.fail_on_uncovered))
}
