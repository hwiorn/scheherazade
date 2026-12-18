//! Persistence for per-test coverage in the `test_cover` table (created by the sch-store
//! migration). Coverage lines are mapped to the index's function/method spans at ingest time;
//! rows keep the line ranges, the symbol (id + `file::name`) and the git rev they were collected at.
//!
//! Reference: Auryn stores one COVERS edge per (test, function) and replaces a test's edges when its
//! coverage is ingested again (`ingest_coverage`, test_impact.py:616-745); same replace semantics here.

use crate::model::{Granularity, TestCoverage, line_ranges};
use anyhow::{Context, Result, bail};
use rusqlite::params;
use sch_core::SymbolRecord;
use sch_store::Store;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

/// Provenance stamped on every row of one ingest.
#[derive(Debug, Clone)]
pub struct IngestMeta {
    pub rev: Option<String>,
    pub at: i64,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, serde::Serialize)]
pub struct IngestReport {
    pub tests: usize,
    pub rows: usize,
    /// Reported source files that are not in the index (vendored code, build output, ...).
    pub skipped_files: Vec<String>,
}

/// A symbol is covered at function level: only functions and methods own lines.
pub fn is_callable(kind: &str) -> bool {
    matches!(kind, "function" | "method")
}

/// Maps a reported path to an indexed one: strips the repo root and `./`, then accepts an exact
/// match or a unique suffix match either way (Go import paths, JaCoCo package paths).
pub fn resolve_path(raw: &str, repo_root: &Path, known: &HashSet<String>) -> Option<String> {
    let mut p = raw.replace('\\', "/");
    let root = repo_root.to_string_lossy().replace('\\', "/");
    let root = root.trim_end_matches('/');
    if !root.is_empty()
        && let Some(rest) = p.strip_prefix(root)
        && rest.starts_with('/')
    {
        p = rest.trim_start_matches('/').to_string();
    }
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.to_string();
    }
    if known.contains(&p) {
        return Some(p);
    }
    let reported_is_longer: Vec<&String> = known
        .iter()
        .filter(|k| p.ends_with(&format!("/{k}")))
        .collect();
    if let Some(best) = reported_is_longer.iter().max_by_key(|k| k.len()) {
        return Some((*best).clone());
    }
    let mut known_is_longer = known.iter().filter(|k| k.ends_with(&format!("/{p}")));
    match (known_is_longer.next(), known_is_longer.next()) {
        (Some(only), None) => Some(only.clone()),
        _ => None,
    }
}

/// Index of the innermost function/method whose span holds `line`.
pub fn innermost_index(spans: &[SymbolRecord], line: u32) -> Option<usize> {
    spans
        .iter()
        .enumerate()
        .filter(|(_, s)| s.start_line <= line && line <= s.end_line)
        .min_by_key(|(_, s)| s.end_line - s.start_line)
        .map(|(i, _)| i)
}

pub fn symbol_fq(file: &str, name: &str) -> String {
    format!("{file}::{name}")
}

