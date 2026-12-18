//! End-to-end `scheherazade coverage` through the real binary: lcov-dir collection into a git
//! project, then `tests-for` for a changed function, an uncovered one and a run-all change.

use std::path::Path;
use std::process::{Command, Output};

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_scheherazade")
}

fn git(root: &Path, args: &[&str]) {
    let o = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "user.email=a@b",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

fn sch(root: &Path, args: &[&str]) -> Output {
    Command::new(bin())
        .arg("--project")
        .arg(root)
        .args(args)
        .env("SCHEHERAZADE_SYNC_TTL_SECS", "0")
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

const CALC: &str = "def add(a, b):\n    return a + b\n\n\ndef sub(a, b):\n    return a - b\n\n\ndef mul(a, b):\n    return a * b\n";
const APP: &str = "from calc import add\n\n\ndef run(x):\n    return add(x, 1)\n";

fn project() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let r = d.path();
    std::fs::write(r.join("calc.py"), CALC).unwrap();
    std::fs::write(r.join("app.py"), APP).unwrap();
    std::fs::write(r.join(".gitignore"), ".scheherazade/\ncov/\n").unwrap();
    std::fs::create_dir(r.join("cov")).unwrap();
    std::fs::write(
        r.join("cov/test_add.info"),
        "SF:calc.py\nDA:1,1\nDA:2,1\nend_of_record\n",
    )
    .unwrap();
    std::fs::write(
        r.join("cov/test_sub.info"),
        "SF:calc.py\nDA:5,1\nDA:6,1\nend_of_record\n",
    )
    .unwrap();
    git(r, &["init", "-q", "-b", "main"]);
    git(r, &["add", "."]);
    git(r, &["commit", "-q", "-m", "base"]);
    d
}

#[test]
fn collect_then_tests_for_selects_exactly_the_covering_tests() {
    let d = project();
    let r = d.path();
    assert!(sch(r, &["index"]).status.success());
    let c = sch(
        r,
        &[
            "coverage",
            "collect",
            "--runner",
            "lcov-dir",
            "--dir",
            "cov",
            "--granularity",
            "file",
        ],
    );
    assert!(c.status.success(), "{}", String::from_utf8_lossy(&c.stderr));
    assert!(
        out(&c).contains("collected 2 tests") && out(&c).contains("granularity file"),
        "{}",
        out(&c)
    );

    git(r, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(
        r.join("calc.py"),
        CALC.replace("return a - b", "return a - b - 0"),
    )
    .unwrap();
    git(r, &["commit", "-q", "-am", "sub"]);
    let t = sch(r, &["coverage", "tests-for", "--merge-base", "main"]);
    assert_eq!(t.status.code(), Some(0));
    assert_eq!(out(&t), "test_sub  (direct)\n");

    // an existing function no test ran: reported, exit 2 only on request
    git(r, &["checkout", "-q", "main"]);
    git(r, &["checkout", "-q", "-b", "f2"]);
    std::fs::write(
        r.join("calc.py"),
        CALC.replace("return a * b", "return b * a"),
    )
    .unwrap();
    git(r, &["commit", "-q", "-am", "mul"]);
    let t = sch(r, &["coverage", "tests-for", "--merge-base", "main"]);
    assert_eq!((t.status.code(), out(&t).as_str()), (Some(0), ""));
    assert!(String::from_utf8_lossy(&t.stderr).contains("uncovered: calc.py::mul"));
    let t = sch(
        r,
        &[
            "coverage",
            "tests-for",
            "--merge-base",
            "main",
            "--fail-on-uncovered",
        ],
    );
    assert_eq!(t.status.code(), Some(2));

    // a build file at the repo top needs every test: empty stdout, exit 3
    git(r, &["checkout", "-q", "main"]);
    git(r, &["checkout", "-q", "-b", "f3"]);
    std::fs::write(r.join("Makefile"), "all:\n").unwrap();
    git(r, &["add", "Makefile"]);
    git(r, &["commit", "-q", "-m", "mk"]);
    let t = sch(r, &["coverage", "tests-for", "--merge-base", "main"]);
    assert_eq!((t.status.code(), out(&t).as_str()), (Some(3), ""));
}

#[test]
fn collect_rejects_unknown_and_unbuilt_runners_and_bad_arguments() {
    let d = project();
    let r = d.path();
    let e = sch(r, &["coverage", "collect", "--runner", "cargo"]);
    assert!(!e.status.success());
    assert!(String::from_utf8_lossy(&e.stderr).contains("no built-in collector for `cargo`"));
    let e = sch(r, &["coverage", "collect", "--runner", "nope"]);
    assert!(String::from_utf8_lossy(&e.stderr).contains("unknown runner"));
    let e = sch(r, &["coverage", "collect", "--runner", "lcov-dir"]);
    assert!(String::from_utf8_lossy(&e.stderr).contains("--dir"));
    let e = sch(r, &["coverage", "tests-for"]);
    assert!(String::from_utf8_lossy(&e.stderr).contains("exactly one of"));
    let e = sch(
        r,
        &[
            "coverage",
            "tests-for",
            "--files",
            "calc.py",
            "--symbols",
            "1",
        ],
    );
    assert!(!e.status.success());
}

#[test]
fn json_output_carries_reasons_and_staleness() {
    let d = project();
    let r = d.path();
    assert!(sch(r, &["index"]).status.success());
    assert!(
        sch(
            r,
            &[
                "coverage", "collect", "--runner", "lcov-dir", "--dir", "cov"
            ]
        )
        .status
        .success()
    );
    let t = sch(
        r,
        &["--json", "coverage", "tests-for", "--files", "calc.py"],
    );
    let v: serde_json::Value = serde_json::from_str(&out(&t)).unwrap();
    let ids: Vec<&str> = v["tests"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["test_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, vec!["test_add", "test_sub"]);
    assert_eq!(v["tests"][0]["reason"], "direct");
    assert_eq!(v["tests"][0]["stale"], false, "collected at HEAD");
    assert_eq!(v["uncovered"][0]["symbol"], "calc.py::mul");
    std::fs::write(r.join("later.txt"), "x").unwrap();
    git(r, &["add", "later.txt"]);
    git(r, &["commit", "-q", "-m", "later"]);
    let t = sch(
        r,
        &["--json", "coverage", "tests-for", "--files", "calc.py"],
    );
    let v: serde_json::Value = serde_json::from_str(&out(&t)).unwrap();
    assert_eq!(v["tests"][0]["stale"], true, "HEAD moved after collection");
    let t = sch(r, &["coverage", "tests-for", "--files", "calc.py"]);
    assert_eq!(out(&t), "test_add  (stale)\ntest_sub  (stale)\n");
}
