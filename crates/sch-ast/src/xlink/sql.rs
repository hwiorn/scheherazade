//! `CREATE TABLE` statements of `.sql` files as `table` symbols.
//!
//! Reference: Auryn's ORM seam joins model classes to `Table` nodes its SQL ingestor reads from
//! a live database (`packages/sql/.../ingestor.py` `_extract_table` L170-224, via the SQLAlchemy
//! inspector); the indexer cannot see a database, so the DDL text is the table source here.
//! Comments, string literals and dollar-quoted bodies are masked first, so a statement that is
//! commented out or quoted inside a function body defines nothing.

use super::mask::{SQL, mask};
use super::{definition_symbol, line_at};
use regex::Regex;
use sch_core::SymbolRecord;
use sch_core::xlink::TABLE_KIND;
use std::sync::LazyLock;

const IDENT: &str = r#"(?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[A-Za-z_][\w$]*)"#;

static CREATE_TABLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?i)\bcreate\s+(?:or\s+replace\s+)?(?:(?:global\s+|local\s+)?(?:temporary\s+|temp\s+)|unlogged\s+|external\s+)?table\s+(?:if\s+not\s+exists\s+)?({IDENT}(?:\s*\.\s*{IDENT})*)"
    ))
    .expect("static regex")
});

static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(IDENT).expect("static regex"));

/// `schema.table` with the identifier quoting removed.
fn clean_name(raw: &str) -> String {
    PART.find_iter(raw)
        .map(|m| m.as_str().trim_matches(['"', '`', '[', ']']))
        .collect::<Vec<_>>()
        .join(".")
}

pub(super) fn table_symbols(
    rel_path: &str,
    source: &str,
    file_id: i64,
    weight: f64,
) -> Vec<SymbolRecord> {
    let masked = mask(source, &SQL);
    CREATE_TABLE
        .captures_iter(&masked)
        .filter_map(|c| {
            let whole = c.get(0)?;
            let name = clean_name(c.get(1)?.as_str());
            let line = line_at(source, whole.start());
            let signature = source[whole.start()..]
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string();
            Some(definition_symbol(
                file_id,
                rel_path,
                &name,
                TABLE_KIND,
                signature,
                (whole.start(), whole.end()),
                line,
                weight,
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(src: &str) -> Vec<String> {
        table_symbols("db.sql", src, 1, 1.0)
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    #[test]
    fn create_table_variants_name_the_table_without_quoting() {
        let src = "CREATE TABLE a (x int);\n\
                   create temporary table if not exists \"b\" (x int);\n\
                   CREATE TABLE public.\"c d\" (x int);\n\
                   CREATE TABLE `e` (x int);\n\
                   CREATE TABLE [dbo].[f] (x int);\n\
                   CREATE UNLOGGED TABLE g (x int);\n";
        assert_eq!(names(src), ["a", "b", "public.c d", "e", "dbo.f", "g"]);
    }

    #[test]
    fn masked_and_non_table_statements_define_nothing() {
        let src = "-- CREATE TABLE a (x int);\n\
                   /* CREATE TABLE b (x int); */\n\
                   INSERT INTO t VALUES ('CREATE TABLE c (x int)');\n\
                   CREATE INDEX idx ON t (x);\n\
                   CREATE VIEW v AS SELECT 1;\n\
                   CREATE FUNCTION f() RETURNS void AS $$ CREATE TABLE d (x int); $$;\n\
                   ALTER TABLE e ADD COLUMN y int;\n";
        assert_eq!(names(src), Vec::<String>::new());
    }

    #[test]
    fn symbol_carries_the_line_and_statement_head() {
        let syms = table_symbols("db.sql", "\n\nCREATE TABLE t (\n x int\n);\n", 1, 1.0);
        assert_eq!(syms[0].start_line, 3);
        assert_eq!(syms[0].signature, "CREATE TABLE t (");
        assert_eq!(syms[0].kind, "table");
    }
}
