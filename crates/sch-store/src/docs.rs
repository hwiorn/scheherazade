//! Heading-level document sections: storage, ranked FTS5 search, section lookup.
//!
//! One row per heading section in `doc_sections` (own text, line-addressed); `fts_doc_sections`
//! holds the identifier-expanded `heading_path + text` under the section id as rowid. A delete
//! trigger on `doc_sections` keeps the FTS table in step with every removal path (re-extraction,
//! file deletion, cascade). Mentions and links extracted from each section are kept raw so the
//! doc-to-code resolution (`doc_refs.rs`) can be recomputed when code changes.

use super::doc_rebuild::Refill;
use super::{Store, is_busy_error, retry_busy, retry_busy_for};
use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use sch_docs::sections::DocSection;
use sch_docs::tokens::{fts_match_query, index_text, indexed_body, query_terms};
use std::time::Duration;

/// The FTS table's tokenizer declaration, one literal for the schema, the rebuild and the check
/// that finds a table declared differently (the rebuild would loop on every open if they drifted).
/// Combining marks stay inside words, matching the query-side split in `sch_docs::tokens`.
macro_rules! fts_tokenizer {
    () => {
        "unicode61 categories 'L* N* Co M*'"
    };
}
const FTS_TOKENIZER: &str = fts_tokenizer!();

/// Meta key recording that the FTS content is in the current format, and under which extraction
/// policy that was last known to hold.
const DOC_FTS_FORMAT_KEY: &str = "doc_fts_format";
/// What the FTS table was filled with: the tokenization format (`3`: ICU words beside the
/// bigrams of Han, Kana and Thai) and the segmenter that cut the words, so a new ICU version or
/// data forces one rebuild. `2` was 0.6.0: bigrams only.
pub(super) fn doc_fts_format() -> &'static str {
    static FORMAT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    FORMAT.get_or_init(|| format!("3-{}", sch_docs::segment::segmenter_format()))
}
/// The first extraction policy number whose rows are written bigrammed (`12:compact`).
const FTS_FORMAT_MIN_POLICY: u32 = 12;
/// How long an opener waits for another process's rebuild of a big index to finish.
const REBUILD_WAIT: Duration = Duration::from_secs(300);

/// Lets a test stop or slow `rebuild_stale_doc_fts` after a given number of refilled rows, on the
/// calling thread only.
#[cfg(test)]
pub(super) mod rebuild_hook {
    use std::cell::Cell;
    use std::time::Duration;

    #[derive(Clone, Copy)]
    pub(crate) enum Action {
        Fail,
        Sleep(Duration),
    }

    thread_local! {
        static AT: Cell<Option<(usize, Action)>> = const { Cell::new(None) };
        static WAIT: Cell<Option<Duration>> = const { Cell::new(None) };
    }

    pub(crate) fn set_wait(wait: Duration) {
        WAIT.with(|c| c.set(Some(wait)));
    }

    pub(super) fn wait() -> Option<Duration> {
        WAIT.with(Cell::get)
    }

    pub(crate) fn set(after_rows: usize, action: Action) {
        AT.with(|c| c.set(Some((after_rows, action))));
    }

    pub(super) fn on_row(done: usize) -> rusqlite::Result<()> {
        AT.with(|c| match c.get() {
            Some((n, action)) if n == done => {
                c.set(None);
                match action {
                    Action::Fail => Err(rusqlite::Error::ExecuteReturnedResults),
                    Action::Sleep(d) => {
                        std::thread::sleep(d);
                        Ok(())
                    }
                }
            }
            _ => Ok(()),
        })
    }
}

pub(super) const DOC_SECTIONS_SCHEMA: &str = concat!(
    "
CREATE TABLE IF NOT EXISTS doc_sections (
    id INTEGER PRIMARY KEY,
    file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
    parent_id INTEGER REFERENCES doc_sections(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    level INTEGER NOT NULL,
    title TEXT NOT NULL,
    heading_path TEXT NOT NULL,
    line_start INTEGER NOT NULL,
    line_end INTEGER NOT NULL,
    subtree_end INTEGER NOT NULL,
    contiguous INTEGER NOT NULL,
    text TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_doc_sections_file ON doc_sections(file_id, line_start);
CREATE INDEX IF NOT EXISTS idx_doc_sections_parent ON doc_sections(parent_id);
CREATE VIRTUAL TABLE IF NOT EXISTS fts_doc_sections USING fts5(content, tokenize=\"",
    fts_tokenizer!(),
    "\");
CREATE TRIGGER IF NOT EXISTS doc_sections_ad AFTER DELETE ON doc_sections BEGIN
    DELETE FROM fts_doc_sections WHERE rowid = OLD.id;
END;
CREATE TABLE IF NOT EXISTS doc_mentions (
    id INTEGER PRIMARY KEY,
    section_id INTEGER NOT NULL REFERENCES doc_sections(id) ON DELETE CASCADE,
    path TEXT,
    names TEXT NOT NULL,
    is_call INTEGER NOT NULL,
    line INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_doc_mentions_section ON doc_mentions(section_id);
CREATE TABLE IF NOT EXISTS doc_links (
    id INTEGER PRIMARY KEY,
    section_id INTEGER NOT NULL REFERENCES doc_sections(id) ON DELETE CASCADE,
    target TEXT NOT NULL,
    wikilink INTEGER NOT NULL,
    line INTEGER NOT NULL,
    target_file_id INTEGER REFERENCES files(id) ON DELETE SET NULL,
    confidence REAL,
    provenance TEXT
);
CREATE INDEX IF NOT EXISTS idx_doc_links_section ON doc_links(section_id);
CREATE INDEX IF NOT EXISTS idx_doc_links_target ON doc_links(target_file_id);
CREATE TABLE IF NOT EXISTS doc_refs (
    section_id INTEGER NOT NULL REFERENCES doc_sections(id) ON DELETE CASCADE,
    symbol_id INTEGER NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
    confidence REAL NOT NULL,
    provenance TEXT NOT NULL,
    line INTEGER NOT NULL,
    PRIMARY KEY (section_id, symbol_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_doc_refs_symbol ON doc_refs(symbol_id);
"
);

const SNIPPET_CHARS: usize = 200;
pub const DEFAULT_SECTION_CHARS: usize = 2000;
const MENTION_SEP: char = '\n';

/// A ranked section hit, addressed by `file_path:hit_line`.
#[derive(Debug, Clone, PartialEq)]
pub struct DocSectionHit {
    pub section_id: i64,
    pub file_path: String,
    pub title: String,
    pub heading_path: String,
    pub line_start: u32,
    pub line_end: u32,
    /// The line of the section that best matches the query (the heading line when none does).
    pub hit_line: u32,
    pub snippet: String,
    pub score: f64,
}

/// A section's identity and extent, as shown in citations.
#[derive(Debug, Clone, PartialEq)]
pub struct DocSectionRef {
    pub section_id: i64,
    pub file_path: String,
    pub heading_path: String,
    pub line_start: u32,
    pub line_end: u32,
}

/// A section that cites a symbol.
#[derive(Debug, Clone, PartialEq)]
pub struct DocCitation {
    pub section: DocSectionRef,
    /// 1.0 for path-qualified mentions (`EXTRACTED`), 0.95 for unique bare mentions (`INFERRED`).
    pub confidence: f64,
    pub provenance: String,
    /// The line of the section that makes the citation.
    pub line: u32,
}

impl DocCitation {
    /// One line for a caller listing where a symbol is documented:
    /// `path:line (heading path)`, with `(stale: ...)` appended when `stale` is not empty.
    pub fn display(&self, stale: &[String]) -> String {
        let mut out = format!(
            "{}:{} ({})",
            self.section.file_path, self.line, self.section.heading_path
        );
        if !stale.is_empty() {
            out.push_str(&format!(" (stale: {})", stale.join("; ")));
        }
        out
    }
}

/// A code symbol a section cites.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionSymbol {
    pub symbol_id: i64,
    pub name: String,
    pub kind: String,
    pub file_path: String,
    pub start_line: u32,
    pub confidence: f64,
    pub provenance: String,
}

/// A section's text (its own lines and its subsections', up to `max_chars`).
#[derive(Debug, Clone, PartialEq)]
pub struct SectionText {
    pub section: DocSectionRef,
    pub subtree_end: u32,
    pub text: String,
    pub truncated: bool,
}

pub enum SectionLookup {
    Found(SectionText),
    NotFound,
    /// Several sections tie for the best match; never guess between them.
    Ambiguous(Vec<DocSectionRef>),
}

pub(super) fn replace_file_sections(
    tx: &Transaction,
    file_id: i64,
    sections: &[DocSection],
) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM doc_sections WHERE file_id = ?1")?
        .execute(params![file_id])?;
    let mut ids: Vec<i64> = Vec::with_capacity(sections.len());
    let mut ins = tx.prepare_cached(
        "INSERT INTO doc_sections
            (file_id, parent_id, ordinal, level, title, heading_path, line_start, line_end,
             subtree_end, contiguous, text)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
    )?;
    let mut ins_fts =
        tx.prepare_cached("INSERT INTO fts_doc_sections(rowid, content) VALUES (?1, ?2)")?;
    let mut ins_mention = tx.prepare_cached(
        "INSERT INTO doc_mentions (section_id, path, names, is_call, line) VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut ins_link = tx.prepare_cached(
        "INSERT INTO doc_links (section_id, target, wikilink, line) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for s in sections {
        let parent = s.parent.and_then(|p| ids.get(p).copied());
        ins.execute(params![
            file_id,
            parent,
            s.ordinal as i64,
            s.level as i64,
            s.title,
            s.heading_path,
            s.line_start as i64,
            s.line_end as i64,
            s.subtree_end as i64,
            s.contiguous as i64,
            s.text
        ])?;
        let id = tx.last_insert_rowid();
        ids.push(id);
        let content = index_text(&s.heading_path, &s.text);
        ins_fts.execute(params![id, content])?;
        for m in &s.mentions {
            ins_mention.execute(params![
                id,
                m.path,
                m.names.join(&MENTION_SEP.to_string()),
                m.call as i64,
                m.line as i64
            ])?;
        }
        for l in &s.links {
            ins_link.execute(params![id, l.target, l.wikilink as i64, l.line as i64])?;
        }
    }
    Ok(())
}

/// One `sch_meta` value, read through whatever connection or transaction the caller holds.
fn meta_in(conn: &rusqlite::Connection, key: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM sch_meta WHERE key = ?1",
        params![key],
        |r| r.get(0),
    )
    .optional()
}

pub(super) fn split_names(joined: &str) -> Vec<String> {
    if joined.is_empty() {
        return Vec::new();
    }
    joined.split(MENTION_SEP).map(str::to_string).collect()
}

fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}...", &s[..i]),
        None => s.to_string(),
    }
}

