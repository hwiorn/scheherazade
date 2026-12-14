use anyhow::Result;
use sch_core::{EdgeKind, SchError, SymbolRecord};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tree_sitter::{Language, Node, Parser};

fn is_generic_stdlib_callee(name: &str) -> bool {
    name.len() <= 2
        || matches!(
            name,
            "new"
                | "default"
                | "clone"
                | "copy"
                | "to_string"
                | "to_owned"
                | "to_vec"
                | "into"
                | "from"
                | "try_into"
                | "try_from"
                | "as_str"
                | "as_ref"
                | "as_bytes"
                | "unwrap"
                | "unwrap_or"
                | "unwrap_or_else"
                | "unwrap_or_default"
                | "expect"
                | "ok"
                | "err"
                | "is_ok"
                | "is_err"
                | "is_some"
                | "is_none"
                | "push"
                | "pop"
                | "len"
                | "is_empty"
                | "iter"
                | "into_iter"
                | "map"
                | "filter"
                | "filter_map"
                | "flat_map"
                | "collect"
                | "for_each"
                | "any"
                | "all"
                | "find"
                | "get"
                | "get_mut"
                | "insert"
                | "remove"
                | "contains"
                | "contains_key"
                | "entry"
                | "or_insert"
                | "or_default"
                | "format"
                | "println"
                | "eprintln"
                | "print"
                | "write"
                | "writeln"
                | "assert"
                | "assert_eq"
                | "assert_ne"
                | "debug"
                | "info"
                | "warn"
                | "error"
                | "log"
                | "append"
                | "extend"
                | "join"
                | "split"
                | "trim"
                | "replace"
                | "starts_with"
                | "ends_with"
                | "slice"
                | "keys"
                | "values"
                | "items"
                | "str"
                | "int"
                | "float"
                | "bool"
                | "list"
                | "dict"
                | "set"
                | "tuple"
                | "range"
                | "enumerate"
                | "isinstance"
                | "getattr"
                | "setattr"
                | "hasattr"
                | "super"
                | "self"
                | "this"
                | "require"
                | "console"
                | "parse"
                | "stringify"
                | "then"
                | "catch"
                | "finally"
                | "sort"
                | "reverse"
                | "min"
                | "max"
                | "sum"
                | "open"
                | "read"
                | "close"
                | "flush"
                | "lock"
                | "unlock"
                | "send"
                | "recv"
                | "spawn"
                | "tempdir"
                | "from_millis"
                | "from_secs"
                | "read_to_string"
                | "chars"
                | "parent"
                | "exists"
                | "display"
                | "to_path_buf"
                | "to_string_lossy"
                | "as_deref"
                | "as_slice"
                | "copied"
                | "cloned"
                | "take"
                | "skip"
                | "next"
                | "last"
                | "first"
                | "lines"
                | "bytes"
                | "chars_count"
                | "clear"
                | "truncate"
                | "with_capacity"
                | "create_dir_all"
                | "remove_file"
                | "metadata"
                | "canonicalize"
        )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedEdgeHint {
    pub src_name: String,
    pub dst_name: String,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone)]
pub struct FileExtraction {
    pub symbols: Vec<SymbolRecord>,
    pub edge_hints: Vec<ExtractedEdgeHint>,
}

pub fn ts_language_for(lang: &str) -> Option<Language> {
    match lang {
        "rust" => Some(tree_sitter_rust::LANGUAGE.into()),
        "python" => Some(tree_sitter_python::LANGUAGE.into()),
        "typescript" => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
        "tsx" => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
        "javascript" | "jsx" => Some(tree_sitter_javascript::LANGUAGE.into()),
        "go" => Some(tree_sitter_go::LANGUAGE.into()),
        _ => None,
    }
}

/// Pre-commit syntax validation gate using tree-sitter.
pub fn validate_syntax(lang: &str, source: &str) -> std::result::Result<(), SchError> {
    let Some(language) = ts_language_for(lang) else {
        return Ok(());
    };
    let mut parser = Parser::new();
    parser
        .set_language(&language)
        .map_err(|e| SchError::SyntaxInvalid {
            lang: lang.to_string(),
            message: e.to_string(),
        })?;
    let Some(tree) = parser.parse(source, None) else {
        return Err(SchError::SyntaxInvalid {
            lang: lang.to_string(),
            message: "parser returned no syntax tree".to_string(),
        });
    };
    if tree.root_node().has_error() {
        return Err(SchError::SyntaxInvalid {
            lang: lang.to_string(),
            message: "syntax tree contains parse errors".to_string(),
        });
    }
    Ok(())
}

pub fn extract_file(
    file_id: i64,
    rel_path: &str,
    lang: &str,
    source: &str,
    deprioritize_weight: f64,
) -> Result<FileExtraction> {
    if let Some(language) = ts_language_for(lang) {
        let mut parser = Parser::new();
        parser.set_language(&language)?;
        if let Some(tree) = parser.parse(source, None) {
            let mut symbols = Vec::new();
            let mut edge_hints = Vec::new();
            let mut seen_edges = HashSet::new();
            walk_node(
                tree.root_node(),
                source.as_bytes(),
                file_id,
                rel_path,
                lang,
                deprioritize_weight,
                None,
                &mut symbols,
                &mut edge_hints,
                &mut seen_edges,
            );
            return Ok(FileExtraction {
                symbols,
                edge_hints,
            });
        }
    }
    // Lightweight line-based fallback for non-tree-sitter languages (Elisp, C/C++, Shell, Ruby, etc.)
    Ok(extract_fallback(
        file_id,
        rel_path,
        source,
        deprioritize_weight,
    ))
}

