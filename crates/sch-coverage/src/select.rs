//! `tests_for`: which tests a change needs.
//!
//! Selection rules follow FalkorDB/Auryn `select_tests` (test_impact.py:2425-2815), re-implemented:
//!   * a changed function -> the tests that ran it (`direct`);
//!   * a changed function no test ran that is NEW code, or lives in a file no coverage run ever
//!     measured -> the tests of its nearest callers over CALLS edges, walking back at most 8 hops
//!     and stopping at the first caller some test ran (`via-callers`, `_tests_reaching` :1861-1902);
//!   * a changed function no test ran that is existing code in a measured file -> only reported as
//!     `uncovered` (the tests of its callers never entered it, :2760-2815);
//!   * a change outside any function -> the tests that ran any function of the file, plus every
//!     test of the file when it is itself a test file;
//!   * a changed file the index has no code for: docs/licence/lint configs select nothing, other
//!     files select the tests under their folder, or every test (`run_all`) at the repo top.

use crate::diff::{self, FileChange};
use crate::store::{self, CoveringTest, is_callable};
use anyhow::{Result, bail};
use sch_core::{EdgeKind, FileKind, SymbolRecord};
use sch_store::Store;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

/// Caller hops searched back from a changed function no test ran (reference `_STATIC_DEPTH`).
pub const CALLER_DEPTH: usize = 8;
/// Output bound: a selection never lists more tests than this.
pub const MAX_TESTS: usize = 5000;
const MAX_WHY: usize = 3;

#[derive(Debug, Clone)]
pub enum Target {
    /// Diff from where the branch left `REF` (git merge-base) to the working tree.
    MergeBase(String),
    /// Pre-computed new-side changed line ranges per file.
    Changes(Vec<FileChange>),
    /// Whole files.
    Files(Vec<String>),
    /// Index symbol ids.
    Symbols(Vec<i64>),
}

