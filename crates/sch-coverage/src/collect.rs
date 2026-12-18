//! Collectors: produce per-test coverage from a directory of coverage files (`lcov-dir`), from one
//! pytest run with coverage.py per-test contexts (`pytest`), or from any runner that can list its
//! tests and run one test writing a coverage file (`command`).
//!
//! Reference: Auryn `test_collect.py` (_pytest :653-768, _command :1346, _check_runs :497, _sh :306).
//! Every process is started from an argv (never a shell string), with stdin closed and output sent to
//! files, so a leftover child holding a pipe cannot hang us; each run has a timeout.

use crate::formats::{parse_auto, parse_pytest_contexts};
use crate::model::{FileCoverage, Granularity, TestCoverage};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Largest coverage file read into memory.
pub const MAX_COVERAGE_BYTES: u64 = 64 * 1024 * 1024;
/// Largest list of test ids a `command` runner may print.
pub const MAX_LISTED_TESTS: usize = 20_000;
const TAIL_BYTES: u64 = 4096;
const LIST_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug)]
pub struct RunResult {
    pub code: Option<i32>,
    pub stdout: String,
    pub tail: String,
}

fn read_tail(f: &mut fs::File, max: u64) -> String {
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max);
    let mut buf = Vec::new();
    if f.seek(SeekFrom::Start(start)).is_ok() {
        let _ = f.take(max).read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Runs `argv` in `cwd`; stdout and stderr go to temp files (bounded when read back).
pub fn run_argv(
    argv: &[String],
    cwd: &Path,
    env: &[(String, String)],
    timeout: Duration,
) -> Result<RunResult> {
    let (prog, args) = argv.split_first().ok_or_else(|| anyhow!("empty command"))?;
    let tmp = tempfile::tempdir().context("create temp dir for runner output")?;
    let (op, ep) = (tmp.path().join("out"), tmp.path().join("err"));
    let (out, err) = (fs::File::create(&op)?, fs::File::create(&ep)?);
    let mut cmd = Command::new(prog);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err);
    for (k, v) in env {
        cmd.env(k, v);
    }
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to start `{prog}`"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("`{prog}` timed out after {}s", timeout.as_secs());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut of = fs::File::open(&op)?;
    let mut ef = fs::File::open(&ep)?;
    let stdout = read_tail(&mut of, LIST_BYTES);
    let mut tail = read_tail(&mut ef, TAIL_BYTES);
    if tail.trim().is_empty() {
        tail = read_tail(&mut of, TAIL_BYTES);
    }
    Ok(RunResult {
        code: status.code(),
        stdout,
        tail: tail.trim().to_string(),
    })
}

fn read_bounded(path: &Path) -> Result<String> {
    let len = fs::metadata(path)
        .with_context(|| format!("cannot read {}", path.display()))?
        .len();
    if len > MAX_COVERAGE_BYTES {
        bail!(
            "{} is {len} bytes, over the {MAX_COVERAGE_BYTES} byte limit",
            path.display()
        );
    }
    fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
}

fn test_file_of(id: &str) -> Option<String> {
    id.split_once("::").map(|(f, _)| f.to_string())
}

/// A runner that listed no tests, or failed most of them, is the wrong environment: nothing is
/// ingested (reference `_check_runs`, test_collect.py:497-510).
pub fn check_runs(runner: &str, listed: usize, failed: usize) -> Result<()> {
    if listed == 0 {
        bail!("{runner}: the runner lists no tests");
    }
    if failed > 5.max(listed / 2) {
        bail!(
            "{runner}: {failed} of {listed} tests failed -- is this the environment the tests run in?"
        );
    }
    Ok(())
}

