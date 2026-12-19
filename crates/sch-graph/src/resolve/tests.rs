use super::*;
use sch_core::EdgeKind;

fn sym(id: i64, file: &str, name: &str, kind: &str, start: u32, end: u32) -> SymbolRecord {
    SymbolRecord {
        id,
        file_id: 1,
        file_path: file.to_string(),
        name: name.to_string(),
        fqname: format!("{file}::{name}"),
        kind: kind.to_string(),
        signature: String::new(),
        start_line: start,
        end_line: end,
        byte_start: 0,
        byte_end: 0,
        parent_id: None,
        is_test: false,
        deprioritize_weight: 1.0,
    }
}

fn func(id: i64, file: &str, name: &str, start: u32, end: u32) -> SymbolRecord {
    sym(id, file, name, "function", start, end)
}

fn hint(file: &str, src: &str, dst: &str) -> StoredEdgeHint {
    StoredEdgeHint {
        file_path: file.to_string(),
        src_name: src.to_string(),
        dst_name: dst.to_string(),
        kind: EdgeKind::Calls,
    }
}

/// The `(dst_id, confidence)` pairs one hint resolves to, sorted by destination.
fn resolve(symbols: &[SymbolRecord], h: StoredEdgeHint) -> Vec<(i64, f64)> {
    let index = ResolutionIndex::build(symbols);
    let mut out = Vec::new();
    index.resolve(&h, &mut out);
    let mut pairs: Vec<(i64, f64)> = out.iter().map(|e| (e.dst_id, e.confidence)).collect();
    pairs.sort_by_key(|p| p.0);
    pairs
}

fn dsts(pairs: &[(i64, f64)]) -> Vec<i64> {
    pairs.iter().map(|p| p.0).collect()
}

fn is_pinned(conf: f64) -> bool {
    conf >= 0.95
}

// ---- Rust ---------------------------------------------------------------------------

/// The reported case: the module is checked out several times, each copy has its own caller.
fn omnia_like() -> Vec<SymbolRecord> {
    let mut v = Vec::new();
    for (n, root) in ["a/omnia-bin", "b/omnia-bin", "c/omnia-bin"]
        .iter()
        .enumerate()
    {
        let base = (n as i64 + 1) * 100;
        v.push(func(
            base + 1,
            &format!("{root}/src/policy.rs"),
            "validate",
            1,
            9,
        ));
        v.push(func(
            base + 2,
            &format!("{root}/src/manager.rs"),
            "digest",
            1,
            5,
        ));
    }
    v
}

#[test]
fn crate_qualified_path_binds_the_copy_in_the_callers_crate() {
    let syms = omnia_like();
    for (root, want) in [("a", 101), ("b", 201), ("c", 301)] {
        let file = format!("{root}/omnia-bin/src/manager.rs");
        let got = resolve(&syms, hint(&file, "digest", "crate::policy::validate"));
        assert_eq!(dsts(&got), vec![want], "{root}: {got:?}");
        assert!(is_pinned(got[0].1));
    }
}

#[test]
fn crate_path_needs_the_exact_module_not_any_file_of_that_name() {
    let syms = vec![
        func(1, "k/src/lib.rs", "run", 1, 3),
        func(2, "k/src/a/util.rs", "f", 1, 3),
        func(3, "k/src/b/util.rs", "f", 1, 3),
    ];
    let got = resolve(&syms, hint("k/src/lib.rs", "run", "crate::a::util::f"));
    assert_eq!(dsts(&got), vec![2]);
    assert!(is_pinned(got[0].1));
    // `crate::util::f` names neither (`util` is not a child of the root).
    assert!(resolve(&syms, hint("k/src/lib.rs", "run", "crate::util::f")).is_empty());
}

#[test]
fn a_module_qualifier_matching_several_files_lists_every_candidate_as_ambiguous() {
    let syms = vec![
        func(1, "k/src/lib.rs", "run", 1, 3),
        func(2, "k/src/a/util.rs", "f", 1, 3),
        func(3, "k/src/b/util.rs", "f", 1, 3),
    ];
    let got = resolve(&syms, hint("k/src/lib.rs", "run", "util::f"));
    assert_eq!(dsts(&got), vec![2, 3], "{got:?}");
    assert!(got.iter().all(|p| !is_pinned(p.1)), "{got:?}");
}

