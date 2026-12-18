//! Common coverage model shared by every parser and the store.

use std::collections::{BTreeMap, BTreeSet};

/// 1-based line numbers that executed.
pub type LineSet = BTreeSet<u32>;
/// Repository-relative (or as-reported) source path -> executed lines.
pub type FileCoverage = BTreeMap<String, LineSet>;

/// How finely a stored test identifies what ran.
/// `Test` = one test (function/case); `File` = one test file (every test in it merged).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Granularity {
    Test,
    File,
}

impl Granularity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Test => "test",
            Self::File => "file",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "test" => Some(Self::Test),
            "file" => Some(Self::File),
            _ => None,
        }
    }
}

/// One test-run unit: the coverage a single test (or test file) produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestCoverage {
    pub test_id: String,
    pub test_file: Option<String>,
    pub granularity: Granularity,
    pub files: FileCoverage,
}

/// Adds `lines` to `files[path]`, dropping empty entries.
pub fn add_lines(files: &mut FileCoverage, path: &str, lines: impl IntoIterator<Item = u32>) {
    let mut it = lines.into_iter().peekable();
    if it.peek().is_none() {
        return;
    }
    files.entry(path.to_string()).or_default().extend(it);
}

/// Collapses a sorted line set into inclusive `(start, end)` runs.
pub fn line_ranges(lines: &LineSet) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for &l in lines {
        match out.last_mut() {
            Some((_, end)) if *end + 1 == l => *end = l,
            _ => out.push((l, l)),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_merge_consecutive_lines() {
        let s: LineSet = [1, 2, 3, 7, 9, 10].into_iter().collect();
        assert_eq!(line_ranges(&s), vec![(1, 3), (7, 7), (9, 10)]);
        assert!(line_ranges(&LineSet::new()).is_empty());
    }

    #[test]
    fn add_lines_ignores_empty() {
        let mut f = FileCoverage::new();
        add_lines(&mut f, "a.py", []);
        assert!(f.is_empty());
        add_lines(&mut f, "a.py", [3, 1]);
        add_lines(&mut f, "a.py", [2]);
        assert_eq!(f["a.py"].iter().copied().collect::<Vec<_>>(), vec![1, 2, 3]);
    }

    #[test]
    fn granularity_roundtrip() {
        assert_eq!(Granularity::parse("file"), Some(Granularity::File));
        assert_eq!(Granularity::Test.as_str(), "test");
        assert_eq!(Granularity::parse("x"), None);
    }
}
