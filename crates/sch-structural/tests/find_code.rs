use std::fs;
use std::path::Path;

use sch_structural::{FindCodeRequest, Query, StructuralError, find_code};
use tempfile::TempDir;

fn write(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

fn pattern(lang: &str, p: &str) -> FindCodeRequest {
    FindCodeRequest::new(Query::Pattern(p.into()), lang)
}

fn rule(lang: &str, r: &str) -> FindCodeRequest {
    FindCodeRequest::new(Query::Rule(r.into()), lang)
}

const RUST_SRC: &str = "\
fn add(a: i32, b: i32) -> Result<i32> {
    Ok(a + b)
}

fn noop() -> Result<()> {
    Ok(())
}

pub fn exported(a: i32) -> Result<i32> {
    Ok(a)
}

fn plain(x: i32) -> i32 {
    x
}
";

#[test]
fn pattern_with_metavariables_captures_names_and_multi_args() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "src/a.rs", RUST_SRC);
    let res = find_code(
        dir.path(),
        &pattern("rust", "fn $NAME($$$ARGS) -> Result<$T> { $$$BODY }"),
    )
    .unwrap();
    assert_eq!(res.total_matches, 2, "text was:\n{}", res.text);
    let first = &res.matches[0];
    assert_eq!(first.path, "src/a.rs");
    assert_eq!((first.start_line, first.end_line), (1, 3));
    let cap = |name: &str| {
        first
            .captures
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("missing capture {name}: {:?}", first.captures))
    };
    assert_eq!(cap("NAME").text, "add");
    assert!(!cap("NAME").multi);
    assert_eq!(cap("ARGS").text, "a: i32, b: i32");
    assert!(cap("ARGS").multi);
    assert_eq!(cap("T").text, "i32");
    let second = &res.matches[1];
    let args = second.captures.iter().find(|c| c.name == "ARGS").unwrap();
    assert_eq!(args.text, "");
    assert!(res.text.starts_with("src/a.rs:1-3\n"), "{}", res.text);
    assert!(res.text.contains("$NAME = add"), "{}", res.text);
    assert!(
        res.text.contains("$$$ARGS = a: i32, b: i32"),
        "{}",
        res.text
    );
}

/// Same semantics as ast-grep: a body-less `fn ...` pattern parses as a
/// `function_signature_item`, so it matches trait/extern declarations and not
/// `function_item`s; `pub` must appear in the pattern to match `pub fn`.
#[test]
fn signature_pattern_matches_signature_items_not_function_items() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "src/a.rs", RUST_SRC);
    write(
        dir.path(),
        "src/t.rs",
        "trait T {\n    fn make(a: i32) -> Result<i32>;\n}\n",
    );
    let res = find_code(
        dir.path(),
        &pattern("rust", "fn $NAME($$$ARGS) -> Result<$T>"),
    )
    .unwrap();
    let paths: Vec<_> = res.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, vec!["src/t.rs"], "text was:\n{}", res.text);

    let res = find_code(
        dir.path(),
        &pattern("rust", "pub fn $N($$$A) -> Result<$T> { $$$B }"),
    )
    .unwrap();
    assert_eq!(res.total_matches, 1, "text was:\n{}", res.text);
}

#[test]
fn contextual_pattern_object_selects_a_function_item_by_kind() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "src/a.rs", RUST_SRC);
    let yaml = "\
pattern:
  context: 'fn $N($$$A) -> Result<$T> { $$$B }'
  selector: function_item
";
    let res = find_code(dir.path(), &rule("rust", yaml)).unwrap();
    assert_eq!(res.total_matches, 2, "text was:\n{}", res.text);
}