#[test]
fn a_sibling_module_beats_a_suffix_match_elsewhere() {
    let syms = vec![
        func(1, "k/src/m/mod.rs", "run", 1, 3),
        func(2, "k/src/m/util.rs", "f", 1, 3),
        func(3, "k/src/other/util.rs", "f", 1, 3),
    ];
    let got = resolve(&syms, hint("k/src/m/mod.rs", "run", "util::f"));
    assert_eq!(dsts(&got), vec![2], "{got:?}");
}

#[test]
fn self_and_super_walk_the_module_tree() {
    let syms = vec![
        func(1, "k/src/a/b.rs", "run", 1, 3),
        func(2, "k/src/a/b.rs", "local", 5, 7),
        func(3, "k/src/a/mod.rs", "up", 1, 3),
        func(4, "k/src/a/c.rs", "up", 1, 3),
        func(5, "k/src/a/b/deep.rs", "g", 1, 3),
    ];
    let h = |dst: &str| hint("k/src/a/b.rs", "run", dst);
    assert_eq!(dsts(&resolve(&syms, h("super::up"))), vec![3]);
    assert_eq!(dsts(&resolve(&syms, h("self::deep::g"))), vec![5]);
    assert_eq!(dsts(&resolve(&syms, h("self::local"))), vec![2]);
}

#[test]
fn a_path_through_a_renamed_module_binds_the_one_definition_in_its_crate_as_inferred() {
    let syms = vec![
        func(1, "k/src/cli_tests.rs", "check", 1, 3),
        func(2, "k/src/cli.rs", "candidates", 1, 3),
        func(3, "k/src/main.rs", "usage", 1, 3),
        func(4, "j/src/cli.rs", "candidates", 1, 3),
        func(5, "k/src/a.rs", "twin", 1, 3),
        func(6, "k/src/b.rs", "twin", 1, 3),
    ];
    // `#[path]` test module: `super::` is cli.rs, not the file tree's parent.
    let got = resolve(
        &syms,
        hint("k/src/cli_tests.rs", "check", "super::candidates"),
    );
    assert_eq!(dsts(&got), vec![2]);
    assert!(!is_pinned(got[0].1), "{got:?}");
    // Re-exported through another module name: still this crate's only `usage`.
    assert_eq!(
        dsts(&resolve(
            &syms,
            hint("k/src/cli.rs", "candidates", "crate::ui::usage")
        )),
        vec![3]
    );
    // Two definitions in the crate: not guessed between.
    assert!(resolve(&syms, hint("k/src/cli.rs", "candidates", "crate::ui::twin")).is_empty());
    // Another crate's definition never answers a `crate::` path.
    assert!(
        resolve(
            &syms,
            hint("j/src/cli.rs", "candidates", "crate::ui::usage")
        )
        .is_empty()
    );
}

#[test]
fn std_and_unknown_paths_never_bind_a_same_named_local_module() {
    let syms = vec![
        func(1, "k/src/lib.rs", "run", 1, 3),
        func(2, "k/src/fs.rs", "read", 1, 3),
        func(3, "k/src/lib.rs", "new", 5, 9),
    ];
    assert!(resolve(&syms, hint("k/src/lib.rs", "run", "std::fs::read")).is_empty());
    assert!(resolve(&syms, hint("k/src/lib.rs", "run", "Vec::new")).is_empty());
    assert!(resolve(&syms, hint("k/src/lib.rs", "run", "serde_json::from_str")).is_empty());
}

#[test]
fn a_path_never_resolves_to_a_method_and_a_type_path_only_to_its_members() {
    let syms = vec![
        func(1, "k/src/lib.rs", "run", 1, 3),
        sym(2, "k/src/lib.rs", "Foo", "impl", 10, 20),
        func(3, "k/src/lib.rs", "build", 11, 13),
        sym(4, "k/src/lib.rs", "Bar", "impl", 30, 40),
        func(5, "k/src/lib.rs", "build", 31, 33),
    ];
    // `lib::build` is a module path: the methods are not module items.
    assert!(resolve(&syms, hint("k/src/lib.rs", "run", "lib::build")).is_empty());
    let got = resolve(&syms, hint("k/src/lib.rs", "run", "Foo::build"));
    assert_eq!(dsts(&got), vec![3]);
    assert!(is_pinned(got[0].1));
}