#[derive(Debug, Clone)]
pub struct TestsForSpec {
    pub repo_root: PathBuf,
    pub target: Target,
    /// HEAD to compare collection revs with; resolved with git when `None`.
    pub head_rev: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    Direct,
    ViaCallers,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct SelectedTest {
    pub test_id: String,
    pub test_file: Option<String>,
    pub granularity: String,
    pub reason: Reason,
    /// Its coverage was collected at a rev other than HEAD (and the diff was not widened to cover it).
    pub stale: bool,
    pub why: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Uncovered {
    pub symbol: String,
    pub file: String,
    pub line: u32,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct TestsFor {
    pub tests: Vec<SelectedTest>,
    pub uncovered: Vec<Uncovered>,
    /// The change needs every test (build file at the repo top): plain output prints nothing.
    pub run_all: bool,
    pub head_rev: Option<String>,
    pub base: Option<String>,
    /// The diff started at the older coverage rev instead of the merge base.
    pub widened: bool,
    pub truncated: bool,
}

pub const EXIT_UNCOVERED: i32 = 2;
pub const EXIT_RUN_ALL: i32 = 3;

impl TestsFor {
    /// 0 ok; 2 = `fail_on_uncovered` and a changed function no test runs; 3 = run every test.
    pub fn exit_code(&self, fail_on_uncovered: bool) -> i32 {
        if self.run_all {
            EXIT_RUN_ALL
        } else if fail_on_uncovered && !self.uncovered.is_empty() {
            EXIT_UNCOVERED
        } else {
            0
        }
    }

    /// One `test_id  (direct|via-callers|stale)` line per test; nothing at all when `run_all`.
    pub fn render_text(&self) -> String {
        if self.run_all {
            return String::new();
        }
        let mut s = String::new();
        for t in &self.tests {
            let label = if t.stale {
                "stale"
            } else if t.reason == Reason::ViaCallers {
                "via-callers"
            } else {
                "direct"
            };
            s.push_str(&format!("{}  ({label})\n", t.test_id));
        }
        s
    }
}

fn covers(ranges: &[(u32, u32)], start: u32, end: u32) -> bool {
    let mut rs: Vec<(u32, u32)> = ranges.to_vec();
    rs.sort_unstable();
    let mut next = start;
    for (a, b) in rs {
        if a > next {
            break;
        }
        if b >= next {
            if b >= end {
                return true;
            }
            next = b + 1;
        }
    }
    false
}

fn is_non_code(path: &str) -> bool {
    const DATA_DIRS: [&str; 12] = [
        "test",
        "tests",
        "testing",
        "testdata",
        "test_data",
        "fixtures",
        "__fixtures__",
        "data",
        "snapshots",
        "__snapshots__",
        "golden",
        "resources",
    ];
    let parts: Vec<&str> = path.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    let lower = name.to_ascii_lowercase();
    if parts.iter().any(|p| DATA_DIRS.contains(p)) {
        return false;
    }
    let stem = lower.split(['.', '-']).next().unwrap_or("");
    let prose = lower.ends_with(".md")
        || lower.ends_with(".rst")
        || lower.ends_with(".adoc")
        || parts.first().is_some_and(|d| *d == "doc" || *d == "docs")
        || [
            "readme",
            "changelog",
            "changes",
            "history",
            "news",
            "contributing",
            "code_of_conduct",
            "security",
            "support",
            "maintainers",
        ]
        .contains(&stem);
    let legal = [
        "license",
        "licence",
        "copying",
        "notice",
        "authors",
        "codeowners",
    ]
    .contains(&stem);
    let git_lint = [
        ".gitignore",
        ".gitattributes",
        ".mailmap",
        ".editorconfig",
        ".flake8",
        ".pylintrc",
        "pylintrc",
        ".codespellrc",
        ".clang-format",
        ".clang-tidy",
        "ruff.toml",
        ".ruff.toml",
        "rustfmt.toml",
        ".rustfmt.toml",
        "clippy.toml",
        ".pre-commit-config.yaml",
        ".pre-commit-config.yml",
        ".golangci.yml",
        ".golangci.yaml",
        ".rubocop.yml",
        ".swiftlint.yml",
    ]
    .contains(&lower.as_str())
        || lower.starts_with(".eslintrc")
        || lower.starts_with(".prettierrc")
        || lower.starts_with(".stylelintrc");
    prose || legal || git_lint
}

struct Selection {
    tests: BTreeMap<String, SelectedTest>,
    head: Option<String>,
    base: Option<String>,
}

impl Selection {
    fn add(&mut self, t: &CoveringTest, reason: Reason, why: String) {
        let stale = match (&self.head, &t.collected_rev) {
            (None, _) => false,
            (Some(_), None) => true,
            // coverage taken at the diff's own base describes the code the diff starts from: current
            (Some(h), Some(r)) => r != h && Some(r) != self.base.as_ref(),
        };
        let e = self
            .tests
            .entry(t.test_id.clone())
            .or_insert_with(|| SelectedTest {
                test_id: t.test_id.clone(),
                test_file: t.test_file.clone(),
                granularity: t.granularity.as_str().to_string(),
                reason,
                stale,
                why: Vec::new(),
            });
        if reason == Reason::Direct {
            e.reason = Reason::Direct;
        }
        if e.why.len() < MAX_WHY && !e.why.contains(&why) {
            e.why.push(why);
        }
    }
}

/// Reverse CALLS adjacency: callee id -> caller ids.
fn caller_index(store: &Store) -> Result<HashMap<i64, Vec<i64>>> {
    let mut m: HashMap<i64, Vec<i64>> = HashMap::new();
    for e in store.all_edges()? {
        if e.kind == EdgeKind::Calls && e.src_id != e.dst_id {
            m.entry(e.dst_id).or_default().push(e.src_id);
        }
    }
    Ok(m)
}

/// Tests that ran the nearest callers of `sym`: stops walking at the first caller a test ran.
fn tests_reaching(
    store: &Store,
    callers: &HashMap<i64, Vec<i64>>,
    sym: &SymbolRecord,
) -> Result<Vec<(CoveringTest, String)>> {
    let mut out = Vec::new();
    let mut seen: HashSet<i64> = HashSet::from([sym.id]);
    let mut q: VecDeque<(i64, usize)> = VecDeque::from([(sym.id, 0)]);
    while let Some((id, depth)) = q.pop_front() {
        if depth >= CALLER_DEPTH {
            continue;
        }
        for &c in callers.get(&id).into_iter().flatten() {
            if !seen.insert(c) {
                continue;
            }
            let Some(cs) = store.get_symbol_by_id(c)? else {
                continue;
            };
            let ran = store::tests_covering_symbol(store, &cs.file_path, &cs.name)?;
            if ran.is_empty() {
                q.push_back((c, depth + 1));
            } else {
                let why = format!("reaches {} over CALLS via {}", sym.name, cs.name);
                out.extend(ran.into_iter().map(|t| (t, why.clone())));
            }
        }
    }
    Ok(out)
}

/// Which tests does this change need? Reads the index and the stored coverage; never writes.
pub fn tests_for(store: &Store, spec: &TestsForSpec) -> Result<TestsFor> {
    let mut head = spec.head_rev.clone();
    let mut base = None;
    let mut widened = false;
    let changes: Vec<FileChange> = match &spec.target {
        Target::Changes(c) => c.clone(),
        Target::Files(f) => f.iter().map(|p| FileChange::whole(p)).collect(),
        Target::Symbols(ids) => {
            let mut v = Vec::new();
            for id in ids {
                let Some(s) = store.get_symbol_by_id(*id)? else {
                    bail!("no symbol with id {id} in the index");
                };
                v.push(FileChange {
                    path: s.file_path.clone(),
                    ranges: vec![(s.start_line, s.end_line)],
                });
            }
            v
        }
        Target::MergeBase(r) => {
            let h = diff::head_rev(&spec.repo_root)?;
            let mb = diff::merge_base(&spec.repo_root, r, "HEAD")?;
            let mut b = mb.clone();
            let revs: Vec<String> = store::collected_revs(store)?
                .into_iter()
                .flatten()
                .filter(|r| !r.ends_with("+dirty"))
                .collect();
            let older: Vec<&String> = revs
                .iter()
                .filter(|r| **r != mb && diff::is_ancestor(&spec.repo_root, r, &mb))
                .collect();
            if let Some(oldest) = older.iter().find(|c| {
                older
                    .iter()
                    .all(|o| diff::is_ancestor(&spec.repo_root, c, o))
            }) {
                b = (*oldest).clone();
                widened = true;
            }
            head.get_or_insert(h);
            base = Some(b.clone());
            diff::diff_since(&spec.repo_root, &b)?
        }
    };
    if head.is_none() {
        head = diff::head_rev(&spec.repo_root).ok();
    }
    let mut sel = Selection {
        tests: BTreeMap::new(),
        head: head.clone(),
        base: base.clone(),
    };
    let mut out = TestsFor {
        head_rev: head,
        base,
        widened,
        ..TestsFor::default()
    };
    let callers = caller_index(store)?;
    for ch in &changes {
        let indexed = store
            .get_file(&ch.path)?
            .filter(|f| f.kind == FileKind::Code);
        let Some(_) = indexed else {
            if is_non_code(&ch.path) {
                continue;
            }
            let dir = ch.path.rsplit_once('/').map_or("", |(d, _)| d);
            if dir.is_empty() {
                out.run_all = true;
            } else {
                for t in store::tests_under_dir(store, dir)? {
                    sel.add(
                        &t,
                        Reason::Direct,
                        format!("under folder of changed {}", ch.path),
                    );
                }
            }
            continue;
        };
        let syms: Vec<SymbolRecord> = store
            .get_symbols_in_file(&ch.path)?
            .into_iter()
            .filter(|s| is_callable(&s.kind))
            .collect();
        let mut changed: BTreeMap<i64, &SymbolRecord> = BTreeMap::new();
        for &(lo, hi) in &ch.ranges {
            let hit: Vec<&SymbolRecord> = syms
                .iter()
                .filter(|s| s.start_line <= hi && s.end_line >= lo)
                .collect();
            if hit.is_empty() {
                let mut found = store::tests_covering_file(store, &ch.path)?;
                found.extend(store::tests_in_test_file(store, &ch.path)?);
                if found.is_empty() && !store::is_measured(store, &ch.path)? {
                    out.uncovered.push(Uncovered {
                        symbol: format!("{}:{lo} (outside any function)", ch.path),
                        file: ch.path.clone(),
                        line: lo,
                    });
                }
                for t in found {
                    sel.add(
                        &t,
                        Reason::Direct,
                        format!("{}:{lo} outside any function", ch.path),
                    );
                }
            }
            changed.extend(hit.into_iter().map(|s| (s.id, s)));
        }
        let measured = store::is_measured(store, &ch.path)?;
        for s in changed.values() {
            let ran = store::tests_covering_symbol(store, &ch.path, &s.name)?;
            if !ran.is_empty() {
                for t in ran {
                    sel.add(&t, Reason::Direct, format!("covers {}", s.name));
                }
                continue;
            }
            let is_new = covers(&ch.ranges, s.start_line, s.end_line);
            let mut reached = false;
            if is_new || !measured {
                for (t, why) in tests_reaching(store, &callers, s)? {
                    reached = true;
                    sel.add(&t, Reason::ViaCallers, why);
                }
            }
            if !reached {
                out.uncovered.push(Uncovered {
                    symbol: s.fqname.clone(),
                    file: ch.path.clone(),
                    line: s.start_line,
                });
            }
        }
    }
    let mut tests: Vec<SelectedTest> = sel.tests.into_values().collect();
    if tests.len() > MAX_TESTS {
        tests.truncate(MAX_TESTS);
        out.truncated = true;
    }
    out.tests = tests;
    out.uncovered
        .sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FileCoverage, Granularity, TestCoverage};
    use crate::store::fixtures::*;
    use crate::store::{IngestMeta, ingest};
    use std::path::Path;

    fn cov(test: &str, tfile: &str, files: &[(&str, &[u32])]) -> TestCoverage {
        let mut fc = FileCoverage::new();
        for (p, ls) in files {
            fc.insert(p.to_string(), ls.iter().copied().collect());
        }
        TestCoverage {
            test_id: test.into(),
            test_file: Some(tfile.into()),
            granularity: Granularity::Test,
            files: fc,
        }
    }

    fn collected(rev: &str) -> Store {
        let s = project();
        ingest(
            &s,
            &[
                cov(
                    "t::test_add",
                    "tests/test_calc.py",
                    &[("src/calc.py", &[3, 4]), ("tests/test_calc.py", &[1, 2])],
                ),
                cov(
                    "t::test_sub",
                    "tests/test_calc.py",
                    &[("src/calc.py", &[8, 9]), ("tests/test_calc.py", &[5])],
                ),
            ],
            Path::new("/w"),
            &IngestMeta {
                rev: Some(rev.into()),
                at: 1,
            },
        )
        .unwrap();
        s
    }

    fn spec(target: Target) -> TestsForSpec {
        TestsForSpec {
            repo_root: PathBuf::from("/nonexistent"),
            target,
            head_rev: Some("H".into()),
        }
    }

    fn ids(r: &TestsFor) -> Vec<(String, Reason)> {
        r.tests
            .iter()
            .map(|t| (t.test_id.clone(), t.reason))
            .collect()
    }

    fn ch(path: &str, a: u32, b: u32) -> Target {
        Target::Changes(vec![FileChange {
            path: path.into(),
            ranges: vec![(a, b)],
        }])
    }

    #[test]
    fn changed_function_selects_exactly_its_covering_tests() {
        let s = collected("H");
        let r = tests_for(&s, &spec(ch("src/calc.py", 4, 4))).unwrap();
        assert_eq!(ids(&r), vec![("t::test_add".into(), Reason::Direct)]);
        assert!(r.uncovered.is_empty());
        let r = tests_for(&s, &spec(ch("src/calc.py", 9, 9))).unwrap();
        assert_eq!(ids(&r), vec![("t::test_sub".into(), Reason::Direct)]);
    }

    #[test]
    fn existing_uncovered_function_in_measured_file_is_only_reported() {
        let s = collected("H");
        let r = tests_for(&s, &spec(ch("src/calc.py", 14, 14))).unwrap();
        assert!(
            r.tests.is_empty(),
            "callers never entered it: {:?}",
            r.tests
        );
        assert_eq!(r.uncovered.len(), 1);
        assert_eq!(r.uncovered[0].symbol, "src/calc.py::mul");
        assert_eq!(r.exit_code(true), EXIT_UNCOVERED);
        assert_eq!(r.exit_code(false), 0);
    }

    #[test]
    fn existing_uncovered_function_with_a_covered_caller_still_selects_nothing() {
        let mut s = collected("H");
        let (add, mul) = (id(&s, "src/calc.py", "add"), id(&s, "src/calc.py", "mul"));
        calls(&mut s, add, mul); // add (covered) calls mul, but no test ever entered mul
        let r = tests_for(&s, &spec(ch("src/calc.py", 14, 14))).unwrap();
        assert!(
            r.tests.is_empty(),
            "the tests that ran add never entered mul: {:?}",
            r.tests
        );
        assert_eq!(r.uncovered.len(), 1);
    }

    #[test]
    fn caller_walk_returns_only_the_nearest_covered_callers() {
        let mut s = Store::open_in_memory().unwrap();
        put(
            &mut s,
            "m.py",
            vec![
                sym("m.py", "outer", 1, 5),
                sym("m.py", "mid", 11, 15),
                sym("m.py", "leaf", 21, 25),
            ],
        );
        let (o, m, l) = (
            id(&s, "m.py", "outer"),
            id(&s, "m.py", "mid"),
            id(&s, "m.py", "leaf"),
        );
        calls(&mut s, o, m);
        calls(&mut s, m, l); // outer -> mid -> leaf
        ingest(
            &s,
            &[
                cov("t_outer", "t.py", &[("m.py", &[2])]),
                cov("t_mid", "t.py", &[("m.py", &[12])]),
            ],
            Path::new("/w"),
            &IngestMeta {
                rev: Some("H".into()),
                at: 1,
            },
        )
        .unwrap();
        let r = tests_for(&s, &spec(ch("m.py", 21, 25))).unwrap();
        assert_eq!(
            ids(&r),
            vec![("t_mid".into(), Reason::ViaCallers)],
            "t_outer runs outer, which t_mid already covers"
        );
    }

    #[test]
    fn new_uncovered_function_falls_back_to_nearest_covered_callers() {
        let mut s = collected("H");
        // new function helper(20-22) in a covered file, called by add (covered by test_add)
        put(
            &mut s,
            "src/calc.py",
            vec![
                sym("src/calc.py", "add", 3, 5),
                sym("src/calc.py", "sub", 8, 10),
                sym("src/calc.py", "mul", 13, 15),
                sym("src/calc.py", "helper", 20, 22),
            ],
        );
        let (add, helper) = (
            id(&s, "src/calc.py", "add"),
            id(&s, "src/calc.py", "helper"),
        );
        calls(&mut s, add, helper);
        let r = tests_for(&s, &spec(ch("src/calc.py", 20, 22))).unwrap();
        assert_eq!(
            ids(&r),
            vec![("t::test_add".into(), Reason::ViaCallers)],
            "{r:?}"
        );
        assert!(r.uncovered.is_empty());
        assert_eq!(r.render_text(), "t::test_add  (via-callers)\n");
    }

    #[test]
    fn callers_walk_stops_at_first_covered_caller_and_is_depth_bounded() {
        let mut s = Store::open_in_memory().unwrap();
        let names: Vec<String> = (0..12).map(|i| format!("f{i}")).collect();
        put(
            &mut s,
            "m.py",
            names
                .iter()
                .enumerate()
                .map(|(i, n)| sym("m.py", n, i as u32 * 10 + 1, i as u32 * 10 + 5))
                .collect(),
        );
        let id_of = |s: &Store, n: &str| id(s, "m.py", n);
        for w in names.windows(2) {
            let (a, b) = (id_of(&s, &w[0]), id_of(&s, &w[1]));
            calls(&mut s, a, b); // f0 -> f1 -> ... -> f11
        }
        // f0 is covered; f11 is new and is 11 hops away: beyond the depth bound
        ingest(
            &s,
            &[cov("t0", "t.py", &[("m.py", &[2])])],
            Path::new("/w"),
            &IngestMeta {
                rev: Some("H".into()),
                at: 1,
            },
        )
        .unwrap();
        let far = tests_for(&s, &spec(ch("m.py", 111, 115))).unwrap();
        assert!(far.tests.is_empty());
        assert_eq!(far.uncovered.len(), 1);
        let near = tests_for(&s, &spec(ch("m.py", 71, 75))).unwrap(); // f7: 7 hops from f0
        assert_eq!(ids(&near), vec![("t0".into(), Reason::ViaCallers)]);
    }

    #[test]
    fn unmeasured_file_walks_callers_even_for_existing_code() {
        let mut s = collected("H");
        // app.py was never measured: with no covered caller, `run` is only reported ...
        let r = tests_for(&s, &spec(ch("src/app.py", 2, 2))).unwrap();
        assert!(r.tests.is_empty());
        assert_eq!(r.uncovered[0].symbol, "src/app.py::run");
        // ... and once a covered test function calls it, that test is found over CALLS
        let (t, run) = (
            id(&s, "tests/test_calc.py", "test_add"),
            id(&s, "src/app.py", "run"),
        );
        calls(&mut s, t, run);
        let r = tests_for(&s, &spec(ch("src/app.py", 2, 2))).unwrap();
        assert_eq!(ids(&r), vec![("t::test_add".into(), Reason::ViaCallers)]);
    }

    #[test]
    fn change_outside_any_function_selects_tests_covering_any_function_of_file() {
        let s = collected("H");
        let r = tests_for(&s, &spec(ch("src/calc.py", 1, 1))).unwrap();
        let got: Vec<String> = r.tests.iter().map(|t| t.test_id.clone()).collect();
        assert_eq!(got, vec!["t::test_add", "t::test_sub"]);
    }

    #[test]
    fn symbols_and_files_targets() {
        let s = collected("H");
        let sub = id(&s, "src/calc.py", "sub");
        assert_eq!(
            ids(&tests_for(&s, &spec(Target::Symbols(vec![sub]))).unwrap()),
            vec![("t::test_sub".into(), Reason::Direct)]
        );
        let r = tests_for(&s, &spec(Target::Files(vec!["src/calc.py".into()]))).unwrap();
        assert_eq!(r.tests.len(), 2);
        assert_eq!(
            r.uncovered.len(),
            1,
            "mul: whole file is new code but no caller ran it"
        );
        assert!(tests_for(&s, &spec(Target::Symbols(vec![9999]))).is_err());
    }

    #[test]
    fn changed_test_function_selects_itself() {
        let s = collected("H");
        let r = tests_for(&s, &spec(ch("tests/test_calc.py", 6, 6))).unwrap();
        assert_eq!(ids(&r), vec![("t::test_sub".into(), Reason::Direct)]);
    }

    #[test]
    fn non_code_unindexed_and_run_all_rules() {
        let s = collected("H");
        let one = |p: &str| {
            tests_for(
                &s,
                &spec(Target::Changes(vec![FileChange {
                    path: p.into(),
                    ranges: vec![(1, 1)],
                }])),
            )
            .unwrap()
        };
        for p in [
            "README.md",
            "docs/guide.txt",
            "LICENSE",
            ".gitignore",
            "CHANGELOG.rst",
            ".eslintrc.json",
        ] {
            let r = one(p);
            assert!(r.tests.is_empty() && !r.run_all, "{p}");
        }
        assert!(one("Makefile").run_all);
        assert_eq!(one("Makefile").exit_code(false), EXIT_RUN_ALL);
        assert_eq!(one("Makefile").render_text(), "");
        let r = one("tests/conftest.ini");
        assert_eq!(r.tests.len(), 2, "tests under the folder");
        assert!(
            !is_non_code("tests/README.md"),
            "docs under a tests folder are test data"
        );
    }

    #[test]
    fn staleness_flags_other_revs_and_unknown() {
        let s = collected("OLD");
        let r = tests_for(&s, &spec(ch("src/calc.py", 4, 4))).unwrap();
        assert!(r.tests[0].stale);
        assert_eq!(r.render_text(), "t::test_add  (stale)\n");
        let s = collected("H");
        assert!(!tests_for(&s, &spec(ch("src/calc.py", 4, 4))).unwrap().tests[0].stale);
        let s = collected("H+dirty");
        assert!(tests_for(&s, &spec(ch("src/calc.py", 4, 4))).unwrap().tests[0].stale);
    }

    fn git(r: &std::path::Path, a: &[&str]) -> String {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(r)
            .args([
                "-c",
                "user.email=a@b",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(a)
            .output()
            .unwrap();
        assert!(
            o.status.success(),
            "{a:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        String::from_utf8_lossy(&o.stdout).trim().to_string()
    }

    fn edit_line(r: &std::path::Path, file: &str, line: usize, text: &str) {
        let p = r.join(file);
        let mut ls: Vec<String> = std::fs::read_to_string(&p)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        ls[line - 1] = text.to_string();
        std::fs::write(&p, ls.join("\n") + "\n").unwrap();
    }

    /// src/calc.py laid out like the fixture project: add 3-5, sub 8-10, mul 13-15.
    fn calc_repo() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        git(r, &["init", "-q", "-b", "main"]);
        std::fs::create_dir_all(r.join("src")).unwrap();
        let body: Vec<String> = (1..=15).map(|i| format!("# line {i}")).collect();
        std::fs::write(r.join("src/calc.py"), body.join("\n") + "\n").unwrap();
        git(r, &["add", "."]);
        git(r, &["commit", "-q", "-m", "c1"]);
        d
    }

    #[test]
    fn merge_base_diff_widens_to_the_older_coverage_rev() {
        let d = calc_repo();
        let r = d.path();
        let c1 = git(r, &["rev-parse", "HEAD"]);
        let s = collected(&c1);
        // main moves on (sub changes) after coverage was collected at c1
        edit_line(r, "src/calc.py", 9, "x = 9");
        git(r, &["commit", "-q", "-am", "c2 sub"]);
        git(r, &["checkout", "-q", "-b", "feature"]);
        edit_line(r, "src/calc.py", 4, "x = 4");
        git(r, &["commit", "-q", "-am", "c3 add"]);
        let sp = TestsForSpec {
            repo_root: r.to_path_buf(),
            target: Target::MergeBase("main".into()),
            head_rev: None,
        };
        let res = tests_for(&s, &sp).unwrap();
        assert!(
            res.widened,
            "coverage rev c1 is an ancestor of the merge base"
        );
        assert_eq!(res.base.as_deref(), Some(c1.as_str()));
        let got: Vec<&str> = res.tests.iter().map(|t| t.test_id.as_str()).collect();
        assert_eq!(
            got,
            vec!["t::test_add", "t::test_sub"],
            "c2's change to sub would be missed from the plain merge base"
        );
        assert!(
            res.tests.iter().all(|t| !t.stale),
            "diffed from the coverage rev itself: not stale"
        );
    }

    #[test]
    fn coverage_from_an_unrelated_rev_is_flagged_stale_and_not_widened() {
        let d = calc_repo();
        let r = d.path();
        let s = collected("0123456789abcdef0123456789abcdef01234567");
        git(r, &["checkout", "-q", "-b", "feature"]);
        edit_line(r, "src/calc.py", 4, "x = 4");
        git(r, &["commit", "-q", "-am", "c2"]);
        let sp = TestsForSpec {
            repo_root: r.to_path_buf(),
            target: Target::MergeBase("main".into()),
            head_rev: None,
        };
        let res = tests_for(&s, &sp).unwrap();
        assert!(!res.widened);
        assert_eq!(res.tests.len(), 1);
        assert!(res.tests[0].stale);
        assert_eq!(res.render_text(), "t::test_add  (stale)\n");
    }

    #[test]
    fn coverage_at_the_merge_base_is_current_not_stale() {
        let d = calc_repo();
        let r = d.path();
        let c1 = git(r, &["rev-parse", "HEAD"]);
        let s = collected(&c1);
        git(r, &["checkout", "-q", "-b", "feature"]);
        edit_line(r, "src/calc.py", 4, "x = 4");
        git(r, &["commit", "-q", "-am", "c2"]);
        let sp = TestsForSpec {
            repo_root: r.to_path_buf(),
            target: Target::MergeBase("main".into()),
            head_rev: None,
        };
        let res = tests_for(&s, &sp).unwrap();
        assert!(!res.widened && !res.tests[0].stale, "{res:?}");
        assert_eq!(res.render_text(), "t::test_add  (direct)\n");
    }

    #[test]
    fn covers_helper() {
        assert!(covers(&[(1, 10)], 3, 5));
        assert!(covers(&[(1, 4), (5, 9)], 3, 8));
        assert!(!covers(&[(1, 4), (6, 9)], 3, 8));
        assert!(!covers(&[], 3, 8));
        assert!(covers(&[(1, u32::MAX)], 7, 8));
    }
}