#[test]
fn has_without_stop_by_end_only_checks_direct_children() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "src/u.rs",
        "fn deep() { let v = foo().unwrap(); }\nfn clean() { let v = 1; }\n",
    );
    let shallow = "kind: function_item\nhas:\n  pattern: $X.unwrap()\n";
    let res = find_code(dir.path(), &rule("rust", shallow)).unwrap();
    assert_eq!(
        res.total_matches, 0,
        "neighbor stopBy must not reach nested nodes"
    );

    let deep = "kind: function_item\nhas:\n  pattern: $X.unwrap()\n  stopBy: end\n";
    let res = find_code(dir.path(), &rule("rust", deep)).unwrap();
    assert_eq!(res.total_matches, 1, "text was:\n{}", res.text);
    assert_eq!(res.matches[0].start_line, 1);
}

#[test]
fn inside_with_stop_by_end_and_json_rule() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "src/m.rs",
        "fn one() { if true { println!(\"hi\"); } }\nprintln!(\"top\");\n",
    );
    let json = r#"{"pattern":"println!($$$A)","inside":{"kind":"function_item","stopBy":"end"}}"#;
    let res = find_code(dir.path(), &rule("rust", json)).unwrap();
    assert_eq!(res.total_matches, 1, "text was:\n{}", res.text);
    assert_eq!(res.matches[0].start_line, 1);
}

#[test]
fn composite_all_any_not_rules() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "src/c.rs",
        "fn a() {}\nfn b() {}\nstruct S;\nfn c() { b(); }\n",
    );
    let yaml = "\
all:
  - kind: function_item
  - not:
      has:
        pattern: b()
        stopBy: end
  - any:
      - regex: '^fn a'
      - regex: '^fn b'
";
    let res = find_code(dir.path(), &rule("rust", yaml)).unwrap();
    assert_eq!(res.total_matches, 2, "text was:\n{}", res.text);
}

#[test]
fn invalid_pattern_returns_parser_message() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.py", "print(1)\n");
    let err = find_code(dir.path(), &pattern("python", "def (((("))
        .expect_err("a pattern with syntax errors that matches nothing is an error");
    match &err {
        StructuralError::InvalidPattern { message } => assert!(!message.is_empty()),
        other => panic!("expected InvalidPattern, got {other:?}"),
    }
    assert!(err.to_string().to_lowercase().contains("pattern"));
}

#[test]
fn invalid_rule_yaml_unknown_key_and_unknown_kind_are_errors() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.rs", "fn a() {}\n");
    for bad in [
        "kind: [unterminated",
        "bogus_key: 1",
        "kind: definitely_not_a_rust_kind",
        "has: 3",
    ] {
        let err = find_code(dir.path(), &rule("rust", bad)).unwrap_err();
        assert!(
            matches!(err, StructuralError::InvalidRule { ref message } if !message.is_empty()),
            "rule {bad:?} gave {err:?}"
        );
    }
}