#[test]
fn self_path_binds_the_enclosing_impl_even_when_another_type_has_the_name() {
    let syms = vec![
        sym(1, "k/src/lib.rs", "Foo", "impl", 1, 20),
        func(2, "k/src/lib.rs", "run", 2, 6),
        func(3, "k/src/lib.rs", "new", 7, 9),
        sym(4, "k/src/lib.rs", "Bar", "impl", 30, 40),
        func(5, "k/src/lib.rs", "new", 31, 33),
    ];
    let got = resolve(&syms, hint("k/src/lib.rs", "run", "Self::new"));
    assert_eq!(dsts(&got), vec![3]);
    let got = resolve(&syms, hint("k/src/lib.rs", "run", "self.new"));
    assert_eq!(dsts(&got), vec![3]);
}

#[test]
fn the_type_in_another_file_of_the_crate_is_found_by_its_owner() {
    let syms = vec![
        func(1, "k/src/lib.rs", "run", 1, 3),
        sym(2, "k/src/model.rs", "Mode", "impl", 1, 10),
        func(3, "k/src/model.rs", "parse", 2, 4),
        sym(4, "j/src/model.rs", "Mode", "impl", 1, 10),
        func(5, "j/src/model.rs", "parse", 2, 4),
    ];
    let got = resolve(
        &syms,
        hint("k/src/lib.rs", "run", "crate::model::Mode::parse"),
    );
    assert_eq!(dsts(&got), vec![3]);
    // The other crate's `Mode` is not reachable without naming that crate.
    let got = resolve(&syms, hint("k/src/lib.rs", "run", "Mode::parse"));
    assert_eq!(dsts(&got), vec![3]);
}

#[test]
fn a_workspace_crate_is_reached_by_its_name() {
    let syms = vec![
        func(1, "app/src/main.rs", "run", 1, 3),
        func(2, "shared/omnia-core/src/cfg.rs", "load", 1, 3),
        func(3, "app/src/cfg.rs", "load", 1, 3),
    ];
    let got = resolve(
        &syms,
        hint("app/src/main.rs", "run", "omnia_core::cfg::load"),
    );
    assert_eq!(dsts(&got), vec![2], "{got:?}");
}

#[test]
fn super_inside_an_inline_test_module_finds_the_item_of_the_same_file() {
    let syms = vec![
        func(1, "k/src/a.rs", "helper", 1, 3),
        func(2, "k/src/a.rs", "check", 10, 12),
        func(3, "k/src/lib.rs", "helper", 1, 3),
    ];
    let got = resolve(&syms, hint("k/src/a.rs", "check", "super::helper"));
    // The parent module's item and the file's own item are both readings of `super::`.
    assert_eq!(dsts(&got), vec![1, 3]);
}

// ---- Bare names and unknown receivers ----------------------------------------------

#[test]
fn a_bare_call_binds_a_free_function_and_never_a_method() {
    let syms = vec![
        func(1, "a.py", "run", 1, 3),
        sym(2, "b.py", "K", "class", 1, 10),
        func(3, "b.py", "go", 2, 4),
        func(4, "c.py", "go", 1, 3),
    ];
    let got = resolve(&syms, hint("a.py", "run", "go"));
    assert_eq!(dsts(&got), vec![4]);
}

#[test]
fn a_method_on_an_unknown_receiver_is_inferred_and_only_among_methods() {
    let syms = vec![
        func(1, "a.py", "run", 1, 3),
        sym(2, "b.py", "K", "class", 1, 10),
        func(3, "b.py", "go", 2, 4),
        func(4, "c.py", "go", 1, 3),
    ];
    let got = resolve(&syms, hint("a.py", "run", ".go"));
    assert_eq!(dsts(&got), vec![3]);
    assert!(!is_pinned(got[0].1), "never extracted-grade: {got:?}");
}

#[test]
fn a_method_name_several_types_define_is_not_guessed_on_an_unknown_receiver() {
    let syms = vec![
        func(1, "a.py", "run", 1, 3),
        sym(2, "b.py", "K", "class", 1, 10),
        func(3, "b.py", "go", 2, 4),
        sym(4, "c.py", "L", "class", 1, 10),
        func(5, "c.py", "go", 2, 4),
    ];
    assert!(resolve(&syms, hint("a.py", "run", ".go")).is_empty());
}

