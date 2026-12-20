//! Doc-to-code resolution: which code symbols a document section cites, and which files it links.
//!
//! Rules are ported from Graphify `markdown_resolution.py` (`resolve_markdown_mentions`,
//! `_target`, `_resolve_chain`, `_evidence`, `_match_cited_file`, `_match_file_link`):
//! - A path-qualified mention (`src/mod.rs::Widget::render`) resolves only inside the cited file,
//!   by walking the owner chain; exactly one symbol or no edge (`EXTRACTED`, 1.0).
//! - A bare or dotted mention links only when exactly ONE callable symbol carries the name and
//!   every dotted qualifier is on its owner chain or in its path (`INFERRED`, 0.95). "An
//!   ambiguous name is a guess, and a guess is not an edge."
//! - A bare method needs its owner type cited by the section chain; a prose-like bare free
//!   function (`token`, `raw`) needs the section chain to cite its defining file or another
//!   symbol of that file.
//!
//! One deliberate departure: Graphify links every bare class mention without evidence. An
//! independent audit of this index's links found single-English-word class names (`Review`,
//! `Down`, `Skill`) linked from bare mentions with a precision of 0.48 [0.30, 0.67] (n = 25), so
//! those need the same section evidence as a prose-like function (`SINGLE_WORD_*` below).
//!
//! Mentions are stored raw and resolved here, because re-parsing a code file replaces its symbol
//! ids; the resolution is recomputed whenever documents or code changed.

use super::{Store, docs::split_names, retry_busy};
use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior, params};
use std::collections::{HashMap, HashSet};

pub const EXTRACTED: &str = "EXTRACTED";
pub const INFERRED: &str = "INFERRED";
/// Meta key and value recording which link rules produced the stored `doc_refs`. The links are a
/// pure function of the stored mentions and symbols, so a change of rule recomputes them in one
/// pass without parsing any file again. "1": the Graphify port; "2": a bare single-word class
/// also needs section evidence.
pub const DOC_REF_RULE_KEY: &str = "doc_ref_rule_version";
pub const DOC_REF_RULE_VERSION: &str = "2";
const EXTRACTED_CONFIDENCE: f64 = 1.0;
const INFERRED_CONFIDENCE: f64 = 0.95;

/// `_LANGUAGE_BUILTIN_GLOBALS` of Graphify `extractors/base.py`: a bare mention of one of these
/// is a language word, not a project symbol.
const BUILTIN_GLOBALS: &[&str] = &[
    "String",
    "Number",
    "Boolean",
    "Object",
    "Array",
    "Symbol",
    "BigInt",
    "Date",
    "RegExp",
    "Error",
    "TypeError",
    "RangeError",
    "SyntaxError",
    "ReferenceError",
    "EvalError",
    "URIError",
    "Promise",
    "Map",
    "Set",
    "WeakMap",
    "WeakSet",
    "JSON",
    "Math",
    "Reflect",
    "Proxy",
    "Intl",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "encodeURIComponent",
    "decodeURIComponent",
    "encodeURI",
    "decodeURI",
    "URL",
    "URLSearchParams",
    "FormData",
    "Blob",
    "File",
    "Headers",
    "Request",
    "Response",
    "AbortController",
    "AbortSignal",
    "TextEncoder",
    "TextDecoder",
    "console",
    "str",
    "int",
    "float",
    "bool",
    "list",
    "dict",
    "set",
    "tuple",
    "bytes",
    "len",
    "range",
    "enumerate",
    "zip",
    "map",
    "filter",
    "sum",
    "min",
    "max",
    "print",
    "open",
    "isinstance",
    "type",
    "super",
    "sorted",
    "reversed",
    "any",
    "all",
    "abs",
    "round",
    "next",
    "iter",
    "hash",
    "id",
    "repr",
    "callable",
    "getattr",
    "setattr",
    "hasattr",
    "delattr",
    "vars",
    "dir",
    "Int",
    "Int8",
    "Int16",
    "Int32",
    "Int64",
    "UInt",
    "UInt8",
    "UInt16",
    "UInt32",
    "UInt64",
    "Double",
    "Float",
    "Bool",
    "Character",
    "Sendable",
    "Codable",
    "Decodable",
    "Encodable",
    "Equatable",
    "Hashable",
    "Identifiable",
    "Comparable",
    "CaseIterable",
    "RawRepresentable",
    "CustomStringConvertible",
    "CustomDebugStringConvertible",
    "AnyObject",
    "LocalizedError",
    "Data",
    "UUID",
    "Decimal",
    "Calendar",
    "Locale",
    "TimeZone",
    "Bundle",
    "IndexPath",
    "IndexSet",
    "NotificationCenter",
    "UserDefaults",
    "FileManager",
    "URLSession",
    "URLRequest",
    "URLComponents",
    "JSONDecoder",
    "JSONEncoder",
    "DateFormatter",
    "NumberFormatter",
    "ISO8601DateFormatter",
    "NSObject",
    "NSString",
    "NSError",
    "NSLock",
    "NSAttributedString",
    "DispatchQueue",
    "DispatchGroup",
    "OperationQueue",
    "RunLoop",
    "View",
    "Color",
    "Font",
];

/// `_PASCAL_EXPORT_SUFFIXES`: languages whose exported identifiers are PascalCase by convention.
const PASCAL_EXPORT_EXTS: &[&str] = &[
    "go", "cs", "vb", "swift", "scala", "pas", "dpr", "lpr", "ps1", "psm1",
];

const NON_CALLABLE_KINDS: &[&str] = &[
    "impl",
    "module",
    "const",
    "static",
    "variable",
    "field",
    "property",
    "import",
    "namespace",
];
const CLASS_LIKE_KINDS: &[&str] = &["class", "struct", "enum", "trait", "interface", "type"];

/// A single capitalised English word (`Review`, `Down`, `Skill`) is also ordinary prose or a UI
/// key name. The bounds are the population of the independent link audit (`^[A-Z][a-z]{2,11}$`).
const SINGLE_WORD_MIN_CHARS: usize = 3;
const SINGLE_WORD_MAX_CHARS: usize = 12;
/// Another symbol of the target's file counts as section evidence only from this many characters
/// on. Tuned on the audit's 25 labelled single-word pairs, after seeing the labels: with 5, 9 of
/// the 13 wrong links went and 1 of the 12 right ones; shorter neighbours (`run`, `new`) are
/// prose as often as identifiers. Treat it as a parameter, not a derived constant.
const EVIDENCE_SYMBOL_MIN_CHARS: usize = 5;

