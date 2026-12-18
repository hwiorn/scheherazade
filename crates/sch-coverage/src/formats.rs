//! Coverage file parsers: LCOV, Cobertura XML, istanbul JSON, Go coverprofile, JaCoCo XML, and
//! coverage.py `json --show-contexts`. Pure functions over text; nothing here touches the disk or
//! runs anything. Reference: FalkorDB/Auryn `test_impact.py` readers (_sniff :1200, istanbul_lines
//! :1213, read_coverage_file :1256, read_lcov_tests :1305, read_pytest_json :1070), re-implemented.

use crate::model::{FileCoverage, LineSet, add_lines};
use anyhow::{Result, anyhow, bail};
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Lcov,
    Cobertura,
    Istanbul,
    GoCover,
    Jacoco,
}

/// Decides the format from the content (never the file name), like the reference's `_sniff`.
pub fn sniff(text: &str) -> Option<Format> {
    let head: String = text.chars().take(4096).collect();
    let trimmed = head.trim_start();
    if trimmed.starts_with("mode:") {
        return Some(Format::GoCover);
    }
    if trimmed.starts_with("<?xml") || trimmed.starts_with('<') {
        if head.contains("<report") && head.contains("jacoco") || head.contains("<!DOCTYPE report")
        {
            return Some(Format::Jacoco);
        }
        if head.contains("<coverage") {
            return Some(Format::Cobertura);
        }
        if head.contains("<report") {
            return Some(Format::Jacoco);
        }
    }
    if trimmed.starts_with('{') && head.contains("\"statementMap\"") {
        return Some(Format::Istanbul);
    }
    if trimmed.starts_with("TN:") || trimmed.starts_with("SF:") {
        return Some(Format::Lcov);
    }
    None
}

const UNRECOGNIZED: &str = "unrecognized coverage file (expected LCOV, Cobertura XML, JaCoCo XML, istanbul JSON or a Go coverprofile)";

/// Parses one coverage file of any supported format into executed lines per source file.
pub fn parse_auto(text: &str) -> Result<FileCoverage> {
    match sniff(text) {
        Some(Format::Lcov) => parse_lcov(text),
        Some(Format::Cobertura) => parse_cobertura(text),
        Some(Format::Jacoco) => parse_jacoco(text),
        Some(Format::Istanbul) => parse_istanbul(text),
        Some(Format::GoCover) => parse_go_cover(text),
        None => bail!(UNRECOGNIZED),
    }
}

/// LCOV: `SF:` opens a record, `DA:line,hits` counts a line, `FN:line,name`/`FNDA:hits,name`
/// count a function entered, `end_of_record` closes it. Malformed lines are skipped.
pub fn parse_lcov(text: &str) -> Result<FileCoverage> {
    Ok(lcov_records(text)
        .into_iter()
        .fold(FileCoverage::new(), |mut acc, (_, files)| {
            for (p, l) in files {
                add_lines(&mut acc, &p, l);
            }
            acc
        }))
}

/// One LCOV file holding many tests, each record named by `TN:` (as `lcov --test-name` writes it).
/// A record with no test name is refused: its owner cannot be known.
pub fn parse_lcov_by_test(text: &str) -> Result<BTreeMap<String, FileCoverage>> {
    let mut out: BTreeMap<String, FileCoverage> = BTreeMap::new();
    let mut unnamed = 0usize;
    for (tn, files) in lcov_records(text) {
        match tn {
            Some(name) if !name.is_empty() => {
                let slot = out.entry(name).or_default();
                for (p, l) in files {
                    add_lines(slot, &p, l);
                }
            }
            _ => unnamed += 1,
        }
    }
    if unnamed > 0 {
        bail!("{unnamed} LCOV records carry no test name (TN:); use one file per test instead");
    }
    Ok(out)
}