#[test]
fn an_unknown_receiver_method_stays_in_its_crate_and_out_of_test_helpers() {
    let syms = vec![
        func(1, "k/src/lib.rs", "run", 1, 3),
        sym(2, "j/src/other.rs", "Far", "impl", 1, 10),
        func(3, "j/src/other.rs", "output", 2, 4),
        sym(4, "k/src/ext_tests.rs", "Ext", "impl", 1, 10),
        func(5, "k/src/ext_tests.rs", "unwrap", 2, 4),
        sym(6, "k/src/near.rs", "Near", "impl", 1, 10),
        func(7, "k/src/near.rs", "step", 2, 4),
    ];
    let h = |dst: &str| hint("k/src/lib.rs", "run", dst);
    assert!(resolve(&syms, h(".output")).is_empty(), "another crate");
    assert!(resolve(&syms, h(".unwrap")).is_empty(), "a test helper");
    assert_eq!(dsts(&resolve(&syms, h(".step"))), vec![7]);
}

#[test]
fn a_same_file_method_does_not_win_over_other_methods_of_the_name() {
    let syms = vec![
        func(1, "k/src/a.rs", "run", 1, 3),
        sym(2, "k/src/a.rs", "Fake", "impl", 10, 20),
        func(3, "k/src/a.rs", "translate", 11, 13),
        sym(4, "k/src/real.rs", "Router", "impl", 1, 10),
        func(5, "k/src/real.rs", "translate", 2, 4),
    ];
    assert!(resolve(&syms, hint("k/src/a.rs", "run", ".translate")).is_empty());
}

// ---- Python -------------------------------------------------------------------------

#[test]
fn python_self_binds_the_enclosing_class_only() {
    let syms = vec![
        sym(1, "a.py", "K", "class", 1, 10),
        func(2, "a.py", "run", 2, 4),
        func(3, "a.py", "step", 5, 8),
        sym(4, "b.py", "Other", "class", 1, 10),
        func(5, "b.py", "step", 2, 4),
    ];
    assert_eq!(
        dsts(&resolve(&syms, hint("a.py", "run", "self.step"))),
        vec![3]
    );
    // The method is not on this class: no edge, the other class's `step` is not a guess.
    assert!(resolve(&syms, hint("a.py", "run", "self.missing")).is_empty());
}

#[test]
fn python_import_spec_resolves_through_the_module_file() {
    let syms = vec![
        func(1, "app/main.py", "run", 1, 3),
        func(2, "app/util/text.py", "clean", 1, 3),
        func(3, "other/text.py", "clean", 1, 3),
        func(4, "app/util/__init__.py", "init_only", 1, 3),
    ];
    let got = resolve(&syms, hint("app/main.py", "run", "app.util.text#clean"));
    assert_eq!(dsts(&got), vec![2]);
    assert!(is_pinned(got[0].1));
    let got = resolve(&syms, hint("app/main.py", "run", "app.util#init_only"));
    assert_eq!(dsts(&got), vec![4]);
    // An external module of the same leaf name is not a project module.
    assert!(resolve(&syms, hint("app/main.py", "run", "os.path#clean")).is_empty());
}

#[test]
fn python_relative_import_is_relative_to_the_callers_package() {
    let syms = vec![
        func(1, "pkg/sub/a.py", "run", 1, 3),
        func(2, "pkg/sub/helpers.py", "h", 1, 3),
        func(3, "pkg/helpers.py", "h", 1, 3),
        func(4, "other/helpers.py", "h", 1, 3),
    ];
    assert_eq!(
        dsts(&resolve(&syms, hint("pkg/sub/a.py", "run", ".helpers#h"))),
        vec![2]
    );
    assert_eq!(
        dsts(&resolve(&syms, hint("pkg/sub/a.py", "run", "..helpers#h"))),
        vec![3]
    );
}

#[test]
fn python_module_copied_twice_resolves_to_the_nearest_copy() {
    let syms = vec![
        func(1, "x/app/main.py", "run", 1, 3),
        func(2, "x/app/text.py", "clean", 1, 3),
        func(3, "y/app/text.py", "clean", 1, 3),
    ];
    let got = resolve(&syms, hint("x/app/main.py", "run", "app.text#clean"));
    assert_eq!(dsts(&got), vec![2], "{got:?}");
}