/// Position the window without slicing through a UTF-8 character.
fn snippet_at(line: &str, pos: usize) -> String {
    if line.chars().nth(SNIPPET_CHARS).is_none() {
        return line.to_owned();
    }
    let from = line[..pos]
        .char_indices()
        .rev()
        .nth(SNIPPET_CHARS / 4)
        .map_or(0, |(i, _)| i);
    truncate_chars(&line[from..], SNIPPET_CHARS - 3)
}

/// Prefer coverage, then an intact identifier or phrase, then the earliest line.
fn best_line<'a>(text: &'a str, terms: &[String], literal: &str) -> (usize, &'a str) {
    let mut best = (0, "");
    let mut score = (0, false);
    for (i, line) in text.lines().enumerate() {
        let lower = line.to_lowercase();
        let n = terms.iter().filter(|t| lower.contains(t.as_str())).count();
        let candidate = (n, lower.contains(literal));
        if i == 0 || candidate > score {
            best = (i, line);
            score = candidate;
            if candidate == (terms.len(), true) {
                break;
            }
        }
    }
    best
}

fn rebuild_wait() -> Duration {
    #[cfg(test)]
    if let Some(wait) = rebuild_hook::wait() {
        return wait;
    }
    REBUILD_WAIT
}

impl Store {
    pub(super) fn migrate_doc_sections(&self) -> Result<()> {
        retry_busy(|| self.conn.execute_batch(DOC_SECTIONS_SCHEMA))?;
        // Runs once more because the schema above has just created the table on a new index,
        // and that table has to be stamped; on an existing one the early call in `migrate` has
        // already done the work and this is a plain read.
        self.rebuild_stale_doc_fts()
    }

    /// `CREATE ... IF NOT EXISTS` never changes the tokenizer of a table that exists, so an index
    /// built by an older binary keeps `unicode61` without combining marks, and a binary of
    /// extraction policy 11 (0.5.x) that converts a newer index writes its rows into the new table
    /// without bigrams. Either way (and for any other stamp, such as the one a 0.6.0 index has)
    /// the table is dropped and refilled from `doc_sections` in one write transaction: a failure
    /// leaves the old table untouched (all or nothing, no partial state to resume), a finished run
    /// leaves the new one, and the recheck inside the transaction makes two processes opening the
    /// index at once rebuild it once. Searches work from the moment this returns; the
    /// extraction-policy conversion then re-extracts every file as usual.
    ///
    /// The check is a plain read first, so an up-to-date index takes no write lock. An opener that
    /// finds a rebuild pending while another process runs it waits for the lock up to
    /// `REBUILD_WAIT`, much longer than an ordinary migration step.
    pub(super) fn rebuild_stale_doc_fts(&self) -> Result<()> {
        if self.rebuild.is_some() {
            // `open_deferred` starts the rebuild itself, beside the opener.
            return Ok(());
        }
        refill_stale_fts(&self.conn, &mut Refill::blocking())
    }