#[test]
fn unsupported_language_is_reported_with_supported_list() {
    let dir = TempDir::new().unwrap();
    let err = find_code(dir.path(), &pattern("cobol", "x")).unwrap_err();
    match err {
        StructuralError::UnsupportedLanguage {
            language,
            supported,
        } => {
            assert_eq!(language, "cobol");
            assert!(supported.contains("rust"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn path_scope_rejects_parent_traversal_and_absolute_outside() {
    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    write(dir.path(), "in/a.rs", "fn a() {}\n");
    write(outside.path(), "secret.rs", "fn secret() {}\n");
    for p in [
        "../".to_string(),
        "in/../../x".to_string(),
        outside.path().to_string_lossy().into_owned(),
    ] {
        let mut req = pattern("rust", "fn $N() {}");
        req.path = Some(p.clone());
        let err = find_code(dir.path(), &req).unwrap_err();
        assert!(
            matches!(err, StructuralError::PathEscape { .. }),
            "{p}: {err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn path_scope_rejects_symlink_escape_and_does_not_follow_inner_symlinks() {
    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    write(outside.path(), "secret.rs", "fn secret() {}\n");
    write(dir.path(), "real/a.rs", "fn a() {}\n");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("secret.rs"),
        dir.path().join("real/leak.rs"),
    )
    .unwrap();

    let mut req = pattern("rust", "fn $N() {}");
    req.path = Some("link".into());
    let err = find_code(dir.path(), &req).unwrap_err();
    assert!(matches!(err, StructuralError::PathEscape { .. }), "{err:?}");

    let res = find_code(dir.path(), &pattern("rust", "fn $N() {}")).unwrap();
    let paths: Vec<_> = res.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(
        paths,
        vec!["real/a.rs"],
        "symlinked files must not be searched"
    );
}

#[test]
fn missing_scope_path_is_not_found() {
    let dir = TempDir::new().unwrap();
    let mut req = pattern("rust", "fn $N() {}");
    req.path = Some("nope".into());
    let err = find_code(dir.path(), &req).unwrap_err();
    assert!(
        matches!(err, StructuralError::PathNotFound { .. }),
        "{err:?}"
    );
}

#[test]
fn scope_can_be_a_subdirectory_or_a_single_file() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a/x.rs", "fn x() {}\n");
    write(dir.path(), "b/y.rs", "fn y() {}\n");
    let mut req = pattern("rust", "fn $N() {}");
    req.path = Some("a".into());
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(res.matches.len(), 1);
    assert_eq!(res.matches[0].path, "a/x.rs");

    req.path = Some("b/y.rs".into());
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(res.matches[0].path, "b/y.rs");
}

#[test]
fn truncation_note_reports_remaining_matches() {
    let dir = TempDir::new().unwrap();
    let body: String = (0..30).map(|i| format!("fn f{i}() {{}}\n")).collect();
    write(dir.path(), "many.rs", &body);
    let mut req = pattern("rust", "fn $N() {}");
    req.max_results = 5;
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(res.matches.len(), 5);
    assert_eq!(res.total_matches, 30);
    assert_eq!(res.truncated, 25);
    assert!(
        res.text.trim_end().ends_with("truncated: 25 more"),
        "{}",
        res.text
    );

    req.max_results = 100;
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(res.truncated, 0);
    assert!(!res.text.contains("truncated:"));
}

#[test]
fn default_max_results_is_twenty() {
    let dir = TempDir::new().unwrap();
    let body: String = (0..25).map(|i| format!("fn f{i}() {{}}\n")).collect();
    write(dir.path(), "many.rs", &body);
    let res = find_code(dir.path(), &pattern("rust", "fn $N() {}")).unwrap();
    assert_eq!(res.matches.len(), 20);
    assert_eq!(res.truncated, 5);
}

#[test]
fn char_budget_is_a_hard_cap_and_counts_unrendered_matches_as_truncated() {
    let dir = TempDir::new().unwrap();
    let body: String = (0..40)
        .map(|i| format!("fn f{i}() {{ let value_{i} = \"{}\"; }}\n", "x".repeat(60)))
        .collect();
    write(dir.path(), "big.rs", &body);
    let mut req = pattern("rust", "fn $N() { $$$B }");
    req.max_results = 40;
    req.max_chars = 400;
    let res = find_code(dir.path(), &req).unwrap();
    assert!(
        res.text.chars().count() <= 400,
        "len {}",
        res.text.chars().count()
    );
    assert!(res.matches.len() < 40);
    assert_eq!(res.truncated, 40 - res.matches.len());
    assert!(
        res.text
            .contains(&format!("truncated: {} more", res.truncated))
    );
}

#[test]
fn single_oversized_match_is_clipped_within_budget() {
    let dir = TempDir::new().unwrap();
    let lines: String = (0..200).map(|i| format!("    let v{i} = {i};\n")).collect();
    write(dir.path(), "huge.rs", &format!("fn big() {{\n{lines}}}\n"));
    let mut req = pattern("rust", "fn $N() { $$$B }");
    req.max_chars = 300;
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(res.matches.len(), 1);
    assert!(
        res.text.chars().count() <= 300,
        "len {}",
        res.text.chars().count()
    );
    assert!(res.text.starts_with("huge.rs:1-202\n"), "{}", res.text);
    assert!(res.text.contains("more lines"), "{}", res.text);
}

#[test]
fn context_lines_are_marked_and_header_is_the_match_range() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "c.rs", "// before\nfn a() {}\n// after\n");
    let mut req = pattern("rust", "fn $N() {}");
    req.context = 1;
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(
        res.text,
        "c.rs:2\n| // before\nfn a() {}\n| // after\n$N = a\n"
    );
}

#[test]
fn respects_gitignore_scheherazadeignore_and_builtin_skips() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    write(dir.path(), ".gitignore", "ignored.rs\n");
    write(dir.path(), ".scheherazadeignore", "custom.rs\n");
    write(dir.path(), "kept.rs", "fn k() {}\n");
    write(dir.path(), "ignored.rs", "fn i() {}\n");
    write(dir.path(), "custom.rs", "fn c() {}\n");
    write(dir.path(), "target/t.rs", "fn t() {}\n");
    write(dir.path(), "node_modules/n.js", "function n() {}\n");
    write(dir.path(), "x.min.js", "function m() {}\n");
    let res = find_code(dir.path(), &pattern("rust", "fn $N() {}")).unwrap();
    let paths: Vec<_> = res.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, vec!["kept.rs"]);
    let res = find_code(dir.path(), &pattern("javascript", "function $N() {}")).unwrap();
    assert_eq!(res.total_matches, 0);
}

#[test]
fn oversized_files_are_skipped_and_reported() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "small.rs", "fn s() {}\n");
    write(
        dir.path(),
        "large.rs",
        &format!("fn l() {{}}\n// {}\n", "x".repeat(500)),
    );
    let mut req = pattern("rust", "fn $N() {}");
    req.max_file_bytes = Some(100);
    let res = find_code(dir.path(), &req).unwrap();
    assert_eq!(res.matches.len(), 1);
    assert_eq!(res.files_skipped_oversize, 1);
    assert!(
        res.text.contains("skipped: 1 files over size cap"),
        "{}",
        res.text
    );
}