#[test]
fn python_class_method_through_an_import() {
    let syms = vec![
        func(1, "a.py", "run", 1, 3),
        sym(2, "m.py", "Cls", "class", 1, 10),
        func(3, "m.py", "make", 2, 4),
        sym(4, "n.py", "Cls", "class", 1, 10),
        func(5, "n.py", "make", 2, 4),
    ];
    assert_eq!(
        dsts(&resolve(&syms, hint("a.py", "run", "m#Cls.make"))),
        vec![3]
    );
}

// ---- TypeScript / JavaScript ----------------------------------------------------------

#[test]
fn ts_relative_specifier_resolves_with_extension_and_index_probing() {
    let syms = vec![
        func(1, "src/app/main.ts", "run", 1, 3),
        func(2, "src/app/x.ts", "a", 1, 3),
        func(3, "src/lib/index.ts", "b", 1, 3),
        func(4, "src/lib/b.ts", "b", 1, 3),
        func(5, "src/other/x.ts", "a", 1, 3),
    ];
    let h = |dst: &str| hint("src/app/main.ts", "run", dst);
    assert_eq!(dsts(&resolve(&syms, h("./x#a"))), vec![2]);
    assert_eq!(dsts(&resolve(&syms, h("./x.js#a"))), vec![2]);
    assert_eq!(dsts(&resolve(&syms, h("../lib#b"))), vec![3]);
    assert_eq!(dsts(&resolve(&syms, h("../lib/b#b"))), vec![4]);
    // A bare package specifier is external.
    assert!(resolve(&syms, h("lodash#a")).is_empty());
}

#[test]
fn ts_this_and_static_owner_calls() {
    let syms = vec![
        sym(1, "a.ts", "Svc", "class", 1, 20),
        func(2, "a.ts", "run", 2, 5),
        func(3, "a.ts", "step", 6, 9),
        sym(4, "b.ts", "Svc", "class", 1, 20),
        func(5, "b.ts", "create", 2, 5),
    ];
    assert_eq!(
        dsts(&resolve(&syms, hint("a.ts", "run", "self.step"))),
        vec![3]
    );
    let got = resolve(&syms, hint("a.ts", "run", "Svc.create"));
    assert_eq!(dsts(&got), vec![5]);
    assert!(resolve(&syms, hint("a.ts", "run", "Math.max")).is_empty());
}

#[test]
fn ts_namespace_member_call_through_an_import() {
    let syms = vec![
        func(1, "src/a.ts", "run", 1, 3),
        func(2, "src/util/str.ts", "trim", 1, 3),
    ];
    assert_eq!(
        dsts(&resolve(&syms, hint("src/a.ts", "run", "./util/str#trim"))),
        vec![2]
    );
}

// ---- Other languages keep the name-based rules ----------------------------------------

#[test]
fn other_languages_keep_the_legacy_name_rules() {
    let syms = vec![
        func(1, "a.rb", "run", 1, 3),
        func(2, "util.rb", "fmt", 1, 3),
        func(3, "other.rb", "fmt", 1, 3),
    ];
    // module-qualified: the module whose file stem matches
    assert_eq!(
        dsts(&resolve(&syms, hint("a.rb", "run", "util::fmt"))),
        vec![2]
    );
    // bare: both candidates, inferred
    let got = resolve(&syms, hint("a.rb", "run", "fmt"));
    assert_eq!(dsts(&got), vec![2, 3]);
}

#[test]
fn route_hints_keep_their_own_encoding_and_never_bind_by_spec() {
    let syms = vec![
        func(1, "a.py", "route_fn", 1, 3),
        func(2, "views.py", "index", 1, 3),
    ];
    let mut h = hint("a.py", "route_fn", "flask:views#index");
    h.kind = EdgeKind::Route;
    assert!(resolve(&syms, h).is_empty());
}

#[test]
fn a_bare_rust_name_of_another_file_stays_in_the_callers_crate() {
    let syms = vec![
        func(1, "k/src/a.rs", "run", 1, 3),
        func(2, "j/src/b.rs", "helper", 1, 3),
        func(3, "k/src/c.rs", "shared", 1, 3),
    ];
    assert!(resolve(&syms, hint("k/src/a.rs", "run", "helper")).is_empty());
    assert_eq!(
        dsts(&resolve(&syms, hint("k/src/a.rs", "run", "shared"))),
        vec![3]
    );
}
