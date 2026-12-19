use super::*;

fn def(path: &str, name: &str, signature: &str, owner: Option<&str>) -> Definition {
    Definition {
        symbol: SymbolRecord {
            id: 1,
            file_id: 1,
            file_path: path.into(),
            name: name.into(),
            fqname: String::new(),
            kind: "function".into(),
            signature: signature.into(),
            start_line: 3,
            end_line: 9,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        },
        owner: owner.map(str::to_string),
    }
}

fn py(path: &str, name: &str, owner: Option<&str>) -> Definition {
    def(path, name, &format!("def {name}(x):"), owner)
}

fn rs(path: &str, name: &str, owner: Option<&str>) -> Definition {
    def(path, name, &format!("pub fn {name}()"), owner)
}

fn key(consumer: &str, dst: &str) -> RefKey {
    parse_ref_key(consumer, dst).unwrap_or_else(|| panic!("{dst} from {consumer} is a key"))
}

mod parsing {
    use super::*;

    #[test]
    fn an_absolute_python_import_names_a_module_and_a_symbol() {
        let k = key("app/main.py", "billing.core#charge");
        assert_eq!(k.lang, RefLang::Python);
        assert_eq!(k.module, ["billing", "core"]);
        assert_eq!((k.owner.as_deref(), k.name.as_str()), (None, "charge"));
        let k = key("app/main.py", "billing.core#Ledger.post");
        assert_eq!(k.owner.as_deref(), Some("Ledger"));
        assert_eq!(k.name, "post");
    }

    #[test]
    fn a_rust_path_names_the_crate_it_starts_with_and_a_type_before_the_function() {
        let k = key("src/a.rs", "ledger::billing::charge");
        assert_eq!(k.lang, RefLang::Rust);
        assert_eq!(k.module, ["ledger", "billing"]);
        assert_eq!(k.owner, None);
        let k = key("src/a.rs", "ledger::billing::Ledger::post");
        assert_eq!(k.module, ["ledger", "billing"]);
        assert_eq!(k.owner.as_deref(), Some("Ledger"));
        assert_eq!(k.name, "post");
        let k = key("src/a.rs", "ledger::charge");
        assert_eq!(k.module, ["ledger"], "a function at the crate root");
    }

    #[test]
    fn a_reference_without_a_module_qualifier_is_no_key() {
        for (consumer, dst) in [
            ("a.py", "new"),
            ("a.py", "self.get"),
            ("a.py", "Ledger.post"),
            ("a.rs", "new"),
            ("a.rs", "Ledger::new"),
            ("a.rs", "self.name"),
            ("a.rs", ".init"),
        ] {
            assert_eq!(parse_ref_key(consumer, dst), None, "{dst}");
        }
    }

    #[test]
    fn a_module_that_names_no_other_project_is_no_key() {
        for (consumer, dst) in [
            ("a.py", ".sibling#helper"),
            ("a.py", "..pkg.sibling#helper"),
            ("a.py", "json#loads"),
            ("a.py", "time#sleep"),
            ("a.py", "a.b#c.d.e"),
            ("a.rs", "crate::billing::charge"),
            ("a.rs", "self::billing::charge"),
            ("a.rs", "super::billing::charge"),
            ("a.rs", "std::fs::read"),
            ("a.rs", "core::mem::swap"),
            ("a.rs", "alloc::vec::Vec::new"),
            ("a.rs", "Self::billing::charge"),
            ("a.ts", "./billing#charge"),
            ("a.ts", "lodash#get"),
            ("a.go", "billing.core#charge"),
        ] {
            assert_eq!(parse_ref_key(consumer, dst), None, "{dst} from {consumer}");
        }
    }
}

mod acceptance {
    use super::*;