#[test]
fn only_files_of_the_requested_language_are_searched_and_results_are_sorted() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "z.rs", "fn z() {}\n");
    write(dir.path(), "a.rs", "fn a() {}\n");
    write(dir.path(), "m.py", "def m(): pass\n");
    let res = find_code(dir.path(), &pattern("rust", "fn $N() {}")).unwrap();
    let paths: Vec<_> = res.matches.iter().map(|m| m.path.as_str()).collect();
    assert_eq!(paths, vec!["a.rs", "z.rs"]);
    assert_eq!(res.files_scanned, 2);
}

#[test]
fn no_matches_text_is_explicit() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.rs", "fn a() {}\n");
    let res = find_code(dir.path(), &pattern("rust", "struct $N;")).unwrap();
    assert_eq!(res.text, "No matches found\n");
    assert_eq!(res.total_matches, 0);
}

#[test]
fn every_supported_language_matches_a_metavariable_pattern() {
    let cases: [(&str, &str, &str, &str); 7] = [
        ("python", "m.py", "print(1, 2)\n", "print($$$A)"),
        (
            "go",
            "m.go",
            "package m\nfunc f() { fmt.Println(1, 2) }\n",
            "func $F() { $$$B }",
        ),
        ("ruby", "m.rb", "puts 1\n", "puts $A"),
        (
            "typescript",
            "m.ts",
            "console.log(1, 2);\n",
            "console.log($$$A)",
        ),
        (
            "tsx",
            "m.tsx",
            "const a = <div>{console.log(1)}</div>;\n",
            "console.log($$$A)",
        ),
        (
            "javascript",
            "m.js",
            "console.log(1, 2);\n",
            "console.log($$$A)",
        ),
        (
            "rust",
            "m.rs",
            "fn f() { println!(\"x\"); }\n",
            "println!($$$A)",
        ),
    ];
    for (lang, file, src, pat) in cases {
        let dir = TempDir::new().unwrap();
        write(dir.path(), file, src);
        let res = find_code(dir.path(), &pattern(lang, pat)).unwrap();
        assert_eq!(res.total_matches, 1, "{lang}: {}", res.text);
    }
}

