use sch_structural::{DumpFormat, StructuralError, dump_syntax_tree, test_rule};

#[test]
fn ast_dump_lists_named_nodes_with_fields_and_zero_based_points() {
    let out = dump_syntax_tree("rust", "fn a() {}\n", DumpFormat::Ast).unwrap();
    assert!(out.starts_with("source_file (0,0)-(1,0)\n"), "{out}");
    assert!(out.contains("\n  function_item (0,0)-(0,9)\n"), "{out}");
    assert!(
        out.contains("\n    name: identifier (0,3)-(0,4)\n"),
        "{out}"
    );
    assert!(out.contains("\n    body: block (0,7)-(0,9)\n"), "{out}");
    assert!(
        !out.contains("\n    fn "),
        "ast mode hides anonymous tokens: {out}"
    );
}

#[test]
fn cst_dump_includes_anonymous_tokens_and_is_the_default() {
    let out = dump_syntax_tree("rust", "fn a() {}\n", DumpFormat::default()).unwrap();
    assert_eq!(DumpFormat::default(), DumpFormat::Cst);
    assert!(out.contains("\n    fn (0,0)-(0,2)\n"), "{out}");
    assert!(out.contains("\n      ( (0,4)-(0,5)\n"), "{out}");
}

#[test]
fn dump_marks_error_and_missing_nodes() {
    let out = dump_syntax_tree("python", "def (:\n", DumpFormat::Ast).unwrap();
    assert!(out.contains("ERROR"), "{out}");
    let out = dump_syntax_tree("javascript", "function f() {", DumpFormat::Cst).unwrap();
    assert!(out.contains("MISSING }"), "{out}");
}

#[test]
fn dump_rejects_unknown_language_and_oversized_code() {
    let err = dump_syntax_tree("cobol", "x", DumpFormat::Ast).unwrap_err();
    assert!(matches!(err, StructuralError::UnsupportedLanguage { .. }));
    let big = "a".repeat(sch_structural::MAX_SNIPPET_BYTES + 1);
    let err = dump_syntax_tree("rust", &big, DumpFormat::Ast).unwrap_err();
    assert!(matches!(err, StructuralError::InvalidRequest { .. }));
}

#[test]
fn pattern_dump_shows_how_metavariables_are_interpreted() {
    let out = dump_syntax_tree("rust", "Some($A)", DumpFormat::Pattern).unwrap();
    assert!(out.contains("MetaVar $A"), "{out}");
    assert!(out.contains("call_expression"), "{out}");
    let multi = dump_syntax_tree("rust", "foo($$$ARGS)", DumpFormat::Pattern).unwrap();
    assert!(multi.contains("MetaVar $$$ARGS"), "{multi}");
    let err = dump_syntax_tree("rust", "  ", DumpFormat::Pattern).unwrap_err();
    assert!(
        matches!(err, StructuralError::InvalidPattern { .. }),
        "{err:?}"
    );
}

#[test]
fn test_rule_reports_matches_with_captures_in_a_snippet() {
    let code = "fn a(x: i32) {}\nfn b() {}\n";
    let rule = "pattern: fn $N($$$A) {}\n";
    let res = test_rule("rust", code, rule).unwrap();
    assert_eq!(res.matches.len(), 2);
    assert_eq!(res.matches[0].path, "<snippet>");
    assert_eq!(res.matches[0].captures[0].name, "N");
    assert!(res.text.starts_with("<snippet>:1\n"), "{}", res.text);
}

#[test]
fn test_rule_without_match_returns_the_stop_by_hint() {
    let res = test_rule("rust", "fn a() {}\n", "pattern: struct $N;\n").unwrap();
    assert!(res.matches.is_empty());
    assert!(
        res.text.contains("Try adding `stopBy: end`"),
        "{}",
        res.text
    );
    let err = test_rule("rust", "fn a() {}\n", "kind: nope_kind\n").unwrap_err();
    assert!(
        matches!(err, StructuralError::InvalidRule { .. }),
        "{err:?}"
    );
}

#[test]
fn test_rule_accepts_a_full_rule_config_with_constraints() {
    let rule = "\
id: t
language: rust
rule:
  pattern: $F()
constraints:
  F:
    regex: '^foo'
";
    let res = test_rule("rust", "fn t() { foo(); bar(); }\n", rule).unwrap();
    assert_eq!(res.matches.len(), 1, "{}", res.text);
}