    #[test]
    fn a_python_module_matches_exactly_or_by_its_tail_when_it_has_two_parts() {
        let k = key("app/main.py", "billing.core#charge");
        assert_eq!(
            accept(&k, &py("billing/core.py", "charge", None)),
            Some(Tier::Exact)
        );
        assert_eq!(
            accept(&k, &py("billing/core/__init__.py", "charge", None)),
            Some(Tier::Exact)
        );
        assert_eq!(
            accept(&k, &py("packages/x/src/billing/core.py", "charge", None)),
            Some(Tier::Suffix)
        );
        assert_eq!(accept(&k, &py("billing/other.py", "charge", None)), None);
        assert_eq!(accept(&k, &py("core.py", "charge", None)), None);
        assert_eq!(
            accept(&k, &py("x/billing/other.py", "charge", None)),
            None,
            "a longer module that does not end with the written one"
        );
        assert_eq!(accept(&k, &py("billing/core.py", "refund", None)), None);
        assert_eq!(
            accept(&k, &py("evilbilling/core.py", "charge", None)),
            None,
            "a tail matches whole parts only"
        );
    }

    #[test]
    fn a_free_reference_never_binds_a_method_and_a_method_reference_needs_its_class() {
        let free = key("a.py", "billing.core#run");
        let method = key("a.py", "billing.core#Ledger.run");
        assert_eq!(
            accept(&free, &py("billing/core.py", "run", Some("Ledger"))),
            None
        );
        assert_eq!(accept(&method, &py("billing/core.py", "run", None)), None);
        assert_eq!(
            accept(&method, &py("billing/core.py", "run", Some("Other"))),
            None
        );
        assert_eq!(
            accept(&method, &py("billing/core.py", "run", Some("Ledger"))),
            Some(Tier::Exact)
        );
    }

    #[test]
    fn only_callable_and_type_symbols_are_a_target() {
        let k = key("a.py", "billing.core#charge");
        for (kind, accepted) in [
            ("function", true),
            ("class", true),
            ("route", false),
            ("table", false),
            ("impl", false),
        ] {
            let mut d = py("billing/core.py", "charge", None);
            d.symbol.kind = kind.into();
            assert_eq!(accept(&k, &d).is_some(), accepted, "{kind}");
        }
    }

    #[test]
    fn private_and_test_symbols_are_never_a_target() {
        let k = key("a.py", "billing.core#_helper");
        assert_eq!(accept(&k, &py("billing/core.py", "_helper", None)), None);
        let k = key("a.py", "billing.core#charge");
        let mut test = py("billing/core.py", "charge", None);
        test.symbol.is_test = true;
        assert_eq!(accept(&k, &test), None);
        let k = key("a.py", "billing.core#_Hidden.run");
        assert_eq!(
            accept(&k, &py("billing/core.py", "run", Some("_Hidden"))),
            None
        );
        let k = key("a.py", "billing.core#Ledger.__init__");
        assert_eq!(
            accept(&k, &py("billing/core.py", "__init__", Some("Ledger"))),
            None
        );
    }

    #[test]
    fn a_rust_path_needs_the_crate_name_and_the_whole_module_and_a_pub_item() {
        let k = key("src/a.rs", "ledger::billing::charge");
        let at = "crates/ledger/src/billing.rs";
        assert_eq!(accept(&k, &rs(at, "charge", None)), Some(Tier::Exact));
        assert_eq!(
            accept(&k, &rs("crates/other/src/billing.rs", "charge", None)),
            None,
            "another crate"
        );
        assert_eq!(
            accept(&k, &rs("crates/ledger/src/other.rs", "charge", None)),
            None,
            "another module"
        );
        assert_eq!(
            accept(&k, &rs("crates/ledger/src/x/billing.rs", "charge", None)),
            None,
            "a module that only ends the same way is another module in Rust"
        );
        assert_eq!(
            accept(&k, &rs("crates/ledger/tests/billing.rs", "charge", None)),
            None,
            "an integration test is a crate of its own"
        );
        assert_eq!(
            accept(&k, &def(at, "charge", "pub(crate) fn charge()", None)),
            None
        );
        assert_eq!(accept(&k, &def(at, "charge", "fn charge()", None)), None);
        assert_eq!(
            accept(&k, &py(at, "charge", None)),
            None,
            "not a Rust symbol"
        );
        let root = key("src/a.rs", "ledger::charge");
        assert_eq!(
            accept(&root, &rs("crates/ledger/tests/support.rs", "charge", None)),
            None,
            "an integration test is no module of the library, even at its root"
        );
        let root = key("src/a.rs", "ledger::charge");
        assert_eq!(
            accept(&root, &rs("crates/ledger/src/lib.rs", "charge", None)),
            Some(Tier::Exact)
        );
    }

