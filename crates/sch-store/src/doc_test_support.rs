//! Fixtures for the document-section and doc-reference tests.

use super::{CodeFileBatchItem, DocFileBatchItem, Store};
use sch_core::{FileKind, FileStat, SymbolRecord};

pub fn stat(mtime_s: i64) -> FileStat {
    FileStat {
        size: 10,
        mtime_ns: mtime_s * 1_000_000_000,
        ctime_ns: 1,
        inode: 1,
    }
}

pub fn sym(path: &str, name: &str, kind: &str, start: u32, end: u32) -> SymbolRecord {
    SymbolRecord {
        id: 0,
        file_id: 0,
        file_path: path.into(),
        name: name.into(),
        fqname: String::new(),
        kind: kind.into(),
        signature: String::new(),
        start_line: start,
        end_line: end,
        byte_start: 0,
        byte_end: 1,
        parent_id: None,
        is_test: false,
        deprioritize_weight: 1.0,
    }
}

pub fn code_item(path: &str, mtime_s: i64, symbols: Vec<SymbolRecord>) -> CodeFileBatchItem {
    CodeFileBatchItem {
        rel_path: path.into(),
        lang: "rust".into(),
        stat: stat(mtime_s),
        blake3: format!("h-{path}-{mtime_s}"),
        rev: format!("r-{path}-{mtime_s}"),
        symbols,
        edge_hints: Vec::new(),
    }
}

pub fn doc_item(path: &str, md: &str) -> DocFileBatchItem {
    let lines = sch_docs::extract_markdown(md).unwrap();
    DocFileBatchItem {
        rel_path: path.into(),
        kind: FileKind::Doc,
        lang: "markdown".into(),
        stat: stat(1),
        blake3: format!("h-{path}-{}", md.len()),
        rev: format!("r-{path}-{}", md.len()),
        sections: sch_docs::sections::build_sections(&lines),
        lines,
    }
}

pub fn put_code(store: &mut Store, path: &str, symbols: Vec<SymbolRecord>) {
    store
        .commit_file_batch(&[code_item(path, 1, symbols)], &[], "")
        .unwrap();
}

pub fn put_doc(store: &mut Store, path: &str, md: &str) {
    store
        .commit_file_batch(&[], &[doc_item(path, md)], "")
        .unwrap();
}