/// Replaces the stored coverage of every given test, atomically: either all tests are stored or
/// none (wrong coverage is worse than none).
pub fn ingest(
    store: &Store,
    tests: &[TestCoverage],
    repo_root: &Path,
    meta: &IngestMeta,
) -> Result<IngestReport> {
    if tests.is_empty() {
        bail!("no test coverage to ingest");
    }
    let known: HashSet<String> = store.list_files()?.into_iter().map(|f| f.path).collect();
    let mut spans: BTreeMap<String, Vec<SymbolRecord>> = BTreeMap::new();
    let mut skipped: BTreeSet<String> = BTreeSet::new();
    let conn = store.connection();
    let tx = conn
        .unchecked_transaction()
        .context("begin test_cover transaction")?;
    let mut report = IngestReport {
        tests: tests.len(),
        ..IngestReport::default()
    };
    for t in tests {
        tx.execute(
            "DELETE FROM test_cover WHERE test_id = ?1",
            params![t.test_id],
        )?;
        let mut merged: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();
        for (raw, lines) in &t.files {
            match resolve_path(raw, repo_root, &known) {
                Some(p) => merged.entry(p).or_default().extend(lines.iter().copied()),
                None => {
                    skipped.insert(raw.clone());
                }
            }
        }
        for (file, lines) in merged {
            if !spans.contains_key(&file) {
                let callable: Vec<SymbolRecord> = store
                    .get_symbols_in_file(&file)?
                    .into_iter()
                    .filter(|s| is_callable(&s.kind))
                    .collect();
                spans.insert(file.clone(), callable);
            }
            let fs = &spans[&file];
            let mut by_owner: BTreeMap<Option<usize>, BTreeSet<u32>> = BTreeMap::new();
            for l in lines {
                let owner = innermost_index(fs, l);
                by_owner.entry(owner).or_default().insert(l);
            }
            for (owner, ls) in by_owner {
                let (sid, sfq) = match owner {
                    Some(i) => (Some(fs[i].id), Some(symbol_fq(&file, &fs[i].name))),
                    None => (None, None),
                };
                for (a, b) in line_ranges(&ls) {
                    tx.execute(
                        "INSERT INTO test_cover (test_id, test_file, source_file, symbol_id, symbol_fq,
                             line_start, line_end, granularity, collected_rev, collected_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            t.test_id,
                            t.test_file,
                            file,
                            sid,
                            sfq,
                            a,
                            b,
                            t.granularity.as_str(),
                            meta.rev,
                            meta.at
                        ],
                    )?;
                    report.rows += 1;
                }
            }
        }
    }
    tx.commit().context("commit test_cover transaction")?;
    report.skipped_files = skipped.into_iter().collect();
    Ok(report)
}

/// One test that ran some code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoveringTest {
    pub test_id: String,
    pub test_file: Option<String>,
    pub granularity: Granularity,
    pub collected_rev: Option<String>,
}