fn lcov_records(text: &str) -> Vec<(Option<String>, FileCoverage)> {
    let mut out = Vec::new();
    let mut tn: Option<String> = None;
    let mut path: Option<String> = None;
    let mut lines = LineSet::new();
    let mut fn_lines: BTreeMap<String, u32> = BTreeMap::new();
    let mut fn_hit: Vec<String> = Vec::new();
    let mut cur = FileCoverage::new();
    let flush = |path: &mut Option<String>,
                 lines: &mut LineSet,
                 fn_lines: &mut BTreeMap<String, u32>,
                 fn_hit: &mut Vec<String>,
                 cur: &mut FileCoverage| {
        if let Some(p) = path.take() {
            for name in fn_hit.drain(..) {
                if let Some(l) = fn_lines.get(&name) {
                    lines.insert(*l);
                }
            }
            add_lines(cur, &p, std::mem::take(lines));
        }
        fn_lines.clear();
        fn_hit.clear();
        lines.clear();
    };
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(v) = line.strip_prefix("TN:") {
            tn = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("SF:") {
            flush(&mut path, &mut lines, &mut fn_lines, &mut fn_hit, &mut cur);
            path = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("DA:") {
            let mut parts = v.split(',');
            if let (Some(n), Some(h)) = (parts.next(), parts.next())
                && let (Ok(n), Some(h)) = (n.trim().parse::<u32>(), parse_hits(h))
                && h > 0
                && path.is_some()
            {
                lines.insert(n);
            }
        } else if let Some(v) = line.strip_prefix("FNDA:") {
            if let Some((h, name)) = v.split_once(',')
                && parse_hits(h).is_some_and(|h| h > 0)
            {
                fn_hit.push(name.to_string());
            }
        } else if let Some(v) = line.strip_prefix("FN:") {
            // `FN:start,name` or newer `FN:start,end,name`
            let mut parts = v.splitn(3, ',');
            if let (Some(l), Some(a)) = (parts.next(), parts.next())
                && let Ok(l) = l.trim().parse::<u32>()
            {
                let name = parts.next().unwrap_or(a);
                fn_lines.insert(name.to_string(), l);
            }
        } else if line == "end_of_record" {
            flush(&mut path, &mut lines, &mut fn_lines, &mut fn_hit, &mut cur);
            out.push((tn.take(), std::mem::take(&mut cur)));
        }
    }
    flush(&mut path, &mut lines, &mut fn_lines, &mut fn_hit, &mut cur);
    if !cur.is_empty() {
        out.push((tn.take(), cur));
    }
    out
}

fn parse_hits(s: &str) -> Option<u64> {
    let s = s.trim();
    if s == "-" {
        return Some(0);
    }
    s.parse::<f64>()
        .ok()
        .map(|v| if v > 0.0 { v as u64 } else { 0 })
}

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == name.as_bytes())
        .and_then(|a| a.unescape_value().ok().map(|v| v.into_owned()))
}