/// A directory of per-test coverage files, one file per test, the test named by the file stem
/// (`test_add.info` -> `test_add`). The format of each file is read from its content.
pub fn collect_lcov_dir(dir: &Path, granularity: Granularity) -> Result<Vec<TestCoverage>> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .with_context(|| format!("cannot read coverage directory {}", dir.display()))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| !n.starts_with('.'))
        })
        .collect();
    entries.sort();
    if entries.is_empty() {
        bail!("no coverage files in {}", dir.display());
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for p in entries {
        let id = p
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("{}: test name is not valid UTF-8", p.display()))?
            .to_string();
        if !seen.insert(id.clone()) {
            bail!(
                "{}: two coverage files name the same test `{id}`",
                dir.display()
            );
        }
        let files = parse_auto(&read_bounded(&p)?).with_context(|| p.display().to_string())?;
        out.push(TestCoverage {
            test_file: test_file_of(&id),
            test_id: id,
            granularity,
            files,
        });
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct PytestOpts {
    pub cwd: PathBuf,
    pub python: String,
    /// Extra pytest arguments (paths, `-k`, ...), passed verbatim as argv.
    pub args: Vec<String>,
    pub timeout: Duration,
}

/// One pytest run with `--cov-context=test`: coverage.py records which test ran each line, so
/// coverage is truly per test. Needs `pytest` and `pytest-cov` in `python`.
pub fn collect_pytest(o: &PytestOpts) -> Result<Vec<TestCoverage>> {
    let tmp = tempfile::tempdir().context("create temp dir for pytest coverage")?;
    let data = tmp.path().join(".coverage");
    let env = vec![
        (
            "COVERAGE_FILE".to_string(),
            data.to_string_lossy().into_owned(),
        ),
        ("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()),
    ];
    let mut argv: Vec<String> = [
        &o.python[..],
        "-m",
        "pytest",
        "-p",
        "no:cacheprovider",
        "--cov=.",
        "--cov-context=test",
        "--cov-report=",
        "-q",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    argv.extend(o.args.iter().cloned());
    let run = run_argv(&argv, &o.cwd, &env, o.timeout)?;
    match run.code {
        Some(0) | Some(1) => {}
        Some(5) => bail!("pytest collected no tests"),
        c => bail!(
            "pytest exited with code {}: {}",
            c.map_or("signal".into(), |c| c.to_string()),
            run.tail
        ),
    }
    if !data.exists() {
        bail!("pytest wrote no coverage (is pytest-cov installed?)");
    }
    let json = tmp.path().join("cov.json");
    let rep = run_argv(
        &[
            o.python.clone(),
            "-m".into(),
            "coverage".into(),
            "json".into(),
            "--show-contexts".into(),
            "-q".into(),
            "-o".into(),
            json.to_string_lossy().into_owned(),
        ],
        &o.cwd,
        &env,
        o.timeout,
    )?;
    if rep.code != Some(0) || !json.exists() {
        bail!("coverage json failed: {}", rep.tail);
    }
    let per_test = parse_pytest_contexts(&read_bounded(&json)?)?;
    if per_test.is_empty() {
        bail!(
            "pytest ran but coverage.py recorded no per-test contexts (is --cov-context=test honoured?)"
        );
    }
    Ok(per_test
        .into_iter()
        .map(|(id, files)| TestCoverage {
            test_file: test_file_of(&id),
            test_id: id,
            granularity: Granularity::Test,
            files,
        })
        .collect())
}

#[derive(Debug, Clone)]
pub struct CommandOpts {
    pub cwd: PathBuf,
    /// Prints one test id per line.
    pub list: Vec<String>,
    /// Runs one test: `{id}` and `{coverage_out}` are replaced inside each argv element.
    pub run: Vec<String>,
    pub granularity: Granularity,
    pub timeout: Duration,
}

fn substitute(argv: &[String], id: &str, out: &Path) -> Vec<String> {
    argv.iter()
        .map(|a| {
            a.replace("{id}", id)
                .replace("{coverage_out}", &out.to_string_lossy())
        })
        .collect()
}

/// Any runner: list the tests, run each one alone writing a coverage file in any supported format.
/// Use it for Cargo (`cargo llvm-cov`), Jest, Vitest, Go and JUnit where the runner can run one test
/// (or one test file, with `granularity = file`) and emit LCOV/Cobertura/istanbul/Go/JaCoCo.
pub fn collect_command(o: &CommandOpts) -> Result<Vec<TestCoverage>> {
    let listed = run_argv(&o.list, &o.cwd, &[], o.timeout)?;
    if listed.code != Some(0) {
        bail!(
            "list command exited with code {}: {}",
            listed.code.map_or("signal".into(), |c| c.to_string()),
            listed.tail
        );
    }
    let mut ids: Vec<String> = Vec::new();
    for l in listed
        .stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
    {
        if !ids.iter().any(|i| i == l) {
            ids.push(l.to_string());
        }
        if ids.len() > MAX_LISTED_TESTS {
            bail!("list command printed more than {MAX_LISTED_TESTS} tests");
        }
    }
    let tmp = tempfile::tempdir().context("create temp dir for coverage files")?;
    let mut out = Vec::new();
    let mut failed = 0usize;
    for (n, id) in ids.iter().enumerate() {
        let cov_path = tmp.path().join(format!("cov-{n}"));
        let r = run_argv(&substitute(&o.run, id, &cov_path), &o.cwd, &[], o.timeout)?;
        let passed = r.code == Some(0);
        if !passed {
            failed += 1;
        }
        if !cov_path.exists() {
            if passed {
                bail!("`{id}` passed without writing its coverage to {{coverage_out}}");
            }
            continue;
        }
        let files: FileCoverage =
            parse_auto(&read_bounded(&cov_path)?).with_context(|| format!("coverage of `{id}`"))?;
        out.push(TestCoverage {
            test_file: test_file_of(id),
            test_id: id.clone(),
            granularity: o.granularity,
            files,
        });
    }
    check_runs("command", ids.len(), failed)?;
    if out.is_empty() {
        bail!("command: no test wrote coverage");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn write(dir: &Path, name: &str, text: &str) {
        fs::write(dir.join(name), text).unwrap();
    }

    #[test]
    fn lcov_dir_names_tests_by_file_stem_and_mixes_formats() {
        let d = tempfile::tempdir().unwrap();
        write(
            d.path(),
            "tests_a::test_one.info",
            "SF:src/calc.py\nDA:3,1\nend_of_record\n",
        );
        write(
            d.path(),
            "test_two.xml",
            "<coverage><sources><source>.</source></sources><packages><package><classes><class filename=\"src/calc.py\"><lines><line number=\"8\" hits=\"2\"/></lines></class></classes></package></packages></coverage>",
        );
        write(d.path(), ".hidden", "ignored");
        fs::create_dir(d.path().join("sub")).unwrap();
        let t = collect_lcov_dir(d.path(), Granularity::Test).unwrap();
        let ids: Vec<&str> = t.iter().map(|t| t.test_id.as_str()).collect();
        assert_eq!(ids, vec!["test_two", "tests_a::test_one"]);
        assert_eq!(t[1].test_file.as_deref(), Some("tests_a"));
        assert_eq!(
            t[0].files["src/calc.py"]
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![8]
        );
    }

    #[test]
    fn lcov_dir_errors_are_explicit() {
        let d = tempfile::tempdir().unwrap();
        assert!(
            collect_lcov_dir(d.path(), Granularity::File)
                .unwrap_err()
                .to_string()
                .contains("no coverage files")
        );
        write(d.path(), "bad.info", "this is not coverage");
        let e = format!(
            "{:#}",
            collect_lcov_dir(d.path(), Granularity::File).unwrap_err()
        );
        assert!(
            e.contains("bad.info") && e.contains("unrecognized coverage file"),
            "{e}"
        );
        assert!(collect_lcov_dir(&d.path().join("missing"), Granularity::File).is_err());
        write(d.path(), "bad.info", "SF:a\nend_of_record\n");
        write(d.path(), "bad.lcov", "SF:a\nend_of_record\n");
        assert!(
            collect_lcov_dir(d.path(), Granularity::File)
                .unwrap_err()
                .to_string()
                .contains("same test")
        );
    }

    #[test]
    fn lcov_dir_keeps_requested_granularity() {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), "file_a.info", "SF:x.py\nDA:1,1\nend_of_record\n");
        assert_eq!(
            collect_lcov_dir(d.path(), Granularity::File).unwrap()[0].granularity,
            Granularity::File
        );
    }

    #[test]
    fn run_argv_captures_output_code_and_env_without_a_shell() {
        let d = tempfile::tempdir().unwrap();
        let r = run_argv(
            &s(&["printf", "%s;$HOME|", "a b"]),
            d.path(),
            &[],
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            r.stdout, "a b;$HOME|",
            "metacharacters are literal: no shell"
        );
        let r = run_argv(
            &s(&["sh", "-c", "echo $X >&2; exit 3"]),
            d.path(),
            &[("X".into(), "boom".into())],
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(r.code, Some(3));
        assert_eq!(r.tail, "boom");
        assert!(run_argv(&[], d.path(), &[], Duration::from_secs(1)).is_err());
        assert!(
            run_argv(
                &s(&["definitely-not-a-program-xyz"]),
                d.path(),
                &[],
                Duration::from_secs(1)
            )
            .is_err()
        );
    }

    #[test]
    fn run_argv_times_out() {
        let d = tempfile::tempdir().unwrap();
        let e = run_argv(
            &s(&["sleep", "5"]),
            d.path(),
            &[],
            Duration::from_millis(150),
        )
        .unwrap_err();
        assert!(e.to_string().contains("timed out"), "{e}");
    }

    #[test]
    fn check_runs_refuses_wrong_environments() {
        assert!(
            check_runs("r", 0, 0)
                .unwrap_err()
                .to_string()
                .contains("lists no tests")
        );
        assert!(check_runs("r", 10, 5).is_ok());
        assert!(check_runs("r", 10, 6).is_err(), "6 > max(5, 10/2)");
        assert!(
            check_runs("r", 20, 11)
                .unwrap_err()
                .to_string()
                .contains("11 of 20 tests failed")
        );
        assert!(
            check_runs("r", 6, 4).is_ok(),
            "reference: six tests with four failures are still ingested"
        );
    }

    fn cmd(cwd: &Path, list: &str, run: &str) -> CommandOpts {
        CommandOpts {
            cwd: cwd.to_path_buf(),
            list: s(&["sh", "-c", list]),
            run: s(&["sh", "-c", run, "sh", "{id}", "{coverage_out}"]),
            granularity: Granularity::File,
            timeout: Duration::from_secs(10),
        }
    }

    #[test]
    fn command_runner_runs_each_listed_test_alone() {
        let d = tempfile::tempdir().unwrap();
        let o = cmd(
            d.path(),
            "printf 'tests/a.py::t1\\ntests/a.py::t2\\n\\ntests/a.py::t1\\n'",
            "case \"$1\" in *t1) l=3;; *) l=8;; esac; printf 'SF:src/calc.py\\nDA:%s,1\\nend_of_record\\n' $l > \"$2\"",
        );
        let t = collect_command(&o).unwrap();
        assert_eq!(t.len(), 2, "duplicate ids run once");
        assert_eq!(t[0].test_id, "tests/a.py::t1");
        assert_eq!(t[0].test_file.as_deref(), Some("tests/a.py"));
        assert_eq!(
            t[1].files["src/calc.py"]
                .iter()
                .copied()
                .collect::<Vec<_>>(),
            vec![8]
        );
        assert_eq!(t[0].granularity, Granularity::File);
    }

    #[test]
    fn command_runner_refuses_passing_test_without_coverage_and_failed_list() {
        let d = tempfile::tempdir().unwrap();
        let e = collect_command(&cmd(d.path(), "echo t1", "true")).unwrap_err();
        assert!(
            e.to_string()
                .contains("passed without writing its coverage"),
            "{e}"
        );
        let e = collect_command(&cmd(d.path(), "echo oops >&2; exit 4", "true")).unwrap_err();
        assert!(
            e.to_string().contains("list command exited with code 4")
                && e.to_string().contains("oops"),
            "{e}"
        );
        let e = collect_command(&cmd(d.path(), "true", "true")).unwrap_err();
        assert!(e.to_string().contains("lists no tests"), "{e}");
    }

    #[test]
    fn command_runner_ids_are_single_argv_elements() {
        let d = tempfile::tempdir().unwrap();
        let marker = d.path().join("pwned");
        let o = cmd(
            d.path(),
            &format!("echo 'x; touch {}'", marker.display()),
            "printf 'SF:a.py\\nDA:1,1\\nend_of_record\\n' > \"$2\"",
        );
        let t = collect_command(&o).unwrap();
        assert_eq!(t.len(), 1);
        assert!(!marker.exists(), "a listed id is data, never evaluated");
    }

    #[test]
    fn pytest_collect_reports_missing_python_clearly() {
        let d = tempfile::tempdir().unwrap();
        let o = PytestOpts {
            cwd: d.path().into(),
            python: "definitely-not-python-xyz".into(),
            args: vec![],
            timeout: Duration::from_secs(2),
        };
        assert!(
            collect_pytest(&o)
                .unwrap_err()
                .to_string()
                .contains("failed to start")
        );
    }
}
