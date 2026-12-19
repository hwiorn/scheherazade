mod calls;
pub mod dynamic;
pub mod routes;
pub mod xlang;
mod xlink;

use anyhow::Result;
use sch_core::{EdgeKind, SchError, SymbolRecord};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tree_sitter::{Language, Node, Parser};

fn is_generic_stdlib_callee(name: &str) -> bool {
    name.is_empty()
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
        "ruby" => Some(tree_sitter_ruby::LANGUAGE.into()),
        other => dynamic::load_dynamic_language(other),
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
            let imports = calls::collect_imports(lang, tree.root_node(), source.as_bytes());
            walk_node(
                tree.root_node(),
                source.as_bytes(),
                file_id,
                rel_path,
                lang,
                deprioritize_weight,
                None,
                &imports,
                &mut symbols,
                &mut edge_hints,
                &mut seen_edges,
            );
            let extraction = routes::extract_routes(lang, rel_path, source, Some(tree.root_node()));
            let (route_symbols, route_hints) =
                routes::into_symbols(extraction, file_id, rel_path, deprioritize_weight);
            symbols.extend(route_symbols);
            edge_hints.extend(route_hints);
            edge_hints.extend(xlang::into_hints(
                xlang::extract_call_sites(lang, source, Some(tree.root_node())),
                &symbols,
            ));
            let (link_symbols, link_hints) = xlink::extract(
                lang,
                rel_path,
                source,
                Some(tree.root_node()),
                &symbols,
                file_id,
                deprioritize_weight,
            );
            symbols.extend(link_symbols);
            edge_hints.extend(link_hints);
            return Ok(FileExtraction {
                symbols,
                edge_hints,
            });
        }
    }
    // Lightweight line-based fallback for non-tree-sitter languages (Elisp, C/C++, Shell, Ruby, etc.)
    let mut fallback = extract_fallback(file_id, rel_path, source, deprioritize_weight);
    let route_extraction = routes::extract_routes(lang, rel_path, source, None);
    let (route_symbols, route_hints) =
        routes::into_symbols(route_extraction, file_id, rel_path, deprioritize_weight);
    fallback.symbols.extend(route_symbols);
    fallback.edge_hints.extend(route_hints);
    let call_hints = xlang::into_hints(
        xlang::extract_call_sites(lang, source, None),
        &fallback.symbols,
    );
    fallback.edge_hints.extend(call_hints);
    let (link_symbols, link_hints) = xlink::extract(
        lang,
        rel_path,
        source,
        None,
        &fallback.symbols,
        file_id,
        deprioritize_weight,
    );
    fallback.symbols.extend(link_symbols);
    fallback.edge_hints.extend(link_hints);
    Ok(fallback)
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
    imports: &calls::ImportMap,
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
        && matches!(
            kind,
            "call_expression"
                | "call"
                | "method_invocation"
                | "invocation_expression"
                | "function_call"
                | "function_call_expression"
        )
        && let Some(callee) = call_callee(lang, node, src, imports)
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
            imports,
            symbols,
            edge_hints,
            seen_edges,
        );
    }
}

fn extract_declarator_name(mut node: Node<'_>, src: &[u8]) -> Option<String> {
    for _ in 0..8 {
        match node.kind() {
            "identifier"
            | "field_identifier"
            | "type_identifier"
            | "qualified_identifier"
            | "destructor_name"
            | "operator_name" => {
                let txt = node.utf8_text(src).ok()?.trim();
                if !txt.is_empty() {
                    return Some(txt.to_string());
                }
                return None;
            }
            _ => {
                if let Some(inner) = node.child_by_field_name("declarator") {
                    node = inner;
                } else if let Some(inner) = node.child_by_field_name("name") {
                    node = inner;
                } else {
                    break;
                }
            }
        }
    }
    None
}