/// Cobertura XML: `<class filename>` owns `<line number hits>`; `<source>` bases are prefixed to
/// relative file names when the base is a directory path.
pub fn parse_cobertura(text: &str) -> Result<FileCoverage> {
    let mut reader = Reader::from_str(text);
    let mut sources: Vec<String> = Vec::new();
    let mut in_source = false;
    let mut cur: Option<String> = None;
    let mut out = FileCoverage::new();
    let mut classes: Vec<(String, LineSet)> = Vec::new();
    loop {
        match reader
            .read_event()
            .map_err(|e| anyhow!("malformed Cobertura XML: {e}"))?
        {
            Event::Start(e) if e.name().as_ref() == b"source" => in_source = true,
            Event::Text(t) if in_source => {
                let v = t
                    .unescape()
                    .map_err(|e| anyhow!("malformed Cobertura XML: {e}"))?;
                let v = v.trim();
                if !v.is_empty() {
                    sources.push(v.to_string());
                }
            }
            Event::End(e) if e.name().as_ref() == b"source" => in_source = false,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"class" => {
                if let Some(f) = attr(&e, "filename") {
                    classes.push((f.clone(), LineSet::new()));
                    cur = Some(f);
                }
            }
            Event::End(e) if e.name().as_ref() == b"class" => cur = None,
            Event::Start(e) | Event::Empty(e) if e.name().as_ref() == b"line" => {
                if cur.is_some()
                    && let (Some(n), Some(h)) = (attr(&e, "number"), attr(&e, "hits"))
                    && let (Ok(n), Some(h)) = (n.parse::<u32>(), parse_hits(&h))
                    && h > 0
                    && let Some((_, set)) = classes.last_mut()
                {
                    set.insert(n);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    let base = sources.iter().find(|s| s.starts_with('/'));
    for (file, lines) in classes {
        let path = match base {
            Some(b) if !file.starts_with('/') => format!("{}/{}", b.trim_end_matches('/'), file),
            _ => file,
        };
        add_lines(&mut out, &path, lines);
    }
    Ok(out)
}

/// JaCoCo XML: `<package name="a/b"><sourcefile name="X.java"><line nr mi ci/>`; a line ran when
/// `ci > 0`. Paths come out package-relative (`a/b/X.java`); resolve them against indexed files.
pub fn parse_jacoco(text: &str) -> Result<FileCoverage> {
    let mut reader = Reader::from_str(text);
    let mut package = String::new();
    let mut sourcefile: Option<String> = None;
    let mut lines = LineSet::new();
    let mut out = FileCoverage::new();
    loop {
        match reader
            .read_event()
            .map_err(|e| anyhow!("malformed JaCoCo XML: {e}"))?
        {
            Event::Start(e) if e.name().as_ref() == b"package" => {
                package = attr(&e, "name").unwrap_or_default();
            }
            Event::Start(e) if e.name().as_ref() == b"sourcefile" => {
                sourcefile = attr(&e, "name");
                lines.clear();
            }
            Event::Empty(e) if e.name().as_ref() == b"line" && sourcefile.is_some() => {
                if let (Some(n), Some(ci)) = (attr(&e, "nr"), attr(&e, "ci"))
                    && let (Ok(n), Ok(ci)) = (n.parse::<u32>(), ci.parse::<u64>())
                    && ci > 0
                {
                    lines.insert(n);
                }
            }
            Event::End(e) if e.name().as_ref() == b"sourcefile" => {
                if let Some(name) = sourcefile.take() {
                    let path = if package.is_empty() {
                        name
                    } else {
                        format!("{package}/{name}")
                    };
                    add_lines(&mut out, &path, std::mem::take(&mut lines));
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

/// Istanbul/NYC `coverage-final.json`: a statement that ran counts its first line, a function
/// entered counts its declaration line.
pub fn parse_istanbul(text: &str) -> Result<FileCoverage> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("malformed istanbul JSON: {e}"))?;
    let obj = v
        .as_object()
        .ok_or_else(|| anyhow!("istanbul JSON must be an object of files"))?;
    let mut out = FileCoverage::new();
    for (key, file) in obj {
        let path = file.get("path").and_then(|p| p.as_str()).unwrap_or(key);
        let mut lines = LineSet::new();
        let line_of = |m: &serde_json::Value, a: &str, b: &str| {
            m.get(a)
                .and_then(|x| x.get(b))
                .and_then(|x| x.get("line"))
                .and_then(|x| x.as_u64())
                .map(|x| x as u32)
        };
        if let (Some(map), Some(counts)) = (
            file.get("statementMap").and_then(|m| m.as_object()),
            file.get("s").and_then(|m| m.as_object()),
        ) {
            for (id, loc) in map {
                if counts.get(id).and_then(|c| c.as_u64()).unwrap_or(0) > 0
                    && let Some(l) = loc
                        .get("start")
                        .and_then(|s| s.get("line"))
                        .and_then(|l| l.as_u64())
                {
                    lines.insert(l as u32);
                }
            }
        }
        if let (Some(map), Some(counts)) = (
            file.get("fnMap").and_then(|m| m.as_object()),
            file.get("f").and_then(|m| m.as_object()),
        ) {
            for (id, decl) in map {
                if counts.get(id).and_then(|c| c.as_u64()).unwrap_or(0) > 0 {
                    let l = line_of(decl, "decl", "start")
                        .or_else(|| {
                            decl.get("decl")
                                .and_then(|d| d.get("start"))
                                .and_then(|s| s.get("line"))
                                .and_then(|x| x.as_u64())
                                .map(|x| x as u32)
                        })
                        .or_else(|| {
                            decl.get("loc")
                                .and_then(|d| d.get("start"))
                                .and_then(|s| s.get("line"))
                                .and_then(|x| x.as_u64())
                                .map(|x| x as u32)
                        });
                    if let Some(l) = l {
                        lines.insert(l);
                    }
                }
            }
        }
        add_lines(&mut out, path, lines);
    }
    Ok(out)
}

/// Go coverprofile: `name.go:sl.sc,el.ec numStmts count`; a block with `count > 0` covers
/// `sl..=el`. Names are import paths (`module/pkg/file.go`); resolve them against indexed files.
pub fn parse_go_cover(text: &str) -> Result<FileCoverage> {
    let mut out = FileCoverage::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("mode:") {
            continue;
        }
        let Some((file, rest)) = line.rsplit_once(':') else {
            continue;
        };
        let mut it = rest.split_whitespace();
        let (Some(span), Some(_stmts), Some(count)) = (it.next(), it.next(), it.next()) else {
            continue;
        };
        let Some((start, end)) = span.split_once(',') else {
            continue;
        };
        let line_of = |p: &str| p.split('.').next().and_then(|n| n.parse::<u32>().ok());
        let (Some(s), Some(e), Ok(c)) = (line_of(start), line_of(end), count.parse::<u64>()) else {
            continue;
        };
        if c > 0 && s <= e {
            add_lines(&mut out, file, s..=e);
        }
    }
    Ok(out)
}

/// coverage.py `json --show-contexts` of `pytest --cov --cov-context=test`: every executed line
/// lists the contexts (`path::test|run`, `|setup`, `|teardown`) that ran it. Returns coverage per
/// test id. The empty context (import time, outside any test) is dropped: see crate docs.
pub fn parse_pytest_contexts(text: &str) -> Result<BTreeMap<String, FileCoverage>> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| anyhow!("malformed coverage.py JSON: {e}"))?;
    let files = v
        .get("files")
        .and_then(|f| f.as_object())
        .ok_or_else(|| anyhow!("coverage.py JSON has no `files` object"))?;
    let mut out: BTreeMap<String, FileCoverage> = BTreeMap::new();
    for (path, file) in files {
        let Some(ctxs) = file.get("contexts").and_then(|c| c.as_object()) else {
            continue;
        };
        for (line, names) in ctxs {
            let (Ok(line), Some(names)) = (line.parse::<u32>(), names.as_array()) else {
                continue;
            };
            for n in names.iter().filter_map(|n| n.as_str()) {
                let test = n.rsplit_once('|').map_or(n, |(t, _)| t);
                if test.is_empty() {
                    continue;
                }
                add_lines(
                    out.entry(test.to_string()).or_default(),
                    &path.replace('\\', "/"),
                    [line],
                );
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(fc: &FileCoverage, p: &str) -> Vec<u32> {
        fc.get(p)
            .map(|s| s.iter().copied().collect())
            .unwrap_or_default()
    }

    const LCOV: &str = "TN:\nSF:/work/app/src/calc.py\nFN:3,add\nFN:9,sub\nFNDA:4,add\nFNDA:0,sub\nFNF:2\nFNH:1\nDA:3,4\nDA:4,4\nDA:9,0\nDA:10,0\nDA:12,2,abc123\nLF:5\nLH:3\nend_of_record\nTN:\nSF:src/other.py\nDA:1,1\nend_of_record\n";

    #[test]
    fn lcov_reads_da_and_fnda_and_ignores_zero_hits() {
        let fc = parse_lcov(LCOV).unwrap();
        assert_eq!(lines(&fc, "/work/app/src/calc.py"), vec![3, 4, 12]);
        assert_eq!(lines(&fc, "src/other.py"), vec![1]);
    }

    #[test]
    fn lcov_fnda_hit_counts_declaration_line_even_without_da() {
        let t = "SF:a.rs\nFN:7,main\nFNDA:1,main\nend_of_record\n";
        assert_eq!(lines(&parse_lcov(t).unwrap(), "a.rs"), vec![7]);
        let t = "SF:a.rs\nFN:7,9,main\nFNDA:1,main\nend_of_record\n";
        assert_eq!(lines(&parse_lcov(t).unwrap(), "a.rs"), vec![7]);
    }

    #[test]
    fn lcov_skips_malformed_lines_and_dash_hits() {
        let t = "SF:a.c\nDA:x,1\nDA:5\nDA:6,-\nDA:8,1\nend_of_record\n";
        assert_eq!(lines(&parse_lcov(t).unwrap(), "a.c"), vec![8]);
    }

    #[test]
    fn lcov_by_test_splits_on_tn() {
        let t = "TN:test_a\nSF:s.py\nDA:1,1\nend_of_record\nTN:test_b\nSF:s.py\nDA:2,1\nend_of_record\n";
        let m = parse_lcov_by_test(t).unwrap();
        assert_eq!(lines(&m["test_a"], "s.py"), vec![1]);
        assert_eq!(lines(&m["test_b"], "s.py"), vec![2]);
    }

    #[test]
    fn lcov_by_test_refuses_unnamed_records() {
        let e = parse_lcov_by_test("TN:\nSF:s.py\nDA:1,1\nend_of_record\n").unwrap_err();
        assert!(
            e.to_string().contains("1 LCOV records carry no test name"),
            "{e}"
        );
    }

    const COBERTURA: &str = r#"<?xml version="1.0" ?>
<coverage version="7.4" timestamp="1" lines-valid="4" lines-covered="2" line-rate="0.5">
  <sources><source>/work/app</source></sources>
  <packages><package name="src"><classes>
    <class name="calc.py" filename="src/calc.py" line-rate="0.5"><methods/><lines>
      <line number="3" hits="2"/><line number="4" hits="0"/><line number="9" hits="1"/>
    </lines></class>
    <class name="o.py" filename="src/o.py"><lines><line number="1" hits="0"/></lines></class>
  </classes></package></packages>
</coverage>"#;

    #[test]
    fn cobertura_prefixes_absolute_source_and_drops_unhit_files() {
        let fc = parse_cobertura(COBERTURA).unwrap();
        assert_eq!(lines(&fc, "/work/app/src/calc.py"), vec![3, 9]);
        assert!(!fc.contains_key("/work/app/src/o.py"));
    }

    #[test]
    fn cobertura_relative_source_keeps_filename() {
        let x = r#"<coverage><sources><source>.</source></sources><packages><package><classes><class filename="a/b.py"><lines><line number="2" hits="1"/></lines></class></classes></package></packages></coverage>"#;
        assert_eq!(lines(&parse_cobertura(x).unwrap(), "a/b.py"), vec![2]);
    }

    #[test]
    fn cobertura_rejects_broken_xml() {
        assert!(parse_cobertura("<coverage><class filename=\"a\"></coverage>").is_err());
    }

    const JACOCO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE report PUBLIC "-//JACOCO//DTD Report 1.1//EN" "report.dtd">
<report name="demo"><package name="com/acme"><class name="com/acme/Calc"><method name="add" desc="()I" line="5"/></class>
<sourcefile name="Calc.java"><line nr="5" mi="0" ci="3" mb="0" cb="0"/><line nr="6" mi="2" ci="0" mb="0" cb="0"/><line nr="8" mi="0" ci="1"/></sourcefile></package></report>"#;

    #[test]
    fn jacoco_reads_ci_lines_package_relative() {
        let fc = parse_jacoco(JACOCO).unwrap();
        assert_eq!(lines(&fc, "com/acme/Calc.java"), vec![5, 8]);
    }

    const ISTANBUL: &str = r#"{"/work/web/src/util.js":{"path":"/work/web/src/util.js",
 "statementMap":{"0":{"start":{"line":2,"column":0},"end":{"line":2,"column":9}},"1":{"start":{"line":6,"column":0},"end":{"line":6,"column":9}}},
 "s":{"0":3,"1":0},
 "fnMap":{"0":{"name":"f","decl":{"start":{"line":1,"column":0},"end":{"line":1,"column":5}},"loc":{"start":{"line":1,"column":0},"end":{"line":3,"column":1}}},
          "1":{"name":"g","decl":{"start":{"line":5,"column":0},"end":{"line":5,"column":5}},"loc":{"start":{"line":5,"column":0},"end":{"line":7,"column":1}}}},
 "f":{"0":3,"1":0},"branchMap":{},"b":{}}}"#;

    #[test]
    fn istanbul_counts_run_statements_and_entered_functions() {
        let fc = parse_istanbul(ISTANBUL).unwrap();
        assert_eq!(lines(&fc, "/work/web/src/util.js"), vec![1, 2]);
    }

    #[test]
    fn go_cover_expands_blocks_and_skips_zero_counts() {
        let t = "mode: set\nexample.com/m/calc/calc.go:5.20,7.2 1 1\nexample.com/m/calc/calc.go:9.20,11.2 1 0\nexample.com/m/calc/calc.go:13.1,13.9 1 4\nbad line\n";
        let fc = parse_go_cover(t).unwrap();
        assert_eq!(lines(&fc, "example.com/m/calc/calc.go"), vec![5, 6, 7, 13]);
    }

    #[test]
    fn sniff_by_content_not_name() {
        assert_eq!(sniff(LCOV), Some(Format::Lcov));
        assert_eq!(sniff(COBERTURA), Some(Format::Cobertura));
        assert_eq!(sniff(JACOCO), Some(Format::Jacoco));
        assert_eq!(sniff(ISTANBUL), Some(Format::Istanbul));
        assert_eq!(sniff("mode: atomic\n"), Some(Format::GoCover));
        assert_eq!(sniff("hello"), None);
        assert!(
            parse_auto("hello")
                .unwrap_err()
                .to_string()
                .contains("unrecognized coverage file")
        );
    }

    #[test]
    fn pytest_contexts_group_lines_by_test_and_strip_phase() {
        let j = r#"{"meta":{},"files":{"src/calc.py":{"executed_lines":[1,3,4],
"contexts":{"1":["", "tests/test_calc.py::test_add|run"],
 "3":["tests/test_calc.py::test_add|run","tests/test_calc.py::test_both|run"],
 "4":["tests/test_calc.py::test_both|setup"]}}}}"#;
        let m = parse_pytest_contexts(j).unwrap();
        assert_eq!(
            lines(&m["tests/test_calc.py::test_add"], "src/calc.py"),
            vec![1, 3]
        );
        assert_eq!(
            lines(&m["tests/test_calc.py::test_both"], "src/calc.py"),
            vec![3, 4]
        );
        assert_eq!(m.len(), 2, "the empty import-time context is not a test");
    }

    #[test]
    fn pytest_contexts_require_files_object() {
        assert!(parse_pytest_contexts("{}").is_err());
        assert!(parse_pytest_contexts("nope").is_err());
    }
}