#[allow(clippy::too_many_arguments)]
fn walk_node(
    node: Node<'_>,
    src: &[u8],
    file_id: i64,
    rel_path: &str,
    lang: &str,
    deprioritize_weight: f64,
    enclosing_fn: Option<&str>,
    symbols: &mut Vec<SymbolRecord>,
    edge_hints: &mut Vec<ExtractedEdgeHint>,
    seen_edges: &mut HashSet<(String, String)>,
) {
    let kind = node.kind();
    let mut current_enclosing = enclosing_fn.map(|s| s.to_string());

    if let Some((sym_kind, name)) = classify_symbol_node(node, src, lang) {
        let start_line = node.start_position().row as u32 + 1;
        let end_line = node.end_position().row as u32 + 1;
        let byte_start = node.start_byte();
        let byte_end = node.end_byte();
        let sig = first_line_signature(&src[byte_start..byte_end.min(src.len())]);
        let is_test = name.starts_with("test_")
            || rel_path.contains("tests/")
            || sig.contains("#[test]")
            || sig.contains("Test");
        let fqname = format!("{rel_path}::{name}");
        symbols.push(SymbolRecord {
            id: 0,
            file_id,
            file_path: rel_path.to_string(),
            name: name.clone(),
            fqname,
            kind: sym_kind.to_string(),
            signature: sig,
            start_line,
            end_line,
            byte_start,
            byte_end,
            parent_id: None,
            is_test,
            deprioritize_weight: if is_test {
                deprioritize_weight.min(0.35)
            } else {
                deprioritize_weight
            },
        });
        current_enclosing = Some(name);
    }

    // Extract deduplicated, non-stdlib call edges inside an enclosing symbol
    if let Some(ref caller) = current_enclosing
        && matches!(kind, "call_expression" | "call")
        && let Some(callee) = extract_callee_name(node, src)
        && callee != *caller
        && !is_generic_stdlib_callee(&callee)
        && seen_edges.insert((caller.clone(), callee.clone()))
    {
        edge_hints.push(ExtractedEdgeHint {
            src_name: caller.clone(),
            dst_name: callee,
            kind: EdgeKind::Calls,
        });
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_node(
            child,
            src,
            file_id,
            rel_path,
            lang,
            deprioritize_weight,
            current_enclosing.as_deref(),
            symbols,
            edge_hints,
            seen_edges,
        );
    }
}

fn classify_symbol_node(node: Node<'_>, src: &[u8], lang: &str) -> Option<(&'static str, String)> {
    let kind = node.kind();
    let sym_kind = match (lang, kind) {
        ("rust", "function_item") => "function",
        ("rust", "struct_item") => "struct",
        ("rust", "enum_item") => "enum",
        ("rust", "trait_item") => "trait",
        ("rust", "impl_item") => "impl",
        ("python", "function_definition") => "function",
        ("python", "class_definition") => "class",
        ("typescript" | "tsx" | "javascript" | "jsx", "function_declaration") => "function",
        ("typescript" | "tsx" | "javascript" | "jsx", "method_definition") => "method",
        ("typescript" | "tsx" | "javascript" | "jsx", "class_declaration") => "class",
        ("typescript" | "tsx", "interface_declaration") => "interface",
        ("typescript" | "tsx", "type_alias_declaration") => "type",
        ("go", "function_declaration") => "function",
        ("go", "method_declaration") => "method",
        ("go", "type_spec") => "type",
        _ => return None,
    };

    let name_node = node
        .child_by_field_name("name")
        .or_else(|| node.child_by_field_name("type"));
    let name = name_node
        .and_then(|n| n.utf8_text(src).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())?;
    Some((sym_kind, name))
}

fn extract_callee_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    let func = node.child_by_field_name("function")?;
    let raw = func.utf8_text(src).ok()?.trim();
    // Take trailing identifier after `.` or `::`
    let ident = raw
        .rsplit(['.', ':'])
        .next()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_'))?;
    Some(ident.to_string())
}

fn first_line_signature(slice: &[u8]) -> String {
    let text = String::from_utf8_lossy(slice);
    let first = text.lines().next().unwrap_or("").trim();
    if first.chars().count() > 96 {
        let prefix: String = first.chars().take(96).collect();
        format!("{prefix}...")
    } else {
        first.to_string()
    }
}