    /// Ranked search over heading sections: BM25 on the identifier-expanded text, OR-ed terms,
    /// terms of 2+ characters also match as prefixes (lets a Korean stem find its inflections).
    pub fn search_doc_sections(&self, query: &str, limit: usize) -> Result<Vec<DocSectionHit>> {
        if let Some(unavailable) = self.doc_index_unavailable() {
            return Err(unavailable.into());
        }
        let Some(expr) = fts_match_query(query, 1, Some(2)) else {
            return Ok(Vec::new());
        };
        let literal = query.trim().to_lowercase();
        let terms = query_terms(query, 1);
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.id, f.path, s.title, s.heading_path, s.line_start, s.line_end, s.contiguous,
                    s.text, bm25(fts_doc_sections)
             FROM fts_doc_sections
             JOIN doc_sections s ON s.id = fts_doc_sections.rowid
             JOIN files f ON f.id = s.file_id
             WHERE fts_doc_sections MATCH ?1
             ORDER BY bm25(fts_doc_sections), f.path, s.line_start
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![expr, limit as i64], |r| {
            let text: String = r.get(7)?;
            let line_start = r.get::<_, i64>(4)? as u32;
            let contiguous = r.get::<_, i64>(6)? != 0;
            let (idx, line) = best_line(&text, &terms, &literal);
            Ok(DocSectionHit {
                section_id: r.get(0)?,
                file_path: r.get(1)?,
                title: r.get(2)?,
                heading_path: r.get(3)?,
                line_start,
                line_end: r.get::<_, i64>(5)? as u32,
                hit_line: if contiguous {
                    line_start + idx as u32
                } else {
                    line_start
                },
                snippet: {
                    let line = line.trim();
                    let lower = line.to_ascii_lowercase();
                    let pos = terms
                        .iter()
                        .filter_map(|term| lower.find(term))
                        .min()
                        .unwrap_or(0);
                    snippet_at(line, pos)
                },
                score: -r.get::<_, f64>(8)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Count only row IDs for the truncation notice, never materialize hidden
    /// bodies or snippets. Call in the same read snapshot as search_doc_sections.
    pub fn count_matching_sections(&self, query: &str, cap: usize) -> Result<usize> {
        if let Some(unavailable) = self.doc_index_unavailable() {
            return Err(unavailable.into());
        }
        let Some(expr) = fts_match_query(query, 1, Some(2)) else {
            return Ok(0);
        };
        let mut stmt = self.conn.prepare_cached(
            "SELECT count(*) FROM (SELECT rowid FROM fts_doc_sections
             WHERE fts_doc_sections MATCH ?1 LIMIT ?2)",
        )?;
        Ok(stmt.query_row(params![expr, i64::try_from(cap)?], |row| row.get(0))?)
    }

    pub fn doc_section_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM doc_sections", [], |r| r.get(0))?)
    }

    /// Rows of the FTS table (equals `doc_section_count` unless an index entry leaked).
    pub fn doc_fts_row_count(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM fts_doc_sections", [], |r| r.get(0))?)
    }

    /// The section a key names: a numeric id, `path::Heading`, a heading path or a title. Scores
    /// follow Graphify `serve.py` name tiers (exact 1000, prefix 100, substring 1); a tie for the
    /// best score is refused, not guessed.
    pub fn find_doc_section(&self, key: &str) -> Result<Option<Vec<DocSectionRef>>> {
        let key = key.trim();
        if key.is_empty() {
            return Ok(None);
        }
        if let Ok(id) = key.parse::<i64>() {
            let by_id = self.section_ref(id)?;
            if by_id.is_some() {
                return Ok(by_id.map(|s| vec![s]));
            }
        }
        let (file_part, heading_part) = match key.split_once("::") {
            Some((f, h)) if !f.is_empty() && !h.is_empty() => (Some(f), h),
            _ => (None, key),
        };
        let needle = heading_part.to_lowercase();
        // SQLite lower() folds only ASCII. Rank with the same Unicode conversion
        // as the key and materialize only the best matches, not every substring.
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.id, f.path, s.title, s.heading_path, s.line_start, s.line_end
             FROM doc_sections s JOIN files f ON f.id = s.file_id
             WHERE s.level > 0",
        )?;
        let mut rows = stmt.query([])?;
        let mut best = Vec::new();
        let mut top = 0;
        while let Some(r) = rows.next()? {
            let file = r.get_ref(1)?.as_str()?;
            if file_part.is_some_and(|suffix| !file.ends_with(suffix)) {
                continue;
            }
            let title = r.get_ref(2)?.as_str()?.to_lowercase();
            let heading = r.get_ref(3)?.as_str()?;
            let path = heading.to_lowercase();
            let score = if title == needle || path == needle {
                1000
            } else if top <= 100 && (title.starts_with(&needle) || path.starts_with(&needle)) {
                100
            } else if top <= 1 && (title.contains(&needle) || path.contains(&needle)) {
                1
            } else {
                continue;
            };
            if score > top {
                best.clear();
                top = score;
            }
            best.push(DocSectionRef {
                section_id: r.get(0)?,
                file_path: file.to_owned(),
                heading_path: heading.to_owned(),
                line_start: r.get::<_, i64>(4)? as u32,
                line_end: r.get::<_, i64>(5)? as u32,
            });
        }
        best.sort_by(|a, b| (&a.file_path, a.line_start).cmp(&(&b.file_path, b.line_start)));
        Ok((!best.is_empty()).then_some(best))
    }

    pub fn section_ref(&self, id: i64) -> Result<Option<DocSectionRef>> {
        Ok(self
            .conn
            .query_row(
                "SELECT s.id, f.path, s.heading_path, s.line_start, s.line_end
                 FROM doc_sections s JOIN files f ON f.id = s.file_id WHERE s.id = ?1",
                params![id],
                |r| {
                    Ok(DocSectionRef {
                        section_id: r.get(0)?,
                        file_path: r.get(1)?,
                        heading_path: r.get(2)?,
                        line_start: r.get::<_, i64>(3)? as u32,
                        line_end: r.get::<_, i64>(4)? as u32,
                    })
                },
            )
            .optional()?)
    }

    /// Text of a section and its subsections (Graphify `sections.py` `read_section`), capped at
    /// `max_chars` characters.
    pub fn get_doc_section(&self, key: &str, max_chars: usize) -> Result<SectionLookup> {
        let Some(mut found) = self.find_doc_section(key)? else {
            return Ok(SectionLookup::NotFound);
        };
        if found.len() > 1 {
            found.truncate(8);
            return Ok(SectionLookup::Ambiguous(found));
        }
        let section = found.remove(0);
        let (file_id, subtree_end): (i64, i64) = self.conn.query_row(
            "SELECT file_id, subtree_end FROM doc_sections WHERE id = ?1",
            params![section.section_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut stmt = self.conn.prepare_cached(
            "SELECT text FROM doc_sections
             WHERE file_id = ?1 AND line_start >= ?2 AND line_start <= ?3
             ORDER BY line_start, ordinal",
        )?;
        let parts = stmt.query_map(
            params![file_id, section.line_start as i64, subtree_end],
            |r| r.get::<_, String>(0),
        )?;
        let mut text = String::new();
        let mut truncated = false;
        for part in parts {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&part?);
            if text.chars().count() > max_chars {
                truncated = true;
                break;
            }
        }
        if truncated {
            text = text.chars().take(max_chars).collect();
        }
        Ok(SectionLookup::Found(SectionText {
            section,
            subtree_end: subtree_end as u32,
            text,
            truncated,
        }))
    }

    /// Ranked answer for `query` in the line-oriented shape of `search_doc_lines`: the heading
    /// sections the full-text index ranks first, or, with no section match, the line-substring
    /// scan so a fragment inside a word still finds its line.
    pub fn search_doc_hits(&self, query: &str, limit: usize) -> Result<Vec<super::DocSearchHit>> {
        let sections = self.search_doc_sections(query, limit)?;
        if sections.is_empty() {
            return self.search_doc_lines(query, limit);
        }
        Ok(sections
            .into_iter()
            .map(|h| super::DocSearchHit {
                file_path: h.file_path,
                line_no: h.hit_line,
                page_or_sheet: String::new(),
                section_path: h.heading_path,
                text: h.snippet,
            })
            .collect())
    }

    /// Markdown and Org keep only summary rows in doc_lines. Recover infixes
    /// from the already-stored section bodies without duplicating them on disk.
    pub(super) fn compacted_body_hits(
        &self,
        query: &str,
        pattern: &str,
        limit: usize,
    ) -> Result<Vec<super::DocSearchHit>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT f.path, s.heading_path, s.line_start, s.contiguous, s.text
             FROM files f JOIN doc_sections s ON s.file_id = f.id
             WHERE f.lang IN ('markdown', 'org') AND s.text LIKE ?1 ESCAPE '\\'
             ORDER BY f.path, s.line_start",
        )?;
        let mut rows = stmt.query([pattern])?;
        // Match SQLite LIKE's ASCII case folding; byte offsets stay valid in UTF-8.
        let needle = query.to_ascii_lowercase();
        let mut hits = Vec::new();
        while let Some(row) = rows.next()? {
            let start = row.get::<_, u32>(2)?;
            let contiguous = row.get::<_, bool>(3)?;
            for (offset, line) in row.get_ref(4)?.as_str()?.lines().enumerate() {
                let Some(pos) = line.to_ascii_lowercase().find(&needle) else {
                    continue;
                };
                hits.push(super::DocSearchHit {
                    file_path: row.get(0)?,
                    line_no: if contiguous {
                        start + offset as u32
                    } else {
                        start
                    },
                    page_or_sheet: String::new(),
                    section_path: row.get(1)?,
                    text: snippet_at(line, pos),
                });
                if hits.len() == limit {
                    return Ok(hits);
                }
                // Without precise line offsets the whole section has one location.
                if !contiguous {
                    break;
                }
            }
        }
        Ok(hits)
    }