fn find_first_identifier_child(node: Node<'_>, src: &[u8]) -> Option<String> {
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        let k = child.kind();
        let is_ident_kind = matches!(
            k,
            "identifier"
                | "simple_identifier"
                | "type_identifier"
                | "constant"
                | "symbol"
                | "word"
                | "name"
                | "field_identifier"
                | "class_name"
                | "function_name"
                | "method_name"
        ) || k.ends_with("_identifier");
        if is_ident_kind && let Ok(txt) = child.utf8_text(src) {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn classify_symbol_node(node: Node<'_>, src: &[u8], lang: &str) -> Option<(&'static str, String)> {
    let kind = node.kind();
    let sym_kind = match (lang, kind) {
        // Static compiled-in languages (exact node kinds)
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
        ("ruby", "module") => "module",
        ("ruby", "class") => "class",
        ("ruby", "method") => "method",
        ("ruby", "singleton_method") => "method",
        // Keep static languages strictly scoped to their known node kinds
        ("rust" | "python" | "typescript" | "tsx" | "javascript" | "jsx" | "go" | "ruby", _) => {
            return None;
        }
        // Dynamically loaded grammars (C/C++, Java, C#, Kotlin, Scala, Swift, Zig, Lua,
        // PHP, Dart, Haskell, Bash, Protobuf, Solidity, OCaml, Erlang, Elisp, Julia, etc.)
        (
            _,
            "function_definition"
            | "function_declaration"
            | "function_item"
            | "function_statement"
            | "function_signature"
            | "fn_decl"
            | "decl_function"
            | "function_def"
            | "fun_decl"
            | "defun"
            | "subroutine_declaration"
            | "top_level_function_declaration"
            | "Decl",
        ) => "function",
        (
            _,
            "method_declaration"
            | "method_definition"
            | "constructor_declaration"
            | "init_declaration"
            | "singleton_method",
        ) => "method",
        (
            _,
            "class_declaration"
            | "class_definition"
            | "class_specifier"
            | "record_declaration"
            | "object_declaration"
            | "contract_declaration",
        ) => "class",
        (_, "struct_specifier" | "struct_declaration" | "struct_item" | "message") => "struct",
        (
            _,
            "interface_declaration"
            | "trait_declaration"
            | "trait_definition"
            | "protocol_declaration"
            | "service",
        ) => "interface",
        (_, "enum_declaration" | "enum_specifier" | "enum_item") => "enum",
        (_, "type_declaration" | "type_alias_declaration" | "type_spec") => "type",
        (_, "namespace_definition" | "module_declaration" | "module_definition") => "module",
        (_, "rpc") => "method",
        _ => return None,
    };

    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(src).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            node.child_by_field_name("declarator")
                .and_then(|d| extract_declarator_name(d, src))
        })
        .or_else(|| {
            node.child_by_field_name("type")
                .and_then(|n| n.utf8_text(src).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .or_else(|| find_first_identifier_child(node, src))?;
    Some((sym_kind, name))
}

fn is_valid_ident(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// The hint target of a call: the qualified form for the languages whose imports are
/// resolved (none for a call that cannot be resolved by design), otherwise, or when the callee
/// has an unread shape, the plain callee name.
fn call_callee(
    lang: &str,
    node: Node<'_>,
    src: &[u8],
    imports: &calls::ImportMap,
) -> Option<String> {
    if calls::handles(lang) {
        match calls::call_target(lang, node, src, imports) {
            calls::Target::Hint(target) => return Some(target),
            calls::Target::Unresolvable => return None,
            calls::Target::Unread => {}
        }
    }
    extract_callee_name(node, src)
}

fn extract_callee_name(node: Node<'_>, src: &[u8]) -> Option<String> {
    // Ruby `call` nodes expose `method` (and optional `receiver`) instead of `function`
    if let Some(method_node) = node.child_by_field_name("method") {
        let ident = method_node.utf8_text(src).ok()?.trim();
        let ident_clean = ident.trim_end_matches(['?', '!']);
        if is_valid_ident(ident_clean) {
            if let Some(recv) = node.child_by_field_name("receiver")
                && let Ok(recv_raw) = recv.utf8_text(src)
            {
                let qual = recv_raw.rsplit([':', '.']).next().unwrap_or("").trim();
                if is_valid_ident(qual)
                    && qual.chars().next().is_some_and(|c| c.is_uppercase())
                    && !matches!(qual, "Self")
                {
                    return Some(format!("{qual}::{ident}"));
                }
            }
            return Some(ident.to_string());
        }
    }
    let func = node
        .child_by_field_name("function")
        .or_else(|| node.child_by_field_name("name"))
        .or_else(|| node.child_by_field_name("callee"))?;
    let raw = func.utf8_text(src).ok()?.trim();
    // Preserve explicit `module::ident` qualifier so cross-module calls do not get misbound
    // to a same-named local function in the caller's file.
    if let Some((prefix, ident)) = raw.rsplit_once("::") {
        let ident = ident.trim();
        if is_valid_ident(ident) {
            let qual = prefix.rsplit([':', '.']).next().unwrap_or("").trim();
            if is_valid_ident(qual) && !matches!(qual, "self" | "Self" | "crate" | "super") {
                return Some(format!("{qual}::{ident}"));
            }
            return Some(ident.to_string());
        }
    }
    let ident = raw
        .rsplit(['.', ':'])
        .next()
        .map(|s| s.trim())
        .filter(|s| is_valid_ident(s))?;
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
        let ext = extract_file(1, "demo.el", "unknown-fallback-lang", elisp, 1.0).unwrap();
        assert_eq!(ext.symbols.len(), 1);
        let sym = &ext.symbols[0];
        let err = replace_symbol_body(
            "unknown-fallback-lang",
            elisp,
            sym.byte_start,
            sym.byte_end,
            "(defun foo () nil)",
        );
        assert!(err.is_err());
        let err2 = insert_relative_to_symbol(
            "unknown-fallback-lang",
            elisp,
            sym.byte_end,
            "(defun bar () nil)",
            false,
        );
        assert!(err2.is_err());
    }

    #[test]
    fn dynamic_loader_normalizes_aliases_and_rejects_invalid_inputs() {
        assert_eq!(dynamic::canonical_grammar_name("shell"), "bash");
        assert_eq!(dynamic::canonical_grammar_name("csharp"), "c-sharp");
        assert_eq!(dynamic::canonical_grammar_name("yml"), "yaml");
        let empty = tempfile::tempdir().unwrap();
        assert!(dynamic::load_dynamic_language_from_dir(empty.path(), "kotlin").is_none());
        assert!(dynamic::load_dynamic_language_from_dir(empty.path(), "../evil").is_none());
        assert!(dynamic::load_dynamic_language_from_dir(empty.path(), "-flag").is_none());
    }

    #[test]
    fn dynamic_extracts_c_java_and_lua_when_host_grammars_present() {
        let mut dirs: Vec<std::path::PathBuf> = std::env::var("SCHEHERAZADE_TREESIT_DIR")
            .ok()
            .filter(|s| {
                let t = s.trim();
                !t.is_empty()
                    && !t.eq_ignore_ascii_case("none")
                    && !t.eq_ignore_ascii_case("off")
                    && t != "0"
            })
            .map(|s| std::env::split_paths(&s).filter(|p| p.is_dir()).collect())
            .unwrap_or_default();
        if dirs.is_empty()
            && let Some(doom_dir) = dirs::home_dir()
                .map(|h| h.join(".config/emacs.minimal.doom/tree-sitter"))
                .filter(|p| p.is_dir())
        {
            dirs.push(doom_dir);
        }
        if dirs.is_empty() {
            return;
        }

        let load = |lang: &str| {
            dirs.iter()
                .find_map(|d| dynamic::load_dynamic_language_from_dir(d, lang))
        };
        let mut loaded_count = 0usize;

        if let Some(c_lang) = load("c") {
            loaded_count += 1;
            let mut parser = Parser::new();
            parser.set_language(&c_lang).unwrap();
            let code =
                "int helper(int x) { return x + 1; }\nint runner(int y) { return helper(y); }\n";
            let tree = parser.parse(code, None).unwrap();
            let mut symbols = Vec::new();
            let mut edges = Vec::new();
            let mut seen = HashSet::new();
            walk_node(
                tree.root_node(),
                code.as_bytes(),
                1,
                "main.c",
                "c",
                1.0,
                None,
                &calls::ImportMap::default(),
                &mut symbols,
                &mut edges,
                &mut seen,
            );
            let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
            assert!(names.contains(&"helper"), "C symbols: {names:?}");
            assert!(names.contains(&"runner"), "C symbols: {names:?}");
            assert!(
                edges
                    .iter()
                    .any(|e| e.src_name == "runner" && e.dst_name == "helper"),
                "C edges: {edges:?}"
            );
        }

        if let Some(java_lang) = load("java") {
            loaded_count += 1;
            let mut parser = Parser::new();
            parser.set_language(&java_lang).unwrap();
            let code = "class Greeter {\n  void sayHi() { format(); }\n  void format() {}\n}\n";
            let tree = parser.parse(code, None).unwrap();
            let mut symbols = Vec::new();
            let mut edges = Vec::new();
            let mut seen = HashSet::new();
            walk_node(
                tree.root_node(),
                code.as_bytes(),
                2,
                "Greeter.java",
                "java",
                1.0,
                None,
                &calls::ImportMap::default(),
                &mut symbols,
                &mut edges,
                &mut seen,
            );
            let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
            assert!(names.contains(&"Greeter"), "Java symbols: {names:?}");
            assert!(names.contains(&"sayHi"), "Java symbols: {names:?}");
            assert!(names.contains(&"format"), "Java symbols: {names:?}");
            assert!(
                edges
                    .iter()
                    .any(|e| e.src_name == "sayHi" && e.dst_name == "format"),
                "Java edges: {edges:?}"
            );
        }

        if let Some(lua_lang) = load("lua") {
            loaded_count += 1;
            let mut parser = Parser::new();
            parser.set_language(&lua_lang).unwrap();
            let code = "local function helper(x)\n  return x + 1\nend\nfunction runner(y)\n  return helper(y)\nend\n";
            let tree = parser.parse(code, None).unwrap();
            let mut symbols = Vec::new();
            let mut edges = Vec::new();
            let mut seen = HashSet::new();
            walk_node(
                tree.root_node(),
                code.as_bytes(),
                3,
                "init.lua",
                "lua",
                1.0,
                None,
                &calls::ImportMap::default(),
                &mut symbols,
                &mut edges,
                &mut seen,
            );
            let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
            assert!(names.contains(&"helper"), "Lua symbols: {names:?}");
            assert!(names.contains(&"runner"), "Lua symbols: {names:?}");
        }

        assert!(
            loaded_count > 0,
            "expected at least one compatible grammar in {dirs:?}"
        );
    }

    #[test]
    fn extracts_ruby_modules_classes_methods_and_calls() {
        let code = r#"
module Omnia
  class McpFilter
    def self.filter_servers(list)
      normalize_names(list)
    end

    def normalize_names(list)
      list
    end
  end
end
"#;
        let ext = extract_file(1, "lib/mcp_filter.rb", "ruby", code, 1.0).unwrap();
        let names: Vec<&str> = ext.symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Omnia"));
        assert!(names.contains(&"McpFilter"));
        assert!(names.contains(&"filter_servers"));
        assert!(names.contains(&"normalize_names"));
        assert!(
            ext.edge_hints
                .iter()
                .any(|e| e.src_name == "filter_servers" && e.dst_name == "normalize_names"),
            "expected filter_servers -> normalize_names, got: {:?}",
            ext.edge_hints
        );
    }
}