#[test]
fn language_aliases_are_accepted() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.rs", "fn a() {}\n");
    for alias in ["rust", "rs", "Rust"] {
        let res = find_code(dir.path(), &pattern(alias, "fn $N() {}")).unwrap();
        assert_eq!(res.total_matches, 1, "{alias}");
    }
}

#[test]
fn zero_max_results_and_tiny_budget_are_rejected_clearly() {
    let dir = TempDir::new().unwrap();
    let mut req = pattern("rust", "fn $N() {}");
    req.max_results = 0;
    assert!(matches!(
        find_code(dir.path(), &req).unwrap_err(),
        StructuralError::InvalidRequest { .. }
    ));
    let mut req = pattern("rust", "fn $N() {}");
    req.max_chars = 10;
    assert!(matches!(
        find_code(dir.path(), &req).unwrap_err(),
        StructuralError::InvalidRequest { .. }
    ));
}

#[test]
fn non_utf8_and_unreadable_files_do_not_abort_the_search() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("bin.rs"), [0xff, 0xfe, 0x00, 0x80]).unwrap();
    write(dir.path(), "ok.rs", "fn ok() {}\n");
    let res = find_code(dir.path(), &pattern("rust", "fn $N() {}")).unwrap();
    assert_eq!(res.matches.len(), 1);
    assert_eq!(res.files_unreadable, 1);
}

#[test]
fn go_call_pattern_needs_a_context_selector_like_ast_grep() {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "m.go",
        "package m\nfunc f() { fmt.Println(1, 2) }\n",
    );
    let yaml = "\
pattern:
  context: 'func t() { fmt.Println($$$A) }'
  selector: call_expression
";
    let res = find_code(dir.path(), &rule("go", yaml)).unwrap();
    assert_eq!(res.total_matches, 1, "{}", res.text);
    assert_eq!(res.matches[0].captures[0].text, "1, 2");
}

#[test]
fn blocks_are_separated_by_a_blank_line_and_single_line_headers_have_no_range() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.rs", "fn a() {}\nfn b() {\n    1;\n}\n");
    let res = find_code(dir.path(), &pattern("rust", "fn $N() { $$$B }")).unwrap();
    assert_eq!(
        res.text,
        "a.rs:1\nfn a() {}\n$N = a\n$$$B = (empty)\n\na.rs:2-4\nfn b() {\n    1;\n}\n$N = b\n$$$B = 1;\n"
    );
}

#[test]
fn full_rule_config_with_id_and_language_is_accepted_like_ast_grep_mcp() {
    let dir = TempDir::new().unwrap();
    write(dir.path(), "a.rs", "fn a() {}\n");
    let yaml =
        "id: find-fns\nlanguage: rust\nseverity: hint\nmessage: m\nrule:\n  kind: function_item\n";
    let res = find_code(dir.path(), &rule("rust", yaml)).unwrap();
    assert_eq!(res.total_matches, 1, "{}", res.text);

    let wrong = "id: x\nlanguage: python\nrule:\n  kind: function_item\n";
    let err = find_code(dir.path(), &rule("rust", wrong)).unwrap_err();
    assert!(
        matches!(err, StructuralError::InvalidRule { .. }),
        "{err:?}"
    );

    let unknown = "id: x\nlanguage: rust\nrule:\n  kind: function_item\nbogus: 1\n";
    let err = find_code(dir.path(), &rule("rust", unknown)).unwrap_err();
    assert!(err.to_string().contains("bogus"), "{err}");
}