    /// The own text of a section (its subsections excluded) as stored, cut where the full-text
    /// index cuts it (`sch_docs::tokens::indexed_body`: with its heading path, at
    /// `MAX_INDEX_TEXT_BYTES`), but without the identifier expansion and character bigrams the
    /// index adds; `None` for an id that names no section.
    pub fn doc_section_text(&self, section_id: i64) -> Result<Option<String>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT heading_path, text FROM doc_sections WHERE id = ?1")?;
        let mut rows = stmt.query_map(params![section_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        Ok(rows
            .next()
            .transpose()?
            .map(|(heading_path, text)| indexed_body(&heading_path, &text).to_string()))
    }

    /// Sections that cite `symbol_id`, best evidence first.
    pub fn docs_for_symbol(&self, symbol_id: i64, limit: usize) -> Result<Vec<DocCitation>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT s.id, f.path, s.heading_path, s.line_start, s.line_end,
                    r.confidence, r.provenance, r.line
             FROM doc_refs r
             JOIN doc_sections s ON s.id = r.section_id
             JOIN files f ON f.id = s.file_id
             WHERE r.symbol_id = ?1
             ORDER BY r.confidence DESC, f.path, s.line_start
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![symbol_id, limit as i64], |r| {
            Ok(DocCitation {
                section: DocSectionRef {
                    section_id: r.get(0)?,
                    file_path: r.get(1)?,
                    heading_path: r.get(2)?,
                    line_start: r.get::<_, i64>(3)? as u32,
                    line_end: r.get::<_, i64>(4)? as u32,
                },
                confidence: r.get(5)?,
                provenance: r.get(6)?,
                line: r.get::<_, i64>(7)? as u32,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Symbols a section cites, best evidence first.
    pub fn symbols_for_section(&self, section_id: i64, limit: usize) -> Result<Vec<SectionSymbol>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT y.id, y.name, y.kind, f.path, y.start_line, r.confidence, r.provenance
             FROM doc_refs r
             JOIN symbols y ON y.id = r.symbol_id
             JOIN files f ON f.id = y.file_id
             WHERE r.section_id = ?1
             ORDER BY r.confidence DESC, r.line, y.name
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![section_id, limit as i64], |r| {
            Ok(SectionSymbol {
                symbol_id: r.get(0)?,
                name: r.get(1)?,
                kind: r.get(2)?,
                file_path: r.get(3)?,
                start_line: r.get::<_, i64>(4)? as u32,
                confidence: r.get(5)?,
                provenance: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }
}

/// The rebuild itself, on any connection: the table is dropped and refilled from `doc_sections`
/// in one IMMEDIATE transaction (all or nothing), then stamped. `refill` sees every row and may
/// fail the attempt; a lock held by another process is waited for, up to `rebuild_wait`.
pub(super) fn refill_stale_fts(conn: &rusqlite::Connection, refill: &mut Refill) -> Result<()> {
    if !doc_fts_is_stale(conn)? {
        return Ok(());
    }
    retry_busy_for(rebuild_wait(), || {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        if !doc_fts_is_stale(&tx)? {
            return Ok(());
        }
        let policy = meta_in(&tx, "extraction_policy_version")?.unwrap_or_default();
        refill.measuring();
        let sections: i64 = tx.query_row("SELECT COUNT(*) FROM doc_sections", [], |r| r.get(0))?;
        let weight: i64 = tx.query_row(
            "SELECT COALESCE(SUM(LENGTH(CAST(heading_path AS BLOB)) + LENGTH(CAST(text AS BLOB))), 0)
             FROM doc_sections",
            [],
            |r| r.get(0),
        )?;
        let started = std::time::Instant::now();
        refill.started(
            usize::try_from(sections).unwrap_or(0),
            u64::try_from(weight).unwrap_or(0),
        );
        // At warn level on purpose: the default log filter hides info, and a rebuild that a
        // client's startup timeout kills rolls back, so the start line is the only trace of
        // it. A table that is only being stamped (a new index, no sections) says nothing.
        if sections > 0 {
            tracing::warn!(
                "rebuilding the document index of {sections} sections (one time after an \
                 upgrade; it can take minutes on Chinese, Japanese or Thai text, and a killed \
                 run starts over)"
            );
        }
        tx.execute_batch(&format!(
            "DROP TABLE fts_doc_sections;
             CREATE VIRTUAL TABLE fts_doc_sections USING fts5(content, tokenize=\"{FTS_TOKENIZER}\");"
        ))?;
        {
            let mut read = tx.prepare("SELECT id, heading_path, text FROM doc_sections")?;
            let mut write =
                tx.prepare("INSERT INTO fts_doc_sections(rowid, content) VALUES (?1, ?2)")?;
            let mut rows = read.query([])?;
            let mut done = 0usize;
            let mut done_weight = 0u64;
            while let Some(r) = rows.next()? {
                #[cfg(test)]
                rebuild_hook::on_row(done)?;
                refill.row(done, done_weight)?;
                done += 1;
                let (id, heading, text): (i64, String, String) = (r.get(0)?, r.get(1)?, r.get(2)?);
                done_weight += (heading.len() + text.len()) as u64;
                write.execute(params![id, index_text(&heading, &text)])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO sch_meta(key, value) VALUES (?1, ?2)",
            params![DOC_FTS_FORMAT_KEY, format!("{}:{policy}", doc_fts_format())],
        )?;
        tx.commit()?;
        if sections > 0 {
            tracing::warn!(
                "document index rebuilt: {sections} sections in {:.1} s",
                started.elapsed().as_secs_f64()
            );
            refill.finished(usize::try_from(sections).unwrap_or(0), started.elapsed());
        }
        Ok(())
    })
    .map_err(|e| {
        if e.downcast_ref::<rusqlite::Error>().is_some_and(is_busy_error) {
            e.context("waiting for another process to rebuild the document index")
        } else {
            e
        }
    })
}

/// How the FTS table of a connection's index stands against the current format.
pub(super) enum FtsFormat {
    NoTable,
    /// Declared with another tokenizer, or stamped by another format: its rows have other tokens.
    Outdated,
    Current {
        stamped_policy: String,
    },
}

pub(super) fn fts_format(conn: &rusqlite::Connection) -> rusqlite::Result<FtsFormat> {
    let declared: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'fts_doc_sections'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(declared) = declared else {
        return Ok(FtsFormat::NoTable);
    };
    if !declared.contains(FTS_TOKENIZER) {
        return Ok(FtsFormat::Outdated);
    }
    let Some(stamp) = meta_in(conn, DOC_FTS_FORMAT_KEY)? else {
        return Ok(FtsFormat::Outdated);
    };
    // A table filled under another format has other tokens in it, whatever policy wrote its
    // rows since; the policy rules in `doc_fts_is_stale` only vouch for rows of this format.
    Ok(
        match stamp
            .strip_prefix(doc_fts_format())
            .and_then(|rest| rest.strip_prefix(':'))
        {
            Some(policy) => FtsFormat::Current {
                stamped_policy: policy.to_string(),
            },
            None => FtsFormat::Outdated,
        },
    )
}

/// Whether the FTS table must be rebuilt: it is declared with another tokenizer, or its rows
/// may have been written by another format. Rows are in the current format when the stamp names
/// the current `doc_fts_format` (any other stamp rebuilds, under every policy) and the
/// extraction policy is one this format writes (`12:*` and later, or a blank
/// policy while a conversion toward one runs); under an older policy they were last known good
/// only if the stamp names that very policy, which is how a table rebuilt under `11:*` is not
/// rebuilt again before the next sync converts it.
pub(super) fn doc_fts_is_stale(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
    let stamped_policy = match fts_format(conn)? {
        FtsFormat::NoTable => return Ok(false),
        FtsFormat::Outdated => return Ok(true),
        FtsFormat::Current { stamped_policy } => stamped_policy,
    };
    let policy_meta = meta_in(conn, "extraction_policy_version")?;
    let policy = policy_meta.clone().unwrap_or_default();
    let target = meta_in(conn, "conversion_target_policy")?.unwrap_or_default();
    let writes_current_format = |p: &str| {
        p.split(':')
            .next()
            .and_then(|n| n.parse::<u32>().ok())
            .is_some_and(|n| n >= FTS_FORMAT_MIN_POLICY)
    };
    // A blank policy that is recorded, with a target that is not ours, is an older binary in
    // the middle of a conversion: it may write rows at any moment, so nothing it leaves can
    // be vouched for by a stamp, and the table is rebuilt on every open until it finishes.
    let older_binary_converting =
        policy_meta.as_deref() == Some("") && !writes_current_format(&target);
    let trusted = writes_current_format(&policy)
        || (policy.is_empty() && writes_current_format(&target))
        || (!older_binary_converting && stamped_policy == policy);
    Ok(!trusted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_test_support::{doc_item, put_doc};

    const GUIDE: &str = "intro\n# Setup\ninstall the getUserName helper\n## Config\nset `read_file_sync` options\n# 검색\n검색을 설명한다\n";

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    #[test]
    fn identifier_words_and_korean_stems_find_the_section_with_a_file_line() {
        let mut s = store();
        put_doc(&mut s, "docs/guide.md", GUIDE);
        let by_words = s.search_doc_sections("user name", 5).unwrap();
        assert_eq!(by_words[0].heading_path, "Setup");
        assert_eq!(
            (by_words[0].file_path.as_str(), by_words[0].hit_line),
            ("docs/guide.md", 3)
        );
        assert!(by_words[0].snippet.contains("getUserName"));
        let by_file = s.search_doc_sections("read file sync", 5).unwrap();
        assert_eq!(by_file[0].heading_path, "Setup > Config");
        assert_eq!(by_file[0].hit_line, 5);
        let korean = s.search_doc_sections("검색 설명한다", 5).unwrap();
        assert_eq!(korean[0].heading_path, "검색");
        assert_eq!(korean[0].hit_line, 7);
    }

    #[test]
    fn ranked_hits_find_identifier_words_and_fall_back_to_a_fragment_inside_a_word() {
        let mut s = store();
        put_doc(&mut s, "docs/guide.md", GUIDE);
        // The line scan cannot match "user name" against the text "getUserName".
        let by_words = s.search_doc_hits("user name", 5).unwrap();
        assert_eq!(by_words.len(), 1);
        assert_eq!(
            (by_words[0].file_path.as_str(), by_words[0].line_no),
            ("docs/guide.md", 3)
        );
        assert_eq!(by_words[0].section_path, "Setup");
        assert!(by_words[0].text.contains("getUserName"));
        // A fragment inside a word has no section match, so the line scan answers.
        let fragment = s.search_doc_hits("ead_file_sy", 5).unwrap();
        assert_eq!(fragment.len(), 1);
        assert_eq!(fragment[0].line_no, 5);
        assert!(s.search_doc_hits("zzzabsent", 5).unwrap().is_empty());
    }

    #[test]
    fn a_query_with_no_term_or_no_match_returns_nothing() {
        let mut s = store();
        put_doc(&mut s, "a.md", "# T\nbody\n");
        assert!(s.search_doc_sections("?! \"*", 5).unwrap().is_empty());
        assert!(s.search_doc_sections("zzzabsent", 5).unwrap().is_empty());
    }

    #[test]
    fn a_sections_text_is_cut_where_the_index_cuts_it_on_a_character_boundary() {
        use sch_docs::tokens::MAX_INDEX_TEXT_BYTES;
        let mut s = store();
        let heading = "H".repeat(50);
        put_doc(&mut s, "d.md", &format!("# {heading}\nbody\n"));
        let long = "한".repeat(MAX_INDEX_TEXT_BYTES / 3 + 10);
        s.conn
            .execute("UPDATE doc_sections SET text = ?1 WHERE level = 1", [&long])
            .unwrap();
        let id: i64 = s
            .conn
            .query_row("SELECT id FROM doc_sections WHERE level = 1", [], |r| {
                r.get(0)
            })
            .unwrap();
        let text = s.doc_section_text(id).unwrap().unwrap();
        let room = MAX_INDEX_TEXT_BYTES - heading.len() - 1;
        assert_eq!(
            text.len(),
            room - room % 3,
            "whole characters up to the shared bound"
        );
        assert!(long.starts_with(&text));
    }

    #[test]
    fn a_sections_own_text_is_read_whole_and_a_missing_id_is_none() {
        let mut s = store();
        let body = "한국어 🎨 e\u{301}tude. ".repeat(3_000);
        put_doc(
            &mut s,
            "d.md",
            &format!("# Top\n{body}\n## Sub\nchild text\n"),
        );
        let id: i64 = s
            .conn
            .query_row("SELECT id FROM doc_sections WHERE title = 'Top'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let text = s.doc_section_text(id).unwrap().unwrap();
        assert!(text.contains(body.trim_end()), "the whole own text");
        assert!(
            !text.contains("child text"),
            "the subsection is not part of it"
        );
        assert_eq!(s.doc_section_text(id + 1000).unwrap(), None);
    }

    #[test]
    fn bm25_ranks_the_section_that_mentions_the_term_more_ahead() {
        let mut s = store();
        put_doc(
            &mut s,
            "a.md",
            "# One\nindexer\n# Two\nindexer indexer indexer indexer\n",
        );
        let hits = s.search_doc_sections("indexer", 5).unwrap();
        assert_eq!(hits[0].title, "Two");
    }

    #[test]
    fn re_extraction_replaces_sections_and_leaves_no_fts_rows_behind() {
        let mut s = store();
        put_doc(&mut s, "a.md", "# Old\nalphaword\n# Second\nx\n");
        assert_eq!(
            (
                s.doc_section_count().unwrap(),
                s.doc_fts_row_count().unwrap()
            ),
            (2, 2)
        );
        s.commit_file_batch(&[], &[doc_item("a.md", "# New\nbetaword\n")], "")
            .unwrap();
        assert_eq!(
            (
                s.doc_section_count().unwrap(),
                s.doc_fts_row_count().unwrap()
            ),
            (1, 1)
        );
        assert!(s.search_doc_sections("alphaword", 5).unwrap().is_empty());
        assert_eq!(s.search_doc_sections("betaword", 5).unwrap().len(), 1);
    }

    #[test]
    fn deleting_the_file_cascades_to_sections_fts_mentions_and_links() {
        let mut s = store();
        put_doc(&mut s, "a.md", "# T\ncall `Widget` see [b](b.md)\n");
        s.prune_missing_files(&std::collections::HashSet::new())
            .unwrap();
        for table in [
            "doc_sections",
            "fts_doc_sections",
            "doc_mentions",
            "doc_links",
        ] {
            let n: i64 = s
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(n, 0, "{table}");
        }
    }

    #[test]
    fn migration_is_idempotent_and_leaves_user_version_alone() {
        let s = store();
        let before: i64 = s
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        s.migrate_doc_sections().unwrap();
        s.migrate().unwrap();
        let after: i64 = s
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn line_fallback_does_not_let_one_noncontiguous_section_exhaust_the_page() {
        // allium:LineFallbackParity, allium:LinePageFreshness
        let mut s = store();
        let mut doc = doc_item(
            "a.md",
            "# First\nprefragment\nprefragment\n# Second\nprefragment\n",
        );
        doc.lines.truncate(1);
        doc.sections[0].contiguous = false;
        s.commit_file_batch(&[], &[doc], "").unwrap();
        let hits = s.search_doc_lines("fragment", 2).unwrap();
        let lines = hits.iter().map(|h| h.line_no).collect::<Vec<_>>();
        assert_eq!(lines, [1, 5]);
    }

    #[test]
    fn line_fallback_preserves_page_ids_for_existing_rows_on_different_sheets() {
        let mut s = store();
        let mut book = doc_item("data.xlsx", "firstmatch\nsecondmatch\n");
        book.lang = "xlsx".into();
        book.sections.clear();
        for (i, line) in book.lines.iter_mut().enumerate() {
            line.line_no = 1;
            line.page_or_sheet = format!("sheet-{i}");
        }
        let mut compact = doc_item("a.md", "# Top\nthirdmatch\n");
        compact.lines.truncate(1);
        s.commit_file_batch(&[], &[book, compact], "").unwrap();
        let rows = s.search_doc_lines("match", 5).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1].page_or_sheet, "sheet-0");
        assert_eq!(rows[2].page_or_sheet, "sheet-1");
    }

    #[test]
    fn line_fallback_merges_compacted_and_kept_lines_before_limiting() {
        let mut s = store();
        let text = "# Guide\nprefragmentedword\n";
        let mut compact = doc_item("a.md", text);
        compact.lines.truncate(1);
        s.commit_file_batch(&[], &[doc_item("z.md", text), compact], "")
            .unwrap();
        let first = s.search_doc_hits("fragment", 1).unwrap();
        assert_eq!(first[0].file_path, "a.md");
        let both = s.search_doc_hits("fragment", 5).unwrap();
        let rows: Vec<_> = both
            .iter()
            .map(|h| (h.file_path.as_str(), h.line_no))
            .collect();
        assert_eq!(rows, [("a.md", 2), ("z.md", 2)]);
    }

    #[test]
    fn literal_hit_line_beats_split_tokens_only_on_equal_coverage() {
        // allium:LiteralHitLine
        let mut s = store();
        put_doc(
            &mut s,
            "a.md",
            "# Guide\nrefund payment\nNotes\nREFUND_PAYMENT\nrefund_payment\n",
        );
        let hits = s.search_doc_sections("refund_payment", 5).unwrap();
        assert_eq!(hits[0].hit_line, 4);
        assert_eq!(hits[0].snippet, "REFUND_PAYMENT");
        assert_eq!(
            s.search_doc_sections("refund payment", 5).unwrap()[0].hit_line,
            2
        );
    }

    #[test]
    fn short_snippets_keep_the_entire_line_even_when_the_term_is_near_the_end() {
        let mut s = store();
        let body = format!("{} needle", "문".repeat(110));
        put_doc(&mut s, "a.md", &format!("# Example\n{body}\n"));
        assert_eq!(s.search_doc_sections("needle", 2).unwrap()[0].snippet, body);
    }

    #[test]
    fn line_fallback_recovers_a_literal_inside_compacted_body_lines() {
        let mut s = store();
        let body = format!("# Guide\n{}preFragmentedword\n50%_done\n", "문".repeat(400));
        let mut docs = [doc_item("b.md", &body), doc_item("a.md", &body)];
        for d in &mut docs {
            d.lines.truncate(1);
        }
        s.commit_file_batch(&[], &docs, "").unwrap();
        let hits = s.search_doc_hits("fragment", 1).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].file_path, "a.md");
        assert_eq!(hits[0].line_no, 2);
        assert!(hits[0].text.contains("Fragment"));
        assert!(hits[0].text.chars().count() <= SNIPPET_CHARS);
        let body_hit = s.search_doc_hits("ragmentedw", 1).unwrap();
        assert_eq!(body_hit[0].line_no, 2);
        assert!(body_hit[0].text.contains("Fragment"));
        let special = s.search_doc_lines("%_", 10).unwrap();
        assert_eq!(special.len(), 2);
        assert_eq!(special[0].line_no, 3);
        assert!(s.search_doc_lines("5%_", 10).unwrap().is_empty());
    }

    #[test]
    fn line_page_is_bounded_and_keeps_probe_and_display_limits_distinct() {
        // allium:LinePageFreshness
        let mut s = store();
        put_doc(
            &mut s,
            "a.md",
            "# Guide\nprefragment\nprefragment\nprefragment\n",
        );
        let (first, total) = s.search_doc_line_page("fragment", 1, 2).unwrap();
        assert_eq!((first.len(), total), (1, 2));
        assert_eq!(s.line_cache.borrow().page.as_ref().unwrap().hits.len(), 1);
        let (next, total) = s.search_doc_line_page("fragment", 1, 5).unwrap();
        assert_eq!((next[0].line_no, total), (2, 3));
        let (all, total) = s.search_doc_line_page("fragment", 3, 5).unwrap();
        assert_eq!((all.len(), total), (3, 3));
        assert!(s.search_doc_line_page("fragment", 5, 1).is_err());
        assert!(s.search_doc_line_page("fragment", 1, usize::MAX).is_err());
        let big = format!("{}fragment", "x".repeat(40000));
        put_doc(&mut s, "a.md", &big);
        let (page, _) = s.search_doc_line_page("fragment", 1, 5).unwrap();
        assert!(page[0].text.len() > 32768);
        assert!(s.line_cache.borrow().page.is_none());
    }

    #[test]
    fn line_page_respects_old_read_snapshots_and_local_and_peer_edits() {
        // allium:LinePageFreshness
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let mut s = Store::open(&db).unwrap();
        let mut other = Store::open(&db).unwrap();
        put_doc(&mut s, "a.md", "# Origin\nprefragment\n");
        let read = |store: &Store| store.search_doc_line_page("fragment", 1, 10);
        s.with_read_snapshot(|snapshot| {
            assert_eq!(read(snapshot)?.0[0].line_no, 2);
            put_doc(&mut other, "a.md", "# Peer\nnext\nprefragment\n");
            assert_eq!(read(snapshot)?.0[0].line_no, 2);
            Ok(())
        })
        .unwrap();
        assert_eq!(s.with_read_snapshot(read).unwrap().0.0[0].line_no, 3);
        put_doc(&mut s, "a.md", "# Local\nno match\n");
        assert_eq!(read(&s).unwrap().1, 0);
    }

    #[test]
    fn line_misses_are_bounded_and_invalidated_across_read_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let mut writer = Store::open(&db).unwrap();
        let reader = Store::open_readonly(&db).unwrap();
        for i in 0..24 {
            let (hits, _) = reader
                .with_read_snapshot(|s| s.search_doc_lines(&format!("term{i}"), 5))
                .unwrap();
            assert!(hits.is_empty());
        }
        let (hits, _) = reader
            .with_read_snapshot(|s| s.search_doc_lines("term23", 5))
            .unwrap();
        assert!(hits.is_empty());
        assert_eq!(reader.line_cache.borrow().misses.len(), 16);
        assert!(
            reader
                .search_doc_lines(&"x".repeat(300), 1)
                .unwrap()
                .is_empty()
        );
        assert_eq!(reader.line_cache.borrow().misses.back().unwrap(), "term23");
        put_doc(&mut writer, "a.md", "# Test\nterm23\n");
        let (hits, _) = reader
            .with_read_snapshot(|s| s.search_doc_lines("term23", 5))
            .unwrap();
        assert_eq!(hits[0].line_no, 2);
        assert!(reader.line_cache.borrow().misses.is_empty());
    }

    #[test]
    fn line_fallback_rechecks_misses_after_local_and_external_writes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("index.db");
        let mut s = Store::open(&db).unwrap();
        let mut other = Store::open(&db).unwrap();
        for (key, path) in [("alpha", "a.md"), ("beta", "b.md")] {
            for _ in 0..2 {
                assert!(s.search_doc_lines(key, 5).unwrap().is_empty());
            }
            let mut item = doc_item(path, &format!("# Title\nprefix{key}suffix\n"));
            item.lines.truncate(1);
            let writer = if key == "alpha" { &mut s } else { &mut other };
            writer.commit_file_batch(&[], &[item], "").unwrap();
            assert!(s.search_doc_lines(key, 0).unwrap().is_empty());
            assert_eq!(s.search_doc_lines(key, 1).unwrap()[0].file_path, path);
        }
        put_doc(&mut other, "b.md", "# Changed\n");
        assert!(s.search_doc_lines("beta", 1).unwrap().is_empty());
    }

    #[test]
    fn section_case_parity_uses_unicode_for_titles_paths_and_ties() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/a.md",
            "# École\nA\n## Übersicht\nB\n# Пример\nC\n# Kelvin\nD\n",
        );
        put_doc(
            &mut s,
            "docs/b.md",
            "# ÉCOLE\nE\n# École guide\nF\n# 50%_done\nG\n",
        );
        for key in ["École", "école", "ÉCOLE"] {
            let found = s.find_doc_section(key).unwrap().unwrap();
            assert_eq!(found.len(), 2, "{key}");
            assert_eq!(found[0].file_path, "docs/a.md");
            assert_eq!(found[1].file_path, "docs/b.md");
        }
        for (key, expected) in [
            ("b.md::école", "ÉCOLE"),
            ("école > über", "École > Übersicht"),
            ("SICHT", "École > Übersicht"),
            ("ПРИМЕР", "Пример"),
            ("kelvin", "Kelvin"),
            ("%_", "50%_done"),
        ] {
            let found = s.find_doc_section(key).unwrap().unwrap();
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].heading_path, expected, "{key}");
        }
        assert!(s.find_doc_section("50_done").unwrap().is_none());
    }

    #[test]
    fn get_section_returns_the_subtree_capped_and_refuses_ties() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/a.md",
            "# Top\ntop body\n## Sub\nsub body\n# Other\nother body\n",
        );
        put_doc(&mut s, "docs/b.md", "# Other\nsecond other\n");
        let SectionLookup::Found(top) = s.get_doc_section("Top", 2000).unwrap() else {
            panic!("not found")
        };
        assert_eq!(top.text, "# Top\ntop body\n## Sub\nsub body");
        assert_eq!((top.section.line_start, top.subtree_end), (1, 4));
        assert!(!top.truncated);
        let SectionLookup::Found(cut) = s.get_doc_section("Top > Sub", 6).unwrap() else {
            panic!("not found")
        };
        assert_eq!(cut.text, "## Sub");
        assert!(cut.truncated);
        assert!(
            matches!(s.get_doc_section("Other", 100).unwrap(), SectionLookup::Ambiguous(v) if v.len() == 2)
        );
        let SectionLookup::Found(scoped) = s.get_doc_section("docs/b.md::Other", 100).unwrap()
        else {
            panic!("not found")
        };
        assert_eq!(scoped.text, "# Other\nsecond other");
        let id = top.section.section_id.to_string();
        assert!(matches!(
            s.get_doc_section(&id, 100).unwrap(),
            SectionLookup::Found(_)
        ));
        assert!(matches!(
            s.get_doc_section("nope", 100).unwrap(),
            SectionLookup::NotFound
        ));
    }

    #[test]
    fn a_citation_displays_as_a_file_line_with_stale_reasons() {
        let c = DocCitation {
            section: DocSectionRef {
                section_id: 1,
                file_path: "d.md".into(),
                heading_path: "A > B".into(),
                line_start: 3,
                line_end: 5,
            },
            confidence: 1.0,
            provenance: "EXTRACTED".into(),
            line: 4,
        };
        assert_eq!(c.display(&[]), "d.md:4 (A > B)");
        assert_eq!(
            c.display(&["cites X".into(), "w.rs changed".into()]),
            "d.md:4 (A > B) (stale: cites X; w.rs changed)"
        );
    }

    #[test]
    fn the_exact_title_outranks_a_longer_title_that_merely_contains_it() {
        let mut s = store();
        put_doc(&mut s, "a.md", "# Setup guide\nx\n# Setup\ny\n");
        let SectionLookup::Found(f) = s.get_doc_section("setup", 100).unwrap() else {
            panic!("not found")
        };
        assert_eq!(f.section.heading_path, "Setup");
    }

    const MULTILINGUAL: &str = "# 世界\n东京是日本的首都。\n# 日本語\n日本の首都は東京です。\n# 한국\n서울은 대한민국의 수도입니다\n# ไทย\nกรุงเทพมหานครเป็นเมืองหลวงของประเทศไทย\n# Русский\nМоско\u{301}вский университет\n# Decoy\nмоско вский\n# Code\n调用getUserName获取用户\n";

    fn headings(s: &Store, query: &str) -> Vec<String> {
        let mut h: Vec<String> = s
            .search_doc_sections(query, 10)
            .unwrap()
            .into_iter()
            .map(|x| x.heading_path)
            .collect();
        h.sort();
        h
    }

    #[test]
    fn han_and_kana_words_are_found_inside_running_text() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        assert_eq!(headings(&s, "东京"), ["世界"]);
        assert_eq!(headings(&s, "東京"), ["日本語"]);
        assert_eq!(headings(&s, "首都"), ["世界", "日本語"]);
        assert_eq!(headings(&s, "日本"), ["世界", "日本語"]);
        assert_eq!(headings(&s, "テキスト"), Vec::<String>::new());
    }

    #[test]
    fn a_korean_stem_finds_the_inflected_word() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        assert_eq!(headings(&s, "수도"), ["한국"]);
    }

    #[test]
    fn thai_words_with_combining_marks_stay_whole_and_are_found() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        assert_eq!(headings(&s, "เมืองหลวง"), ["ไทย"]);
        assert_eq!(headings(&s, "ประเทศไทย"), ["ไทย"]);
    }

    #[test]
    fn a_stress_marked_russian_query_is_not_split_at_the_mark() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        // The decoy holds the fragments "моско" and "вский" but not the marked word.
        assert_eq!(headings(&s, "Моско\u{301}вский"), ["Русский"]);
    }

    #[test]
    fn identifiers_beside_cjk_text_are_still_found() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        assert_eq!(headings(&s, "getUserName"), ["Code"]);
        assert_eq!(headings(&s, "获取"), ["Code"]);
        assert_eq!(headings(&s, "用户"), ["Code"]);
    }

    #[test]
    fn identifier_lookups_keep_working_for_camel_and_snake_case() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/ids.md",
            "# A\ncall getUserName here\n# B\nthe user_name field\n",
        );
        assert_eq!(headings(&s, "getUserName"), ["A", "B"]);
        assert_eq!(headings(&s, "user_name"), ["A", "B"]);
    }

    /// The FTS table as a binary without the bigram/marks change leaves it.
    fn downgrade_fts(s: &Store) {
        s.conn
            .execute_batch(
                "DROP TABLE fts_doc_sections;
                 CREATE VIRTUAL TABLE fts_doc_sections USING fts5(content, tokenize='unicode61');
                 INSERT INTO fts_doc_sections(rowid, content)
                     SELECT id, heading_path || char(10) || text FROM doc_sections;",
            )
            .unwrap();
    }

    fn fts_declaration(s: &Store) -> String {
        s.conn
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'fts_doc_sections'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    #[test]
    fn an_old_tokenizer_table_is_dropped_and_rebuilt_from_the_sections_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            downgrade_fts(&s);
            assert!(!fts_declaration(&s).contains(FTS_TOKENIZER));
            assert!(headings(&s, "首都").is_empty());
        }
        let s = Store::open(&db).unwrap();
        assert!(fts_declaration(&s).contains(FTS_TOKENIZER));
        assert_eq!(
            s.doc_fts_row_count().unwrap(),
            s.doc_section_count().unwrap()
        );
        assert_eq!(headings(&s, "首都"), ["世界", "日本語"]);
        assert_eq!(headings(&s, "เมืองหลวง"), ["ไทย"]);
        assert_eq!(headings(&s, "Моско\u{301}вский"), ["Русский"]);
    }

    #[test]
    fn opening_an_up_to_date_index_does_not_rebuild_the_table() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            // A row only a rebuild would remove: it has no section.
            s.conn
                .execute(
                    "INSERT INTO fts_doc_sections(rowid, content) VALUES (999999, 'sentinel')",
                    [],
                )
                .unwrap();
        }
        let s = Store::open(&db).unwrap();
        assert_eq!(
            s.doc_fts_row_count().unwrap(),
            s.doc_section_count().unwrap() + 1
        );
    }

    fn meta_of(s: &Store, key: &str) -> Option<String> {
        s.conn
            .query_row("SELECT value FROM sch_meta WHERE key = ?1", [key], |r| {
                r.get(0)
            })
            .optional()
            .unwrap()
    }

    #[test]
    fn an_index_stamped_by_an_older_format_is_rebuilt_even_under_a_current_policy() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            s.set_meta("extraction_policy_version", "12:compact")
                .unwrap();
        }
        let current = format!("{}:12:compact", doc_fts_format());
        for old in [
            "2:12:compact",
            "3-icu2.4.0-00000000:12:compact",
            "3-icu2.3.0-00000000:12:compact",
            "12:compact",
        ] {
            {
                let s = Store::open(&db).unwrap();
                assert!(
                    meta_of(&s, DOC_FTS_FORMAT_KEY)
                        .unwrap()
                        .starts_with(&format!("{}:", doc_fts_format())),
                    "an index of the current format keeps its stamp"
                );
                sentinel(&s);
                s.set_meta(DOC_FTS_FORMAT_KEY, old).unwrap();
            }
            let s = Store::open(&db).unwrap();
            assert_eq!(rows(&s), s.doc_section_count().unwrap(), "stamp {old:?}");
            assert_eq!(
                meta_of(&s, DOC_FTS_FORMAT_KEY).as_deref(),
                Some(current.as_str())
            );
        }
    }

    #[test]
    fn a_devanagari_word_is_one_token_so_its_adjacent_fragments_do_not_match() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/hi.md",
            "# Word\nनमस्ते दुनिया\n# Fragments\nनमस त दुनिया\n",
        );
        assert_eq!(headings(&s, "नमस्ते"), ["Word"]);
    }

    const GLUED: &str = "# Hangul\n`getUserName`을 호출한다\n# Call\n`Store::open`을 호출하면 열린다\n# Han\n调用getUserName获取用户\n# Plain\nnothing here\n";

    #[test]
    fn an_identifier_written_against_cjk_text_is_found_by_its_words_and_whole() {
        let mut s = store();
        put_doc(&mut s, "docs/glued.md", GLUED);
        assert_eq!(headings(&s, "user name"), ["Han", "Hangul"]);
        assert_eq!(headings(&s, "store open"), ["Call"]);
        assert_eq!(headings(&s, "getUserName"), ["Han", "Hangul"]);
        assert_eq!(headings(&s, "获取"), ["Han"]);
        assert_eq!(headings(&s, "호출"), ["Call", "Hangul"]);
    }

    #[test]
    fn a_lone_cjk_character_finds_the_words_that_start_with_it() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        assert_eq!(headings(&s, "东"), ["世界"]);
    }

    #[test]
    fn decomposed_kana_is_found_by_the_same_decomposed_query() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/nfd.md",
            "# NFD\nこ\u{3099}みのひ\n# Other\nことのは\n",
        );
        assert_eq!(headings(&s, "こ\u{3099}み"), ["NFD"]);
    }

    fn sentinel(s: &Store) {
        s.conn
            .execute(
                "INSERT INTO fts_doc_sections(rowid, content) VALUES (999999, 'sentinel')",
                [],
            )
            .unwrap();
    }

    fn rows(s: &Store) -> i64 {
        s.doc_fts_row_count().unwrap()
    }

    #[test]
    fn a_failure_inside_the_refill_leaves_the_old_table_intact_and_the_next_open_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        let sections = {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            downgrade_fts(&s);
            s.doc_section_count().unwrap()
        };
        assert!(sections > 3);
        rebuild_hook::set(3, rebuild_hook::Action::Fail);
        assert!(Store::open(&db).is_err());
        let raw = rusqlite::Connection::open(&db).unwrap();
        let declared: String = raw
            .query_row(
                "SELECT sql FROM sqlite_master WHERE name = 'fts_doc_sections'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!declared.contains(FTS_TOKENIZER), "{declared}");
        let old_rows: i64 = raw
            .query_row("SELECT COUNT(*) FROM fts_doc_sections", [], |r| r.get(0))
            .unwrap();
        assert_eq!(old_rows, sections, "the old table still holds every row");
        drop(raw);
        let s = Store::open(&db).unwrap();
        assert!(fts_declaration(&s).contains(FTS_TOKENIZER));
        assert_eq!(rows(&s), sections);
        assert_eq!(headings(&s, "首都"), ["世界", "日本語"]);
    }

    #[test]
    fn a_second_open_waits_for_a_slow_rebuild_instead_of_failing_with_database_is_locked() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            downgrade_fts(&s);
        }
        let first = {
            let db = db.clone();
            std::thread::spawn(move || {
                // Holds the write lock for longer than the 5 s a migration step used to wait.
                rebuild_hook::set(
                    1,
                    rebuild_hook::Action::Sleep(std::time::Duration::from_secs(7)),
                );
                Store::open(&db).map(|_| ())
            })
        };
        std::thread::sleep(std::time::Duration::from_millis(1500));
        let second = Store::open(&db).expect("the second opener waits for the rebuild");
        first.join().unwrap().unwrap();
        assert!(fts_declaration(&second).contains(FTS_TOKENIZER));
        assert_eq!(headings(&second, "首都"), ["世界", "日本語"]);
    }

    /// What a binary before 0.6.0 does to an upgraded index: converts it under its own policy
    /// (blank while it runs, `11:compact` at the end) and writes section text into the table as it
    /// is, without bigrams, leaving the new tokenizer declaration alone.
    fn old_binary_converts(s: &Store) {
        s.set_meta("extraction_policy_version", "").unwrap();
        s.conn
            .execute_batch(
                "DELETE FROM fts_doc_sections;
                 INSERT INTO fts_doc_sections(rowid, content)
                     SELECT id, heading_path || char(10) || text FROM doc_sections;",
            )
            .unwrap();
        s.set_meta("extraction_policy_version", "11:compact")
            .unwrap();
    }

    #[test]
    fn an_index_an_older_binary_converted_back_is_rebuilt_on_the_next_open() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            s.set_meta("extraction_policy_version", "12:compact")
                .unwrap();
        }
        drop(Store::open(&db).unwrap());
        {
            let s = Store::open(&db).unwrap();
            assert_eq!(headings(&s, "首都"), ["世界", "日本語"]);
            old_binary_converts(&s);
            assert!(
                headings(&s, "首都").is_empty(),
                "the old rows are not bigrammed"
            );
        }
        let s = Store::open(&db).unwrap();
        assert_eq!(headings(&s, "首都"), ["世界", "日本語"]);
        // Still the old policy, nothing converted yet: opening again does not rebuild again.
        sentinel(&s);
        let n = rows(&s);
        drop(s);
        let s = Store::open(&db).unwrap();
        assert_eq!(rows(&s), n);
    }

    #[test]
    fn a_conversion_by_this_binary_never_triggers_a_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            s.set_meta("extraction_policy_version", "12:compact")
                .unwrap();
        }
        drop(Store::open(&db).unwrap());
        let s = Store::open(&db).unwrap();
        sentinel(&s);
        let n = rows(&s);
        for (policy, target) in [("12:compact", ""), ("", "12:compact"), ("", "13:compact")] {
            s.set_meta("extraction_policy_version", policy).unwrap();
            s.set_meta("conversion_target_policy", target).unwrap();
            drop(s_reopen(&db));
            assert_eq!(rows(&s), n, "policy {policy:?} target {target:?}");
        }
    }

    fn s_reopen(db: &std::path::Path) -> Store {
        Store::open(db).unwrap()
    }

    #[test]
    fn very_long_chinese_and_thai_queries_return_without_error_in_bounded_time() {
        let mut s = store();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        let han: String = (0..1000u32)
            .map(|i| char::from_u32(0x4E00 + i * 7 % 3000).unwrap())
            .collect();
        let thai: String = (0..1000u32)
            .map(|i| char::from_u32(0x0E01 + i * 13 % 58).unwrap())
            .collect();
        for query in [
            han.clone(),
            thai,
            format!("东京是日本的首都 {han}"),
            "东京是日本的首都".repeat(200),
        ] {
            let started = std::time::Instant::now();
            s.search_doc_sections(&query, 10).unwrap();
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
        }
        // The cap keeps the first terms, so a long query that starts with a real word still finds it.
        assert_eq!(headings(&s, &format!("东京 {han}")), ["世界"]);
    }

    #[test]
    fn identifiers_beside_cjk_and_typographic_punctuation_are_found_by_their_words() {
        let mut s = store();
        put_doc(
            &mut s,
            "docs/punct.md",
            "# Han\n调用`getUserName`，返回用户名。\n# Kana\n「getUserName」を呼ぶ\n# Comma\ngetUserName、\n# Quotes\n“getUserName”\n# Dash\ngetUserName—returns\n# Plain\nnothing here\n",
        );
        assert_eq!(
            headings(&s, "user name"),
            ["Comma", "Dash", "Han", "Kana", "Quotes"]
        );
    }

    #[test]
    fn an_older_binarys_interrupted_conversion_is_rebuilt_on_every_open_until_it_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            s.set_meta("extraction_policy_version", "12:compact")
                .unwrap();
        }
        drop(Store::open(&db).unwrap());
        // The older binary blanks the policy, names its own as the target and rewrites rows
        // unbigrammed; it is killed part-way, resumes later and is killed again.
        for _ in 0..2 {
            let s = Store::open(&db).unwrap();
            s.set_meta("extraction_policy_version", "").unwrap();
            s.set_meta("conversion_target_policy", "11:compact")
                .unwrap();
            s.conn
                .execute_batch(
                    "DELETE FROM fts_doc_sections;
                     INSERT INTO fts_doc_sections(rowid, content)
                         SELECT id, heading_path || char(10) || text FROM doc_sections;",
                )
                .unwrap();
            assert!(
                headings(&s, "首都").is_empty(),
                "the old rows are not bigrammed"
            );
            drop(s);
            let s = Store::open(&db).unwrap();
            assert_eq!(headings(&s, "首都"), ["世界", "日本語"]);
        }
    }

    #[test]
    fn waiting_too_long_for_another_processs_rebuild_says_what_was_awaited() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("idx.db");
        {
            let mut s = Store::open(&db).unwrap();
            put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
            downgrade_fts(&s);
        }
        let holder = rusqlite::Connection::open(&db).unwrap();
        holder.execute_batch("BEGIN IMMEDIATE").unwrap();
        rebuild_hook::set_wait(std::time::Duration::from_millis(700));
        let err = Store::open(&db)
            .err()
            .expect("the lock is held, the open must give up");
        let text = format!("{err:#}");
        assert!(
            text.contains("waiting for another process to rebuild the document index"),
            "{text}"
        );
        assert!(text.contains("locked"), "{text}");
    }
}