    #[test]
    fn a_python_reference_never_binds_a_rust_definition_and_the_other_way_round() {
        let k = key("a.py", "billing.core#charge");
        assert_eq!(accept(&k, &rs("billing/core.rs", "charge", None)), None);
        let k = key("a.rs", "billing::core::charge");
        assert_eq!(
            accept(&k, &py("crates/billing/src/core.py", "charge", None)),
            None
        );
    }
}

mod settling {
    use super::*;

    fn at(repo: usize, d: Definition) -> (usize, Definition) {
        (repo, d)
    }

    #[test]
    fn one_matching_definition_is_the_link() {
        let k = key("a.py", "billing.core#charge");
        let found = settle(
            &k,
            &[
                at(1, py("billing/core.py", "charge", None)),
                at(1, py("billing/other.py", "charge", None)),
                at(2, py("x/y.py", "charge", None)),
            ],
        );
        assert!(
            matches!(
                &found,
                Settled::Linked {
                    repo: 1,
                    tier: Tier::Exact,
                    ..
                }
            ),
            "{found:?}"
        );
    }

    #[test]
    fn two_exact_definitions_are_ambiguous_and_name_their_repositories() {
        let k = key("a.py", "billing.core#charge");
        let found = settle(
            &k,
            &[
                at(2, py("billing/core.py", "charge", None)),
                at(1, py("billing/core.py", "charge", None)),
            ],
        );
        assert!(
            matches!(&found, Settled::Ambiguous { repos, definitions }
                if *repos == [1, 2] && *definitions == [(1, 1), (2, 1)]),
            "{found:?}"
        );
    }

    #[test]
    fn an_exact_definition_wins_over_tail_matches() {
        let k = key("a.py", "billing.core#charge");
        let found = settle(
            &k,
            &[
                at(1, py("billing/core.py", "charge", None)),
                at(2, py("vendor/billing/core.py", "charge", None)),
                at(2, py("other/billing/core.py", "charge", None)),
            ],
        );
        assert!(
            matches!(found, Settled::Linked { repo: 1, .. }),
            "{found:?}"
        );
    }

    #[test]
    fn two_tail_matches_are_ambiguous_and_one_is_linked_with_the_weaker_tier() {
        let k = key("a.py", "billing.core#charge");
        let two = settle(
            &k,
            &[
                at(1, py("a/billing/core.py", "charge", None)),
                at(2, py("b/billing/core.py", "charge", None)),
            ],
        );
        assert!(
            matches!(&two, Settled::Ambiguous { repos, .. } if *repos == [1, 2]),
            "{two:?}"
        );
        let one = settle(&k, &[at(1, py("a/billing/core.py", "charge", None))]);
        assert!(
            matches!(
                one,
                Settled::Linked {
                    tier: Tier::Suffix,
                    ..
                }
            ),
            "{one:?}"
        );
    }

    #[test]
    fn the_same_definition_listed_twice_is_one_definition() {
        let k = key("a.py", "billing.core#charge");
        let d = py("billing/core.py", "charge", None);
        let found = settle(&k, &[at(1, d.clone()), at(1, d)]);
        assert!(
            matches!(found, Settled::Linked { repo: 1, .. }),
            "{found:?}"
        );
    }

    #[test]
    fn nothing_matching_is_unmatched() {
        let k = key("a.py", "billing.core#charge");
        assert!(matches!(
            settle(&k, &[at(1, py("billing/other.py", "charge", None))]),
            Settled::Unmatched
        ));
        assert!(matches!(settle(&k, &[]), Settled::Unmatched));
    }
}

mod narrowing {
    use super::*;