fn collect_tests(
    store: &Store,
    sql: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<Vec<CoveringTest>> {
    let mut stmt = store.connection().prepare(sql)?;
    let rows = stmt.query_map(args, |r| {
        Ok(CoveringTest {
            test_id: r.get(0)?,
            test_file: r.get(1)?,
            granularity: Granularity::parse(&r.get::<_, String>(2)?).unwrap_or(Granularity::Test),
            collected_rev: r.get(3)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

const SELECT_TESTS: &str = "SELECT test_id, test_file, granularity, collected_rev FROM test_cover";

/// Tests that ran the function `file::name` (any of its lines).
pub fn tests_covering_symbol(store: &Store, file: &str, name: &str) -> Result<Vec<CoveringTest>> {
    collect_tests(
        store,
        &format!(
            "{SELECT_TESTS} WHERE source_file = ?1 AND symbol_fq = ?2
             GROUP BY test_id ORDER BY test_id"
        ),
        &[&file, &symbol_fq(file, name)],
    )
}

/// Tests that ran any function of the file ("measured" file).
pub fn tests_covering_file(store: &Store, file: &str) -> Result<Vec<CoveringTest>> {
    collect_tests(
        store,
        &format!(
            "{SELECT_TESTS} WHERE source_file = ?1 AND symbol_fq IS NOT NULL
             GROUP BY test_id ORDER BY test_id"
        ),
        &[&file],
    )
}

/// Whether any coverage run measured the file at all.
pub fn is_measured(store: &Store, file: &str) -> Result<bool> {
    Ok(store.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM test_cover WHERE source_file = ?1)",
        params![file],
        |r| r.get::<_, i64>(0),
    )? != 0)
}

/// Every test of one test file.
pub fn tests_in_test_file(store: &Store, test_file: &str) -> Result<Vec<CoveringTest>> {
    collect_tests(
        store,
        &format!("{SELECT_TESTS} WHERE test_file = ?1 GROUP BY test_id ORDER BY test_id"),
        &[&test_file],
    )
}

/// Every test whose test file lives under `dir` (`""` = anywhere).
pub fn tests_under_dir(store: &Store, dir: &str) -> Result<Vec<CoveringTest>> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{}/", dir.trim_end_matches('/'))
    };
    let all = collect_tests(
        store,
        &format!("{SELECT_TESTS} WHERE test_file IS NOT NULL GROUP BY test_id ORDER BY test_id"),
        &[],
    )?;
    Ok(all
        .into_iter()
        .filter(|t| {
            t.test_file
                .as_deref()
                .is_some_and(|f| f.starts_with(&prefix))
        })
        .collect())
}

/// Distinct revs coverage was collected at (None = recorded without a known rev).
pub fn collected_revs(store: &Store) -> Result<Vec<Option<String>>> {
    let mut stmt = store
        .connection()
        .prepare("SELECT DISTINCT collected_rev FROM test_cover ORDER BY 1")?;
    let rows = stmt.query_map([], |r| r.get::<_, Option<String>>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

#[cfg(test)]
pub(crate) mod fixtures {
    use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, FileStat, SymbolRecord};
    use sch_store::Store;

    pub fn sym(file: &str, name: &str, start: u32, end: u32) -> SymbolRecord {
        SymbolRecord {
            id: 0,
            file_id: 0,
            file_path: file.into(),
            name: name.into(),
            fqname: format!("{file}::{name}"),
            kind: "function".into(),
            signature: format!("def {name}()"),
            start_line: start,
            end_line: end,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: name.starts_with("test_"),
            deprioritize_weight: 1.0,
        }
    }

    pub fn put(store: &mut Store, file: &str, syms: Vec<SymbolRecord>) {
        let stat = FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        };
        store
            .commit_code_file(file, "python", &stat, "h", "r", &syms, &[])
            .unwrap();
    }

    pub fn id(store: &Store, file: &str, name: &str) -> i64 {
        store
            .get_symbols_in_file(file)
            .unwrap()
            .into_iter()
            .find(|s| s.name == name)
            .unwrap()
            .id
    }

    pub fn calls(store: &mut Store, from: i64, to: i64) {
        store
            .upsert_edge(&EdgeRecord {
                src_id: from,
                dst_id: to,
                kind: EdgeKind::Calls,
                provenance: EdgeProvenance::Extracted,
                confidence: 1.0,
            })
            .unwrap();
    }

    /// calc.py: add(3-5) sub(8-10) mul(13-15) top-level lines 1,2,6,7 outside functions;
    /// app.py: run(1-4) calls add; tests/test_calc.py: test_add(1-3), test_sub(5-7)
    pub fn project() -> Store {
        let mut s = Store::open_in_memory().unwrap();
        put(
            &mut s,
            "src/calc.py",
            vec![
                sym("src/calc.py", "add", 3, 5),
                sym("src/calc.py", "sub", 8, 10),
                sym("src/calc.py", "mul", 13, 15),
            ],
        );
        put(&mut s, "src/app.py", vec![sym("src/app.py", "run", 1, 4)]);
        put(
            &mut s,
            "tests/test_calc.py",
            vec![
                sym("tests/test_calc.py", "test_add", 1, 3),
                sym("tests/test_calc.py", "test_sub", 5, 7),
            ],
        );
        let (run, add) = (id(&s, "src/app.py", "run"), id(&s, "src/calc.py", "add"));
        calls(&mut s, run, add);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;
    use crate::model::FileCoverage;

    fn cov(
        test: &str,
        tfile: Option<&str>,
        g: Granularity,
        files: &[(&str, &[u32])],
    ) -> TestCoverage {
        let mut fc = FileCoverage::new();
        for (p, ls) in files {
            fc.insert(p.to_string(), ls.iter().copied().collect());
        }
        TestCoverage {
            test_id: test.into(),
            test_file: tfile.map(str::to_string),
            granularity: g,
            files: fc,
        }
    }

    fn meta(rev: &str) -> IngestMeta {
        IngestMeta {
            rev: Some(rev.into()),
            at: 100,
        }
    }

    #[test]
    fn migration_creates_table_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("a.db");
        drop(Store::open(&db).unwrap());
        let s = Store::open(&db).unwrap();
        assert!(!is_measured(&s, "x").unwrap());
        let cols: Vec<String> = s
            .connection()
            .prepare("SELECT name FROM pragma_table_info('test_cover')")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        for c in [
            "test_id",
            "test_file",
            "source_file",
            "symbol_id",
            "line_start",
            "line_end",
            "granularity",
            "collected_rev",
            "collected_at",
        ] {
            assert!(cols.iter().any(|x| x == c), "missing column {c}: {cols:?}");
        }
    }

    #[test]
    fn lines_map_to_innermost_symbol_and_outside_lines_to_null() {
        let s = project();
        let t = cov(
            "tests/test_calc.py::test_add",
            Some("tests/test_calc.py"),
            Granularity::Test,
            &[("src/calc.py", &[1, 3, 4, 9])],
        );
        let r = ingest(&s, &[t], Path::new("/w"), &meta("abc")).unwrap();
        assert_eq!(r.rows, 3);
        let add = tests_covering_symbol(&s, "src/calc.py", "add").unwrap();
        assert_eq!(add.len(), 1);
        assert_eq!(add[0].test_id, "tests/test_calc.py::test_add");
        assert_eq!(add[0].collected_rev.as_deref(), Some("abc"));
        assert_eq!(
            tests_covering_symbol(&s, "src/calc.py", "sub")
                .unwrap()
                .len(),
            1,
            "line 9 is in sub"
        );
        assert!(
            tests_covering_symbol(&s, "src/calc.py", "mul")
                .unwrap()
                .is_empty()
        );
        let (sid, fq): (Option<i64>, Option<String>) = s
            .connection()
            .query_row(
                "SELECT symbol_id, symbol_fq FROM test_cover WHERE line_start = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(
            sid.is_none() && fq.is_none(),
            "line 1 is outside any function"
        );
    }

    #[test]
    fn first_and_last_line_of_a_span_belong_to_it() {
        let s = project();
        let t = cov("t", None, Granularity::Test, &[("src/calc.py", &[5, 8])]);
        ingest(&s, &[t], Path::new("/w"), &meta("r")).unwrap();
        assert_eq!(
            tests_covering_symbol(&s, "src/calc.py", "add")
                .unwrap()
                .len(),
            1,
            "line 5 is add's last line"
        );
        assert_eq!(
            tests_covering_symbol(&s, "src/calc.py", "sub")
                .unwrap()
                .len(),
            1,
            "line 8 is sub's first line"
        );
    }

    #[test]
    fn nested_function_takes_innermost() {
        let mut s = Store::open_in_memory().unwrap();
        put(
            &mut s,
            "a.py",
            vec![sym("a.py", "outer", 1, 10), sym("a.py", "inner", 3, 5)],
        );
        ingest(
            &s,
            &[cov("t", None, Granularity::Test, &[("a.py", &[4, 8])])],
            Path::new("/w"),
            &meta("r"),
        )
        .unwrap();
        assert_eq!(tests_covering_symbol(&s, "a.py", "inner").unwrap().len(), 1);
        assert_eq!(tests_covering_symbol(&s, "a.py", "outer").unwrap().len(), 1);
        let rows: i64 = s
            .connection()
            .query_row("SELECT COUNT(*) FROM test_cover", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 2, "line 4 -> inner only, line 8 -> outer only");
    }

    #[test]
    fn reingest_replaces_a_tests_rows_and_leaves_others() {
        let s = project();
        let a = cov("a", None, Granularity::Test, &[("src/calc.py", &[3])]);
        let b = cov("b", None, Granularity::Test, &[("src/calc.py", &[3])]);
        ingest(&s, &[a, b], Path::new("/w"), &meta("r1")).unwrap();
        ingest(
            &s,
            &[cov("a", None, Granularity::Test, &[("src/calc.py", &[9])])],
            Path::new("/w"),
            &meta("r2"),
        )
        .unwrap();
        let add: Vec<_> = tests_covering_symbol(&s, "src/calc.py", "add")
            .unwrap()
            .into_iter()
            .map(|t| t.test_id)
            .collect();
        assert_eq!(add, vec!["b"]);
        assert_eq!(
            tests_covering_symbol(&s, "src/calc.py", "sub").unwrap()[0].test_id,
            "a"
        );
        assert_eq!(
            collected_revs(&s).unwrap(),
            vec![Some("r1".into()), Some("r2".into())]
        );
    }

    #[test]
    fn unindexed_files_are_reported_not_stored_and_paths_resolve() {
        let s = project();
        let t = cov(
            "t",
            None,
            Granularity::File,
            &[
                ("/w/src/calc.py", &[3]),
                ("vendor/x.py", &[1]),
                ("example.com/m/src/app.py", &[1]),
            ],
        );
        let r = ingest(&s, &[t], Path::new("/w"), &meta("r")).unwrap();
        assert_eq!(r.skipped_files, vec!["vendor/x.py"]);
        assert_eq!(
            tests_covering_symbol(&s, "src/calc.py", "add").unwrap()[0].granularity,
            Granularity::File
        );
        assert_eq!(
            tests_covering_symbol(&s, "src/app.py", "run")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn empty_ingest_is_an_error() {
        let s = project();
        assert!(ingest(&s, &[], Path::new("/w"), &meta("r")).is_err());
    }

    #[test]
    fn resolve_path_rules() {
        let known: HashSet<String> = ["src/a.py", "pkg/src/a.py", "calc/calc.go"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let r = Path::new("/w");
        assert_eq!(
            resolve_path("./src/a.py", r, &known).as_deref(),
            Some("src/a.py")
        );
        assert_eq!(
            resolve_path("/w/src/a.py", r, &known).as_deref(),
            Some("src/a.py")
        );
        assert_eq!(
            resolve_path("mod/calc/calc.go", r, &known).as_deref(),
            Some("calc/calc.go")
        );
        assert_eq!(resolve_path("a.py", r, &known), None, "ambiguous suffix");
        assert_eq!(resolve_path("/elsewhere/z.py", r, &known), None);
    }

    #[test]
    fn folder_and_file_queries() {
        let s = project();
        ingest(
            &s,
            &[
                cov(
                    "tests/test_calc.py::test_add",
                    Some("tests/test_calc.py"),
                    Granularity::Test,
                    &[("src/calc.py", &[3])],
                ),
                cov(
                    "tests/sub/test_x.py::test_x",
                    Some("tests/sub/test_x.py"),
                    Granularity::Test,
                    &[("src/app.py", &[2])],
                ),
            ],
            Path::new("/w"),
            &meta("r"),
        )
        .unwrap();
        assert_eq!(
            tests_in_test_file(&s, "tests/test_calc.py").unwrap().len(),
            1
        );
        assert_eq!(tests_under_dir(&s, "tests/sub").unwrap().len(), 1);
        assert_eq!(tests_under_dir(&s, "tests").unwrap().len(), 2);
        assert_eq!(tests_under_dir(&s, "").unwrap().len(), 2);
        assert_eq!(tests_covering_file(&s, "src/app.py").unwrap().len(), 1);
        assert!(is_measured(&s, "src/app.py").unwrap());
        assert!(!is_measured(&s, "src/zzz.py").unwrap());
    }
}