fn is_single_english_word(name: &str) -> bool {
    let mut chars = name.chars();
    let len = name.chars().count();
    (SINGLE_WORD_MIN_CHARS..=SINGLE_WORD_MAX_CHARS).contains(&len)
        && chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && chars.all(|c| c.is_ascii_lowercase())
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocRefStats {
    pub mentions: usize,
    pub refs: usize,
    pub links_resolved: usize,
    pub changed: bool,
}

#[derive(Clone)]
struct Sym {
    id: i64,
    file_id: i64,
    name: String,
    kind: String,
    parent_id: Option<i64>,
    start_line: i64,
    end_line: i64,
}

impl Sym {
    fn callable(&self) -> bool {
        !NON_CALLABLE_KINDS.contains(&self.kind.as_str())
    }
    fn class_like(&self) -> bool {
        CLASS_LIKE_KINDS.contains(&self.kind.as_str())
    }
}

fn normalize(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join_rel(doc_path: &str, rel: &str) -> String {
    let dir = dir_of(doc_path);
    if dir.is_empty() {
        normalize(rel)
    } else {
        normalize(&format!("{dir}/{rel}"))
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(hex) = s.get(i + 1..i + 3)
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

struct FileInfo {
    id: i64,
    path: String,
    kind: String,
    mtime_s: i64,
}

/// Every indexed file, for the file-citation and link matching rules.
struct FileIndex {
    files: Vec<FileInfo>,
    by_path: HashMap<String, usize>,
    by_id: HashMap<i64, usize>,
}

impl FileIndex {
    fn load(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare("SELECT id, path, kind, mtime_ns / 1000000000 FROM files")?;
        let files: Vec<FileInfo> = stmt
            .query_map([], |r| {
                Ok(FileInfo {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    kind: r.get(2)?,
                    mtime_s: r.get(3)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        let by_path = files
            .iter()
            .enumerate()
            .map(|(i, f)| (f.path.clone(), i))
            .collect();
        let by_id = files.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
        Ok(Self {
            files,
            by_path,
            by_id,
        })
    }

    fn get(&self, id: i64) -> Option<&FileInfo> {
        self.by_id.get(&id).map(|&i| &self.files[i])
    }

    fn exact(&self, path: &str, code_only: bool) -> Option<i64> {
        let f = &self.files[*self.by_path.get(path)?];
        (!code_only || f.kind == "code").then_some(f.id)
    }

    fn unique_suffix(&self, stripped: &str, code_only: bool) -> Option<i64> {
        let tail = format!("/{stripped}");
        let mut hits = self.files.iter().filter(|f| {
            (!code_only || f.kind == "code") && (f.path == stripped || f.path.ends_with(&tail))
        });
        let first = hits.next()?;
        hits.next().is_none().then_some(first.id)
    }

    /// `_match_cited_file`: doc-relative, exact, then a unique segment-aligned suffix; an explicit
    /// `./` or `../` citation is doc-relative only.
    fn match_cited(&self, cited: &str, doc_path: &str, code_only: bool) -> Option<i64> {
        let cited = cited.trim();
        if cited.is_empty() || cited.starts_with('/') {
            return None;
        }
        if cited.starts_with("./") || cited.starts_with("../") {
            return self.exact(&join_rel(doc_path, cited), code_only);
        }
        if let Some(id) = self.exact(&join_rel(doc_path, cited), code_only) {
            return Some(id);
        }
        let stripped = normalize(cited);
        self.exact(&stripped, code_only)
            .or_else(|| self.unique_suffix(&stripped, code_only))
    }

    /// `_match_file_link` (strict, doc-relative; `/x` is project-relative) and, for wikilinks,
    /// `_match_cited_file_any_form` (also bare note names and a unique suffix).
    fn match_link(&self, target: &str, doc_path: &str, wikilink: bool) -> Option<i64> {
        let target = target.split(['#', '?']).next().unwrap_or("");
        let decoded = percent_decode(target.trim());
        let target = decoded.trim();
        if target.is_empty() {
            return None;
        }
        let strict = match target.strip_prefix('/') {
            Some(root_rel) => self.exact(&normalize(root_rel), false),
            None => self.exact(&join_rel(doc_path, target), false),
        };
        if strict.is_some() || !wikilink {
            return strict;
        }
        for ext in ["", ".md", ".org", ".markdown"] {
            let name = format!("{target}{ext}");
            if let Some(id) = self.exact(&join_rel(doc_path, &name), false) {
                return Some(id);
            }
            if let Some(id) = self.exact(&normalize(&name), false) {
                return Some(id);
            }
            if let Some(id) = self.unique_suffix(&normalize(&name), false) {
                return Some(id);
            }
        }
        None
    }
}

fn is_prose_like_label(label: &str) -> bool {
    if label.contains('_') {
        return false;
    }
    let chars: Vec<char> = label.chars().collect();
    !chars
        .windows(2)
        .any(|w| w[0].is_lowercase() && w[1].is_uppercase())
}

fn ext_of(path: &str) -> &str {
    path.rsplit_once('.').map_or("", |(_, e)| e)
}

struct Mention {
    section_id: i64,
    path: Option<String>,
    names: Vec<String>,
    call: bool,
    line: i64,
}

struct Resolver<'a> {
    conn: &'a Connection,
    files: FileIndex,
    by_name: HashMap<String, Vec<Sym>>,
    parents: HashMap<i64, Option<Sym>>,
}

fn row_sym(r: &rusqlite::Row) -> rusqlite::Result<Sym> {
    Ok(Sym {
        id: r.get(0)?,
        file_id: r.get(1)?,
        name: r.get(2)?,
        kind: r.get(3)?,
        parent_id: r.get(4)?,
        start_line: r.get(5)?,
        end_line: r.get(6)?,
    })
}

impl<'a> Resolver<'a> {
    fn new(conn: &'a Connection) -> Result<Self> {
        Ok(Self {
            conn,
            files: FileIndex::load(conn)?,
            by_name: HashMap::new(),
            parents: HashMap::new(),
        })
    }

    fn named(&mut self, name: &str) -> Result<Vec<Sym>> {
        if let Some(v) = self.by_name.get(name) {
            return Ok(v.clone());
        }
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, file_id, name, kind, parent_id, start_line, end_line FROM symbols WHERE name = ?1")?;
        let v: Vec<Sym> = stmt
            .query_map(params![name], row_sym)?
            .collect::<std::result::Result<_, _>>()?;
        self.by_name.insert(name.to_string(), v.clone());
        Ok(v)
    }

    /// The owner of `sym`: its `parent_id` when recorded, otherwise the smallest container symbol
    /// of the same file whose line range strictly encloses it (the extractor leaves `parent_id`
    /// empty, so ownership is positional).
    fn parent(&mut self, sym: &Sym) -> Result<Option<Sym>> {
        if let Some(p) = self.parents.get(&sym.id) {
            return Ok(p.clone());
        }
        let found = match sym.parent_id {
            Some(pid) => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT id, file_id, name, kind, parent_id, start_line, end_line FROM symbols WHERE id = ?1",
                )?;
                stmt.query_map(params![pid], row_sym)?.next().transpose()?
            }
            None => {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT id, file_id, name, kind, parent_id, start_line, end_line FROM symbols
                     WHERE file_id = ?1 AND id != ?2 AND start_line <= ?3 AND end_line >= ?4
                       AND (start_line < ?3 OR end_line > ?4)
                       AND kind IN ('class','struct','enum','trait','interface','impl','module','type')
                     ORDER BY (end_line - start_line) ASC, id LIMIT 1",
                )?;
                stmt.query_map(
                    params![sym.file_id, sym.id, sym.start_line, sym.end_line],
                    row_sym,
                )?
                .next()
                .transpose()?
            }
        };
        self.parents.insert(sym.id, found.clone());
        Ok(found)
    }

    fn ancestor(&mut self, sym: &Sym, depth: usize) -> Result<Option<Sym>> {
        let mut cur = sym.clone();
        for _ in 0..depth {
            match self.parent(&cur)? {
                Some(p) => cur = p,
                None => return Ok(None),
            }
        }
        Ok(Some(cur))
    }

    /// `_evidence`: owner-chain names plus every segment and stem of the symbol's path.
    fn evidence(&mut self, sym: &Sym) -> Result<HashSet<String>> {
        let mut ev = HashSet::new();
        let mut cur = sym.clone();
        while let Some(p) = self.parent(&cur)? {
            ev.insert(p.name.clone());
            cur = p;
        }
        if let Some(f) = self.files.get(sym.file_id) {
            for seg in f.path.split('/').filter(|s| !s.is_empty()) {
                ev.insert(seg.to_string());
                ev.insert(
                    seg.rsplit_once('.')
                        .map_or(seg, |(stem, _)| stem)
                        .to_string(),
                );
            }
        }
        Ok(ev)
    }

    /// `_resolve_chain`: the one symbol named `names.last()` in `file_id` whose owners match.
    fn resolve_chain(&mut self, file_id: i64, names: &[String]) -> Result<Option<Sym>> {
        let Some(last) = names.last() else {
            return Ok(None);
        };
        let mut cands: Vec<Sym> = self
            .named(last)?
            .into_iter()
            .filter(|s| s.file_id == file_id)
            .collect();
        for (i, owner) in names[..names.len() - 1].iter().rev().enumerate() {
            let mut kept = Vec::new();
            for c in cands {
                if self.ancestor(&c, i + 1)?.is_some_and(|a| a.name == *owner) {
                    kept.push(c);
                }
            }
            cands = kept;
        }
        if cands.len() > 1 {
            let ids: HashSet<i64> = cands.iter().map(|c| c.id).collect();
            let mut kept = Vec::new();
            for c in cands {
                if !self.parent(&c)?.is_some_and(|p| ids.contains(&p.id)) {
                    kept.push(c);
                }
            }
            cands = kept;
        }
        Ok((cands.len() == 1).then(|| cands.remove(0)))
    }

    /// `_target` for a mention without a cited path.
    fn bare_target(&mut self, names: &[String]) -> Result<Option<Sym>> {
        let Some(callee) = names.last() else {
            return Ok(None);
        };
        if names.len() == 1 && BUILTIN_GLOBALS.contains(&callee.as_str()) {
            return Ok(None);
        }
        let qualifiers: HashSet<&String> = names[..names.len() - 1].iter().collect();
        let mut cands = Vec::new();
        for c in self.named(callee)?.into_iter().filter(Sym::callable) {
            if qualifiers.is_empty() || {
                let ev = self.evidence(&c)?;
                qualifiers.iter().all(|q| ev.contains(*q))
            } {
                cands.push(c);
            }
        }
        Ok((cands.len() == 1).then(|| cands.remove(0)))
    }

    fn method_owner(&mut self, sym: &Sym) -> Result<Option<Sym>> {
        Ok(self
            .parent(sym)?
            .filter(|p| p.class_like() || p.kind == "impl"))
    }
}

struct Edges {
    map: HashMap<(i64, i64), (f64, &'static str, i64)>,
    cited: HashMap<i64, Vec<Sym>>,
}

impl Edges {
    fn add(&mut self, section: i64, target: &Sym, confidence: f64, prov: &'static str, line: i64) {
        let cited = self.cited.entry(section).or_default();
        if !cited.iter().any(|c| c.id == target.id) {
            cited.push(target.clone());
        }
        let entry = self
            .map
            .entry((section, target.id))
            .or_insert((confidence, prov, line));
        if confidence > entry.0 {
            *entry = (confidence, prov, line);
        }
    }
}

impl Store {
    /// Recompute `doc_refs` and the resolved targets of `doc_links` from the stored mentions,
    /// links and current symbols. Writes only when the result differs from what is stored.
    pub fn resolve_doc_refs(&mut self) -> Result<DocRefStats> {
        let has_work: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM doc_mentions) OR EXISTS(SELECT 1 FROM doc_links)
                    OR EXISTS(SELECT 1 FROM doc_refs)",
            [],
            |r| r.get(0),
        )?;
        if !has_work {
            return Ok(DocRefStats::default());
        }
        let (new_refs, new_links, mentions) = {
            let mut rs = Resolver::new(&self.conn)?;
            compute(&mut rs)?
        };
        let mut stats = DocRefStats {
            mentions,
            refs: new_refs.len(),
            ..Default::default()
        };
        stats.links_resolved = new_links.iter().filter(|(_, t)| t.is_some()).count();
        let old_refs: HashSet<(i64, i64, i64, String)> = {
            let mut stmt = self.conn.prepare(
                "SELECT section_id, symbol_id, line, provenance FROM doc_refs ORDER BY section_id, symbol_id",
            )?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let want_refs: HashSet<(i64, i64, i64, String)> = new_refs
            .iter()
            .map(|(s, y, (_, p, l))| (*s, *y, *l, (*p).to_string()))
            .collect();
        let old_links: HashMap<i64, Option<i64>> = {
            let mut stmt = self
                .conn
                .prepare("SELECT id, target_file_id FROM doc_links")?;
            stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let links_same = new_links.iter().all(|(id, t)| old_links.get(id) == Some(t))
            && old_links.len() == new_links.len();
        if old_refs == want_refs && links_same {
            return Ok(stats);
        }
        retry_busy(|| {
            let tx = self
                .conn
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute("DELETE FROM doc_refs", [])?;
            {
                let mut ins = tx.prepare_cached(
                    "INSERT INTO doc_refs (section_id, symbol_id, confidence, provenance, line)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                )?;
                for (s, y, (c, p, l)) in &new_refs {
                    ins.execute(params![s, y, c, p, l])?;
                }
                let mut upd = tx.prepare_cached(
                    "UPDATE doc_links SET target_file_id = ?2, confidence = ?3, provenance = ?4 WHERE id = ?1",
                )?;
                for (id, target) in &new_links {
                    match target {
                        Some(f) => upd.execute(params![id, f, EXTRACTED_CONFIDENCE, EXTRACTED])?,
                        None => upd.execute(params![
                            id,
                            rusqlite::types::Null,
                            rusqlite::types::Null,
                            rusqlite::types::Null
                        ])?,
                    };
                }
            }
            tx.commit()
        })?;
        stats.changed = true;
        Ok(stats)
    }

    /// Reasons a document section may no longer match the code it cites (no reference; own rule):
    /// a path-qualified mention (`path::Name`) whose symbol is gone, or a cited/linked source file
    /// modified after the document was last indexed. Keys are section ids; sections with no
    /// reason are absent.
    pub fn doc_stale_reasons(&self, section_ids: &[i64]) -> Result<HashMap<i64, Vec<String>>> {
        let mut out: HashMap<i64, Vec<String>> = HashMap::new();
        if section_ids.is_empty() {
            return Ok(out);
        }
        let marks = vec!["?"; section_ids.len()].join(",");
        let sql = format!(
            "SELECT m.section_id, m.path, m.names, f.path
             FROM doc_mentions m JOIN doc_sections s ON s.id = m.section_id JOIN files f ON f.id = s.file_id
             WHERE m.path IS NOT NULL AND m.section_id IN ({marks})"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows: Vec<(i64, String, String, String)> = stmt
            .query_map(rusqlite::params_from_iter(section_ids.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let sql = format!(
            "SELECT l.section_id, l.target_file_id FROM doc_links l
             WHERE l.target_file_id IS NOT NULL AND l.section_id IN ({marks})"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let links: Vec<(i64, i64)> = stmt
            .query_map(rusqlite::params_from_iter(section_ids.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        if rows.is_empty() && links.is_empty() {
            return Ok(out);
        }
        let mut rs = Resolver::new(&self.conn)?;
        let doc_index: HashMap<i64, i64> = {
            let sql = format!(
                "SELECT s.id, f.indexed_at FROM doc_sections s JOIN files f ON f.id = s.file_id WHERE s.id IN ({marks})"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            stmt.query_map(rusqlite::params_from_iter(section_ids.iter()), |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?
            .collect::<std::result::Result<_, _>>()?
        };
        let mut push = |section: i64, reason: String| {
            let v = out.entry(section).or_default();
            if !v.contains(&reason) {
                v.push(reason);
            }
        };
        for (section, path, names, doc_path) in rows {
            let names = split_names(&names);
            let cites = names.join("::");
            // An absolute path is outside the project; a bare file citation names no symbol that
            // could vanish, but its file can still change.
            if path.starts_with('/') {
                continue;
            }
            match rs.files.match_cited(&path, &doc_path, false) {
                None if !names.is_empty() => push(section, format!("cites {cites}")),
                None => {}
                Some(file_id) => {
                    if !names.is_empty() && rs.resolve_chain(file_id, &names)?.is_none() {
                        push(section, format!("cites {cites}"));
                    }
                    note_changed(
                        &rs.files,
                        file_id,
                        doc_index.get(&section),
                        section,
                        &mut push,
                    );
                }
            }
        }
        for (section, file_id) in links {
            note_changed(
                &rs.files,
                file_id,
                doc_index.get(&section),
                section,
                &mut push,
            );
        }
        Ok(out)
    }
}

fn note_changed(
    files: &FileIndex,
    file_id: i64,
    doc_indexed_at: Option<&i64>,
    section: i64,
    push: &mut impl FnMut(i64, String),
) {
    let (Some(f), Some(&indexed)) = (files.get(file_id), doc_indexed_at) else {
        return;
    };
    if f.kind == "code" && f.mtime_s > indexed {
        push(
            section,
            format!("{} changed", f.path.rsplit('/').next().unwrap_or(&f.path)),
        );
    }
}

type RefMap = Vec<(i64, i64, (f64, &'static str, i64))>;
/// `(link id, resolved target file)` for every stored link.
type LinkTargets = Vec<(i64, Option<i64>)>;

fn compute(rs: &mut Resolver) -> Result<(RefMap, LinkTargets, usize)> {
    struct Sec {
        file_id: i64,
        parent: Option<i64>,
        level: i64,
    }
    let mut secs: HashMap<i64, Sec> = HashMap::new();
    let mut preface: HashMap<i64, i64> = HashMap::new();
    {
        let mut stmt = rs
            .conn
            .prepare("SELECT id, file_id, parent_id, level FROM doc_sections")?;
        for row in stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                Sec {
                    file_id: r.get(1)?,
                    parent: r.get(2)?,
                    level: r.get(3)?,
                },
            ))
        })? {
            let (id, s) = row?;
            if s.level == 0 {
                preface.insert(s.file_id, id);
            }
            secs.insert(id, s);
        }
    }
    let chain_of = |id: i64| -> Vec<i64> {
        let mut chain = vec![id];
        let mut cur = secs.get(&id).and_then(|s| s.parent);
        while let Some(p) = cur {
            chain.push(p);
            cur = secs.get(&p).and_then(|s| s.parent);
        }
        if let Some(pre) = secs.get(&id).and_then(|s| preface.get(&s.file_id))
            && !chain.contains(pre)
        {
            chain.push(*pre);
        }
        chain
    };
    let doc_path_of: HashMap<i64, String> = {
        let mut stmt = rs
            .conn
            .prepare("SELECT s.id, f.path FROM doc_sections s JOIN files f ON f.id = s.file_id")?;
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mentions: Vec<Mention> = {
        let mut stmt = rs.conn.prepare(
            "SELECT section_id, path, names, is_call, line FROM doc_mentions ORDER BY id",
        )?;
        stmt.query_map([], |r| {
            Ok(Mention {
                section_id: r.get(0)?,
                path: r.get(1)?,
                names: split_names(&r.get::<_, String>(2)?),
                call: r.get::<_, i64>(3)? != 0,
                line: r.get(4)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?
    };

    // Links: resolve each to an indexed file; code files become section-scoped file evidence.
    let mut cited_files: HashMap<i64, HashSet<i64>> = HashMap::new();
    let mut link_targets: Vec<(i64, Option<i64>)> = Vec::new();
    {
        let mut stmt = rs
            .conn
            .prepare("SELECT id, section_id, target, wikilink FROM doc_links ORDER BY id")?;
        let rows: Vec<(i64, i64, String, bool)> = stmt
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0))
            })?
            .collect::<std::result::Result<_, _>>()?;
        for (id, section, target, wiki) in rows {
            let doc_path = doc_path_of.get(&section).map_or("", String::as_str);
            let hit = rs.files.match_link(&target, doc_path, wiki);
            if let Some(f) = hit
                && rs.files.get(f).is_some_and(|i| i.kind == "code")
            {
                cited_files.entry(section).or_default().insert(f);
            }
            link_targets.push((id, hit));
        }
    }
    for m in &mentions {
        if let Some(path) = &m.path {
            let doc_path = doc_path_of.get(&m.section_id).map_or("", String::as_str);
            if let Some(f) = rs.files.match_cited(path, doc_path, true) {
                cited_files.entry(m.section_id).or_default().insert(f);
            }
        }
    }

    let mut edges = Edges {
        map: HashMap::new(),
        cited: HashMap::new(),
    };
    let mut bare: Vec<&Mention> = Vec::new();
    // Pass 1: explicit evidence (path, dotted chain, or call parentheses) resolves directly.
    for m in &mentions {
        if m.names.is_empty() {
            continue;
        }
        let explicit = m.path.is_some() || m.names.len() > 1 || m.call;
        if !explicit {
            bare.push(m);
            continue;
        }
        if let Some(path) = &m.path {
            let doc_path = doc_path_of.get(&m.section_id).map_or("", String::as_str);
            if let Some(file) = rs.files.match_cited(path, doc_path, true)
                && let Some(t) = rs.resolve_chain(file, &m.names)?
            {
                edges.add(m.section_id, &t, EXTRACTED_CONFIDENCE, EXTRACTED, m.line);
            }
        } else if let Some(t) = rs.bare_target(&m.names)? {
            edges.add(m.section_id, &t, INFERRED_CONFIDENCE, INFERRED, m.line);
        }
    }
    // Pass 2a: classes and distinct identifiers link directly; methods and prose-like free
    // functions are held for the section-evidence passes.
    let mut methods: Vec<(&Mention, Sym, Sym)> = Vec::new();
    let mut functions: Vec<(&Mention, Sym)> = Vec::new();
    let mut single_words: Vec<(&Mention, Sym)> = Vec::new();
    for m in bare {
        let Some(t) = rs.bare_target(&m.names)? else {
            continue;
        };
        if t.class_like() {
            if is_single_english_word(&t.name) {
                single_words.push((m, t));
            } else {
                edges.add(m.section_id, &t, INFERRED_CONFIDENCE, INFERRED, m.line);
            }
        } else if let Some(owner) = rs.method_owner(&t)? {
            methods.push((m, t, owner));
        } else {
            let upper = t.name.chars().next().is_some_and(char::is_uppercase);
            let pascal_lang = rs
                .files
                .get(t.file_id)
                .is_some_and(|f| PASCAL_EXPORT_EXTS.contains(&ext_of(&f.path)));
            let prose_like = if upper {
                !pascal_lang
            } else {
                is_prose_like_label(&t.name)
            };
            if prose_like {
                functions.push((m, t));
            } else {
                edges.add(m.section_id, &t, INFERRED_CONFIDENCE, INFERRED, m.line);
            }
        }
    }
    // Pass 2a': a bare single-word class needs its defining file cited by the section chain, or
    // another symbol of that file of at least EVIDENCE_SYMBOL_MIN_CHARS characters. Every
    // decision is made before any edge is added, so one such link never vouches for another.
    let accepted: Vec<bool> = single_words
        .iter()
        .map(|(m, t)| {
            let chain = chain_of(m.section_id);
            chain
                .iter()
                .any(|s| cited_files.get(s).is_some_and(|f| f.contains(&t.file_id)))
                || chain.iter().any(|s| {
                    edges.cited.get(s).is_some_and(|v| {
                        v.iter().any(|c| {
                            c.file_id == t.file_id
                                && c.id != t.id
                                && c.name.chars().count() >= EVIDENCE_SYMBOL_MIN_CHARS
                        })
                    })
                })
        })
        .collect();
    for ((m, t), keep) in single_words.iter().zip(accepted) {
        if keep {
            edges.add(m.section_id, t, INFERRED_CONFIDENCE, INFERRED, m.line);
        }
    }
    // Pass 2b: a bare method needs its owner type cited by the section chain.
    for (m, t, owner) in methods {
        let owner_cited = chain_of(m.section_id).iter().any(|s| {
            edges.cited.get(s).is_some_and(|v| {
                v.iter().any(|c| {
                    c.id == owner.id
                        || (c.class_like() && c.name == owner.name && c.file_id == owner.file_id)
                })
            })
        });
        if owner_cited {
            edges.add(m.section_id, &t, INFERRED_CONFIDENCE, INFERRED, m.line);
        }
    }
    // Pass 2c: a prose-like bare free function needs its defining file (or another symbol of
    // that file) cited by the section chain.
    for (m, t) in functions {
        let chain = chain_of(m.section_id);
        let file_cited = chain
            .iter()
            .any(|s| cited_files.get(s).is_some_and(|f| f.contains(&t.file_id)))
            || chain.iter().any(|s| {
                edges
                    .cited
                    .get(s)
                    .is_some_and(|v| v.iter().any(|c| c.file_id == t.file_id))
            });
        if file_cited {
            edges.add(m.section_id, &t, INFERRED_CONFIDENCE, INFERRED, m.line);
        }
    }
    let refs: RefMap = edges.map.into_iter().map(|((s, y), v)| (s, y, v)).collect();
    Ok((refs, link_targets, mentions.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_test_support::{code_item, doc_item, put_code, put_doc, stat, sym};

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    /// `(heading_path, symbol name, file, confidence, provenance)` for every stored reference.
    fn refs(s: &Store) -> Vec<(String, String, String, f64, String)> {
        let mut stmt = s
            .conn
            .prepare(
                "SELECT d.heading_path, y.name, f.path, r.confidence, r.provenance
                 FROM doc_refs r JOIN doc_sections d ON d.id = r.section_id
                 JOIN symbols y ON y.id = r.symbol_id JOIN files f ON f.id = y.file_id
                 ORDER BY d.heading_path, y.name, f.path",
            )
            .unwrap();
        stmt.query_map([], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
    }

    fn names(s: &Store) -> Vec<String> {
        refs(s)
            .into_iter()
            .map(|r| format!("{}->{}", r.0, r.1))
            .collect()
    }

    #[test]
    fn a_unique_bare_class_name_links_inferred_at_095() {
        let mut s = store();
        put_code(
            &mut s,
            "src/widget.rs",
            vec![sym("src/widget.rs", "WidgetPanel", "struct", 1, 9)],
        );
        put_doc(&mut s, "docs/a.md", "# Design\nThe `WidgetPanel` draws.\n");
        let stats = s.resolve_doc_refs().unwrap();
        assert!(stats.changed);
        assert_eq!(
            refs(&s),
            vec![(
                "Design".into(),
                "WidgetPanel".into(),
                "src/widget.rs".into(),
                0.95,
                "INFERRED".into()
            )]
        );
    }

    #[test]
    fn an_ambiguous_bare_name_makes_no_edge_and_a_path_qualified_mention_picks_one() {
        let mut s = store();
        put_code(
            &mut s,
            "src/a.rs",
            vec![sym("src/a.rs", "Widget", "struct", 1, 5)],
        );
        put_code(
            &mut s,
            "src/b.rs",
            vec![sym("src/b.rs", "Widget", "struct", 1, 5)],
        );
        put_doc(
            &mut s,
            "docs/a.md",
            "# Bare\nThe `Widget`.\n# Qualified\nThe `src/b.rs::Widget`.\n",
        );
        s.resolve_doc_refs().unwrap();
        assert_eq!(
            refs(&s),
            vec![(
                "Qualified".into(),
                "Widget".into(),
                "src/b.rs".into(),
                1.0,
                "EXTRACTED".into()
            )]
        );
    }

    #[test]
    fn a_path_qualified_name_that_does_not_exist_in_the_cited_file_links_nothing() {
        let mut s = store();
        put_code(
            &mut s,
            "src/a.rs",
            vec![sym("src/a.rs", "Real", "struct", 1, 5)],
        );
        put_code(
            &mut s,
            "src/b.rs",
            vec![sym("src/b.rs", "Ghost", "struct", 1, 5)],
        );
        put_doc(&mut s, "d.md", "# T\n`src/a.rs::Ghost`\n");
        s.resolve_doc_refs().unwrap();
        assert!(refs(&s).is_empty());
    }

    #[test]
    fn prose_like_free_functions_need_the_section_to_cite_their_file() {
        let mut s = store();
        put_code(
            &mut s,
            "src/auth.rs",
            vec![
                sym("src/auth.rs", "token", "function", 1, 5),
                sym("src/auth.rs", "parse_config", "function", 7, 9),
            ],
        );
        put_doc(
            &mut s,
            "docs/a.md",
            "# Alone\nthe `token`\n# Snake\nonly `parse_config`\n# Cited\nin `src/auth.rs` the `token` returns\n## Nested\nalso `token`\n# Linked\nsee [auth](../src/auth.rs): `token`\n# Sibling\n`token`\n",
        );
        s.resolve_doc_refs().unwrap();
        let got = names(&s);
        assert!(
            got.contains(&"Snake->parse_config".to_string()),
            "snake_case is distinct: {got:?}"
        );
        assert!(!got.contains(&"Alone->token".to_string()), "{got:?}");
        assert!(got.contains(&"Cited->token".to_string()), "{got:?}");
        assert!(
            got.contains(&"Cited > Nested->token".to_string()),
            "nested sections inherit: {got:?}"
        );
        assert!(
            got.contains(&"Linked->token".to_string()),
            "a link to the file is evidence: {got:?}"
        );
        assert!(
            !got.contains(&"Sibling->token".to_string()),
            "siblings are not covered: {got:?}"
        );
    }

    #[test]
    fn a_bare_method_needs_its_owner_type_cited_in_the_section_chain() {
        let mut s = store();
        put_code(
            &mut s,
            "src/w.rs",
            vec![
                sym("src/w.rs", "WidgetPanel", "struct", 1, 3),
                sym("src/w.rs", "WidgetPanel", "impl", 5, 20),
                sym("src/w.rs", "render", "function", 7, 10),
            ],
        );
        put_doc(
            &mut s,
            "d.md",
            "# Without\n`render`\n# With\nthe `WidgetPanel`: `render` paints\n",
        );
        s.resolve_doc_refs().unwrap();
        let got = names(&s);
        assert!(!got.contains(&"Without->render".to_string()), "{got:?}");
        assert!(got.contains(&"With->render".to_string()), "{got:?}");
        assert!(got.contains(&"With->WidgetPanel".to_string()), "{got:?}");
    }

    #[test]
    fn a_call_or_dotted_chain_resolves_without_section_evidence_and_qualifiers_must_match() {
        let mut s = store();
        put_code(
            &mut s,
            "pkg/mod.rs",
            vec![sym("pkg/mod.rs", "render", "function", 1, 3)],
        );
        put_code(
            &mut s,
            "other/x.rs",
            vec![sym("other/x.rs", "draw", "function", 1, 3)],
        );
        put_doc(
            &mut s,
            "d.md",
            "# T\n`render()` `pkg.render` `nope.render` `mod.render`\n# U\n`draw()` `pkg.draw`\n",
        );
        s.resolve_doc_refs().unwrap();
        assert_eq!(names(&s), vec!["T->render", "U->draw"]);
    }

    #[test]
    fn language_builtin_names_alone_are_not_symbols_but_qualified_ones_can_be() {
        let mut s = store();
        put_code(
            &mut s,
            "src/m.rs",
            vec![
                sym("src/m.rs", "Map", "struct", 1, 3),
                sym("src/m.rs", "open", "function", 5, 6),
            ],
        );
        put_doc(&mut s, "d.md", "# T\n`Map` `m.open`\n");
        s.resolve_doc_refs().unwrap();
        assert_eq!(names(&s), vec!["T->open"]);
    }

    #[test]
    fn links_resolve_to_indexed_files_and_wikilinks_accept_bare_note_names() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/a.md",
            "# T\n[x](b.md) [y](missing.md) [[c]] [z](https://x.io) [w](b.md#frag)\n",
        );
        put_doc(&mut s, "docs/b.md", "# B\n");
        put_doc(&mut s, "notes/c.md", "# C\n");
        let stats = s.resolve_doc_refs().unwrap();
        assert_eq!(stats.links_resolved, 3);
        let mut stmt = s.conn.prepare("SELECT l.target, f.path, l.provenance FROM doc_links l LEFT JOIN files f ON f.id = l.target_file_id ORDER BY l.id").unwrap();
        let rows: Vec<(String, Option<String>, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            rows[0],
            (
                "b.md".into(),
                Some("docs/b.md".into()),
                Some("EXTRACTED".into())
            )
        );
        assert_eq!(rows[1].1, None);
        assert_eq!(rows[2].1, Some("docs/b.md".into()));
        assert_eq!(
            rows[3],
            (
                "c".into(),
                Some("notes/c.md".into()),
                Some("EXTRACTED".into())
            )
        );
    }

    #[test]
    fn resolution_follows_code_changes_and_a_second_run_writes_nothing() {
        let mut s = store();
        put_code(
            &mut s,
            "src/w.rs",
            vec![sym("src/w.rs", "WidgetPanel", "struct", 1, 3)],
        );
        put_doc(&mut s, "d.md", "# T\n`WidgetPanel`\n");
        assert!(s.resolve_doc_refs().unwrap().changed);
        assert!(!s.resolve_doc_refs().unwrap().changed);
        put_code(
            &mut s,
            "src/z.rs",
            vec![sym("src/z.rs", "WidgetPanel", "struct", 1, 3)],
        );
        assert!(s.resolve_doc_refs().unwrap().changed);
        assert!(
            refs(&s).is_empty(),
            "a second definition makes the bare name ambiguous"
        );
        s.prune_missing_files(
            &["src/w.rs".to_string(), "d.md".to_string()]
                .into_iter()
                .collect(),
        )
        .unwrap();
        s.resolve_doc_refs().unwrap();
        assert_eq!(names(&s), vec!["T->WidgetPanel"]);
    }

    #[test]
    fn docs_for_symbol_and_symbols_for_section_read_the_stored_links() {
        let mut s = store();
        put_code(
            &mut s,
            "src/w.rs",
            vec![sym("src/w.rs", "WidgetPanel", "struct", 4, 9)],
        );
        put_doc(
            &mut s,
            "d.md",
            "# A\n`WidgetPanel`\n# B\n`src/w.rs::WidgetPanel`\n",
        );
        s.resolve_doc_refs().unwrap();
        let symbol_id: i64 = s
            .conn
            .query_row("SELECT id FROM symbols WHERE name='WidgetPanel'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let cites = s.docs_for_symbol(symbol_id, 10).unwrap();
        assert_eq!(cites.len(), 2);
        assert_eq!(
            (
                cites[0].section.heading_path.as_str(),
                cites[0].confidence,
                cites[0].provenance.as_str()
            ),
            ("B", 1.0, "EXTRACTED")
        );
        assert_eq!(
            (
                cites[0].section.file_path.as_str(),
                cites[0].section.line_start,
                cites[0].line
            ),
            ("d.md", 3, 4)
        );
        let syms = s
            .symbols_for_section(cites[0].section.section_id, 10)
            .unwrap();
        assert_eq!(
            (
                syms[0].name.as_str(),
                syms[0].file_path.as_str(),
                syms[0].start_line
            ),
            ("WidgetPanel", "src/w.rs", 4)
        );
        assert_eq!(s.docs_for_symbol(symbol_id, 1).unwrap().len(), 1);
    }

    #[test]
    fn stale_flags_a_missing_cited_symbol_and_code_changed_after_the_doc_was_indexed() {
        let mut s = store();
        s.commit_file_batch(
            &[code_item(
                "src/w.rs",
                1,
                vec![sym("src/w.rs", "Real", "struct", 1, 3)],
            )],
            &[],
            "",
        )
        .unwrap();
        put_doc(
            &mut s,
            "d.md",
            "# Gone\n`src/w.rs::Vanished`\n# Fine\n`src/w.rs::Real`\n# Missing file\n`src/old.rs::Thing`\n# File only\n`src/old.rs` and `src/w.rs`\n",
        );
        let ids: Vec<i64> = {
            let mut st = s
                .conn
                .prepare("SELECT id FROM doc_sections ORDER BY line_start")
                .unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let stale = s.doc_stale_reasons(&ids).unwrap();
        assert_eq!(
            stale.get(&ids[0]),
            Some(&vec!["cites Vanished".to_string()])
        );
        assert_eq!(stale.get(&ids[1]), None);
        assert_eq!(stale.get(&ids[2]), Some(&vec!["cites Thing".to_string()]));
        assert_eq!(
            stale.get(&ids[3]),
            None,
            "a bare file citation has no symbol to go stale"
        );
        // Code modified after the doc was indexed (mtime far in the future).
        let mut changed = code_item("src/w.rs", 1, vec![sym("src/w.rs", "Real", "struct", 1, 3)]);
        changed.stat = stat(4_000_000_000);
        changed.blake3 = "new".into();
        s.commit_file_batch(&[changed], &[], "").unwrap();
        let stale = s.doc_stale_reasons(&ids).unwrap();
        assert_eq!(stale.get(&ids[1]), Some(&vec!["w.rs changed".to_string()]));
        assert_eq!(stale.get(&ids[0]).map(Vec::len), Some(2));
        assert_eq!(
            stale.get(&ids[3]),
            Some(&vec!["w.rs changed".to_string()]),
            "a cited file counts too"
        );
        // Re-indexing the doc after the change clears nothing here (mtime is in the future), but an
        // unchanged mtime does: put the code back and re-index the doc.
        s.commit_file_batch(
            &[code_item(
                "src/w.rs",
                1,
                vec![sym("src/w.rs", "Real", "struct", 1, 3)],
            )],
            &[doc_item("d.md", "# Fine\n`src/w.rs::Real`\n")],
            "",
        )
        .unwrap();
        let fine: Vec<i64> = {
            let mut st = s.conn.prepare("SELECT id FROM doc_sections").unwrap();
            st.query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        assert!(s.doc_stale_reasons(&fine).unwrap().is_empty());
    }

    #[test]
    fn a_project_without_document_mentions_resolves_nothing_and_writes_nothing() {
        let mut s = store();
        put_code(
            &mut s,
            "src/w.rs",
            vec![sym("src/w.rs", "Widget", "struct", 1, 3)],
        );
        put_doc(&mut s, "d.md", "# T\nplain prose\n");
        assert_eq!(s.resolve_doc_refs().unwrap(), DocRefStats::default());
    }

    #[test]
    fn matching_rules_for_files_and_links() {
        assert_eq!(normalize("a/./b/../c.rs"), "a/c.rs");
        assert_eq!(join_rel("docs/x.md", "../src/a.rs"), "src/a.rs");
        assert_eq!(join_rel("x.md", "a.rs"), "a.rs");
        assert_eq!(percent_decode("my%20note.md"), "my note.md");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz한"), "%zz한");
        assert!(is_prose_like_label("token"));
        assert!(!is_prose_like_label("parse_config"));
        assert!(!is_prose_like_label("parseConfig"));
    }

    #[test]
    fn a_bare_single_english_word_class_needs_section_evidence() {
        let mut s = store();
        put_code(
            &mut s,
            "sidecars/jcode/src/runtime_ssh_accounts.rs",
            vec![sym(
                "sidecars/jcode/src/runtime_ssh_accounts.rs",
                "Review",
                "struct",
                1,
                9,
            )],
        );
        put_code(
            &mut s,
            "src/keys.rs",
            vec![sym("src/keys.rs", "Down", "enum", 1, 4)],
        );
        put_doc(
            &mut s,
            "docs/specs/kanban.md",
            "# Task status\nA task moves to `Review`, then `Done`.\n# Keys\nPress `Down` to move.\n",
        );
        s.resolve_doc_refs().unwrap();
        assert_eq!(names(&s), Vec::<String>::new());
    }

    #[test]
    fn a_single_word_class_links_when_the_section_chain_cites_its_file() {
        let mut s = store();
        put_code(
            &mut s,
            "src/replica.rs",
            vec![sym("src/replica.rs", "Replica", "struct", 1, 9)],
        );
        put_doc(
            &mut s,
            "docs/plan.md",
            "# Replication module\nCode lives in `src/replica.rs`.\n## Types\nThe `Replica` holds state.\n# Elsewhere\nThe `Replica` is mentioned here too.\n",
        );
        s.resolve_doc_refs().unwrap();
        assert_eq!(names(&s), vec!["Replication module > Types->Replica"]);
    }

    #[test]
    fn a_single_word_class_links_when_the_chain_cites_another_symbol_of_its_file() {
        let mut s = store();
        put_code(
            &mut s,
            "src/replica.rs",
            vec![
                sym("src/replica.rs", "Replica", "struct", 1, 9),
                sym("src/replica.rs", "sync_replicas", "function", 10, 19),
                sym("src/replica.rs", "a_bc", "function", 20, 29),
            ],
        );
        put_doc(
            &mut s,
            "docs/plan.md",
            "# Long name\nCall `sync_replicas` for groups.\nThe `Replica` is one member.\n# Short name\nCall `a_bc` here.\nThe `Replica` is one member.\n",
        );
        s.resolve_doc_refs().unwrap();
        let got = names(&s);
        assert!(got.contains(&"Long name->Replica".to_string()), "{got:?}");
        assert!(
            !got.contains(&"Short name->Replica".to_string()),
            "a neighbour of 4 characters is too weak: {got:?}"
        );
    }

    #[test]
    fn qualified_and_multi_word_class_mentions_still_link_without_section_evidence() {
        let mut s = store();
        put_code(
            &mut s,
            "src/runtime.rs",
            vec![
                sym("src/runtime.rs", "Review", "struct", 1, 9),
                sym("src/runtime.rs", "ReviewQueue", "struct", 10, 19),
            ],
        );
        put_doc(
            &mut s,
            "docs/a.md",
            "# Dotted\nSee `runtime::Review`.\n# Multi\nSee `ReviewQueue`.\n",
        );
        s.resolve_doc_refs().unwrap();
        assert_eq!(names(&s), vec!["Dotted->Review", "Multi->ReviewQueue"]);
    }
}