    #[test]
    fn a_path_is_in_the_module_a_key_names_before_any_owner_is_known() {
        let k = key("a.py", "billing.core#charge");
        assert!(module_matches(&k, "billing/core.py"));
        assert!(module_matches(&k, "x/billing/core.py"));
        assert!(!module_matches(&k, "billing/other.py"));
        assert!(!module_matches(&k, "billing/core.rs"));
    }

    #[test]
    fn a_method_belongs_to_the_class_whose_lines_contain_it() {
        let mut class = py("billing/core.py", "Ledger", None).symbol;
        class.kind = "class".into();
        class.id = 1;
        class.start_line = 1;
        class.end_line = 10;
        let mut method = py("billing/core.py", "post", None).symbol;
        method.id = 2;
        method.start_line = 3;
        method.end_line = 5;
        let mut free = py("billing/core.py", "charge", None).symbol;
        free.id = 3;
        free.start_line = 12;
        free.end_line = 14;
        let found = owners(&[class, method, free]);
        assert_eq!(found.get(&2).map(String::as_str), Some("Ledger"));
        assert_eq!(found.get(&3), None);
        assert_eq!(found.get(&1), None);
    }
}

mod reverse {
    use super::*;

    #[test]
    fn the_hints_that_would_reach_a_python_definition_are_its_module_tails() {
        let d = py("packages/core/src/billing/core.py", "charge", None);
        let targets = reference_targets(&d.symbol, None);
        assert_eq!(
            targets,
            [
                "packages.core.src.billing.core#charge",
                "core.src.billing.core#charge",
                "src.billing.core#charge",
                "billing.core#charge"
            ]
        );
        let m = reference_targets(
            &py("billing/core.py", "post", Some("Ledger")).symbol,
            Some("Ledger"),
        );
        assert_eq!(m, ["billing.core#Ledger.post"]);
    }

    #[test]
    fn the_hint_that_reaches_a_rust_definition_names_its_crate_module_and_type() {
        let d = rs("crates/ledger/src/billing.rs", "charge", None);
        assert_eq!(
            reference_targets(&d.symbol, None),
            ["ledger::billing::charge"]
        );
        let m = rs("crates/ledger/src/lib.rs", "post", Some("Ledger"));
        assert_eq!(
            reference_targets(&m.symbol, Some("Ledger")),
            ["ledger::Ledger::post"]
        );
    }

    #[test]
    fn nothing_reaches_a_symbol_no_reference_can_accept() {
        assert!(reference_targets(&py("billing/core.py", "_h", None).symbol, None).is_empty());
        assert!(reference_targets(&py("core.py", "charge", None).symbol, None).is_empty());
        assert!(
            reference_targets(&def("src/lib.rs", "f", "pub fn f()", None).symbol, None).is_empty(),
            "a crate named by its directory only"
        );
        let mut test = py("billing/core.py", "charge", None);
        test.symbol.is_test = true;
        assert!(reference_targets(&test.symbol, None).is_empty());
        assert!(
            reference_targets(
                &rs("crates/ledger/tests/billing.rs", "charge", None).symbol,
                None
            )
            .is_empty()
        );
    }

    /// The reverse lookup and the forward match are one relation: every hint the first offers
    /// is accepted by the second for the same definition.
    #[test]
    fn every_target_offered_for_a_definition_is_accepted_for_it() {
        for d in [
            py("packages/core/src/billing/core.py", "charge", None),
            py("billing/core/__init__.py", "post", Some("Ledger")),
            rs("crates/ledger/src/billing/mod.rs", "charge", None),
            rs("crates/ledger/src/lib.rs", "post", Some("Ledger")),
        ] {
            let consumer = if d.symbol.file_path.ends_with(".py") {
                "x.py"
            } else {
                "x.rs"
            };
            let targets = reference_targets(&d.symbol, d.owner.as_deref());
            assert!(!targets.is_empty(), "{:?}", d.symbol.file_path);
            for t in targets {
                let k = key(consumer, &t);
                assert!(
                    accept(&k, &d).is_some(),
                    "{t} must reach {}",
                    d.symbol.file_path
                );
            }
        }
    }
}