fn extract_fallback(
    file_id: i64,
    rel_path: &str,
    source: &str,
    deprioritize_weight: f64,
) -> FileExtraction {
    let mut symbols = Vec::new();
    let mut offset = 0usize;
    for (idx, raw_line) in source.split_inclusive('\n').enumerate() {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim();
        let name = if let Some(rest) = trimmed.strip_prefix("(defun ") {
            rest.split_whitespace().next().map(|s| ("function", s))
        } else if let Some(rest) = trimmed.strip_prefix("(defcustom ") {
            rest.split_whitespace().next().map(|s| ("variable", s))
        } else if let Some(rest) = trimmed.strip_prefix("def ") {
            rest.split(['(', ' ', ':']).next().map(|s| ("function", s))
        } else {
            None
        };
        if let Some((kind, sym_name)) = name {
            let line_no = idx as u32 + 1;
            let byte_end = (offset + line.len()).min(source.len());
            symbols.push(SymbolRecord {
                id: 0,
                file_id,
                file_path: rel_path.to_string(),
                name: sym_name.to_string(),
                fqname: format!("{rel_path}::{sym_name}"),
                kind: kind.to_string(),
                signature: trimmed.to_string(),
                start_line: line_no,
                end_line: line_no,
                byte_start: offset,
                byte_end,
                parent_id: None,
                is_test: false,
                deprioritize_weight,
            });
        }
        offset += raw_line.len();
    }
    FileExtraction {
        symbols,
        edge_hints: Vec::new(),
    }
}

pub fn supports_symbolic_edit(lang: &str) -> bool {
    ts_language_for(lang).is_some()
}

pub fn replace_symbol_body(
    lang: &str,
    source: &str,
    byte_start: usize,
    byte_end: usize,
    replacement: &str,
) -> std::result::Result<String, SchError> {
    if !supports_symbolic_edit(lang) {
        return Err(SchError::Other(format!(
            "symbolic edit refused for fallback language '{lang}': full tree-sitter AST range required"
        )));
    }
    if byte_start > byte_end
        || byte_end > source.len()
        || !source.is_char_boundary(byte_start)
        || !source.is_char_boundary(byte_end)
    {
        return Err(SchError::Other(
            "symbol byte range out of bounds or not on UTF-8 char boundary".into(),
        ));
    }
    let mut updated = String::with_capacity(source.len() + replacement.len());
    updated.push_str(&source[..byte_start]);
    updated.push_str(replacement);
    updated.push_str(&source[byte_end..]);
    validate_syntax(lang, &updated)?;
    Ok(updated)
}

pub fn insert_relative_to_symbol(
    lang: &str,
    source: &str,
    byte_pos: usize,
    snippet: &str,
    before: bool,
) -> std::result::Result<String, SchError> {
    if !supports_symbolic_edit(lang) {
        return Err(SchError::Other(format!(
            "symbolic edit refused for fallback language '{lang}': full tree-sitter AST range required"
        )));
    }
    if byte_pos > source.len() || !source.is_char_boundary(byte_pos) {
        return Err(SchError::Other(
            "symbol byte position out of bounds or not on UTF-8 char boundary".into(),
        ));
    }
    let mut updated = String::with_capacity(source.len() + snippet.len() + 2);
    updated.push_str(&source[..byte_pos]);
    if !before && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(snippet);
    if before && !snippet.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&source[byte_pos..]);
    validate_syntax(lang, &updated)?;
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_rust_symbols_and_call_edges() {
        let code = r#"
pub fn helper() -> i32 { 42 }
pub fn runner() -> i32 {
    helper()
}
"#;
        let ext = extract_file(1, "src/lib.rs", "rust", code, 1.0).unwrap();
        let names: Vec<&str> = ext.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"helper"));
        assert!(names.contains(&"runner"));
        assert!(
            ext.edge_hints
                .iter()
                .any(|e| e.src_name == "runner" && e.dst_name == "helper")
        );
    }

    #[test]
    fn pre_commit_syntax_gate_rejects_broken_rust_edit() {
        let code = "pub fn add(a: i32, b: i32) -> i32 { a + b }\n";
        let ext = extract_file(1, "src/lib.rs", "rust", code, 1.0).unwrap();
        let sym = &ext.symbols[0];
        let bad = replace_symbol_body("rust", code, sym.byte_start, sym.byte_end, "pub fn add( {");
        assert!(matches!(bad, Err(SchError::SyntaxInvalid { .. })));

        let good = replace_symbol_body(
            "rust",
            code,
            sym.byte_start,
            sym.byte_end,
            "pub fn add(a: i32, b: i32) -> i32 { a + b + 1 }",
        )
        .unwrap();
        assert!(good.contains("a + b + 1"));
    }

    #[test]
    fn fallback_language_refuses_symbolic_edit_preserving_source() {
        let elisp = "(defun foo ()\n  (message \"a\")\n  (message \"b\"))\n";
        let ext = extract_file(1, "demo.el", "elisp", elisp, 1.0).unwrap();
        assert_eq!(ext.symbols.len(), 1);
        let sym = &ext.symbols[0];
        let err = replace_symbol_body(
            "elisp",
            elisp,
            sym.byte_start,
            sym.byte_end,
            "(defun foo () nil)",
        );
        assert!(err.is_err());
        let err2 =
            insert_relative_to_symbol("elisp", elisp, sym.byte_end, "(defun bar () nil)", false);
        assert!(err2.is_err());
    }
}
