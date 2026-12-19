//! Call-target extraction for the languages whose imports the graph resolves: Rust, Python,
//! TypeScript and JavaScript. A call keeps the qualifier it was written with, with the file's
//! own import aliases already expanded, in the grammar `sch_core::calls` defines.
//!
//! Ported from: Graphify `parse_python_import_aliases` (symbol_resolution.py:148) for the
//! per-file alias map; codegraph `resolution/name-matcher.ts` use-tree flattening (:11776) for
//! Rust `use` bindings; Auryn `ingestors/typescript/file_parser.py:818` for `import {a as b}`.
//! A name two imports bind differently is dropped (never guessed). A method call on a
//! receiver whose type is not lexically known (`x.f()`) yields no hint: the name alone does
//! not say which type's `f` it is (Graphify ARCHITECTURE.md:418-440).

use sch_core::calls::{IMPORT_SEP, is_self_receiver};
use std::collections::HashMap;
use tree_sitter::Node;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Binding {
    /// An alias that names a module (`import a.b as m`, `import * as ns from './x'`).
    Module(String),
    /// An alias that names one symbol of a module (`from x import y as z`, `import {y as z}`).
    Symbol { module: String, name: String },
    /// A Rust `use` alias and the full path it names.
    RustPath(String),
    /// Bound to two different things in one file.
    Conflict,
}

/// The aliases a file's imports bind.
#[derive(Debug, Default)]
pub(crate) struct ImportMap {
    bindings: HashMap<String, Binding>,
}

impl ImportMap {
    fn bind(&mut self, alias: &str, binding: Binding) {
        if alias.is_empty() || alias == "_" {
            return;
        }
        match self.bindings.get(alias) {
            Some(old) if *old != binding => {
                self.bindings.insert(alias.to_string(), Binding::Conflict);
            }
            Some(_) => {}
            None => {
                self.bindings.insert(alias.to_string(), binding);
            }
        }
    }

    fn get(&self, alias: &str) -> Option<&Binding> {
        self.bindings
            .get(alias)
            .filter(|b| !matches!(b, Binding::Conflict))
    }
}

/// Languages this module extracts call targets for.
pub(crate) fn handles(lang: &str) -> bool {
    matches!(
        lang,
        "rust" | "python" | "typescript" | "tsx" | "javascript" | "jsx"
    )
}

fn text<'a>(node: Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    node.utf8_text(src).ok().map(str::trim)
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
}

fn is_capitalized(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}

pub(crate) fn collect_imports(lang: &str, root: Node<'_>, src: &[u8]) -> ImportMap {
    let mut map = ImportMap::default();
    match lang {
        "rust" => visit(root, &mut |n| rust_use_declaration(n, src, &mut map)),
        "python" => visit(root, &mut |n| python_import(n, src, &mut map)),
        "typescript" | "tsx" | "javascript" | "jsx" => {
            visit(root, &mut |n| script_import(n, src, &mut map))
        }
        _ => {}
    }
    map
}

fn visit(node: Node<'_>, f: &mut impl FnMut(Node<'_>)) {
    f(node);
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit(child, f);
    }
}

// ---- Rust -------------------------------------------------------------------------------

fn rust_path_segments(node: Node<'_>, src: &[u8]) -> Option<Vec<String>> {
    match node.kind() {
        "scoped_identifier" => {
            let mut segs = match node.child_by_field_name("path") {
                Some(path) => rust_path_segments(path, src)?,
                None => Vec::new(),
            };
            segs.push(text(node.child_by_field_name("name")?, src)?.to_string());
            Some(segs)
        }
        "identifier" | "type_identifier" | "crate" | "self" | "super" => {
            Some(vec![text(node, src)?.to_string()])
        }
        _ => None,
    }
}

fn rust_use_declaration(node: Node<'_>, src: &[u8], map: &mut ImportMap) {
    if node.kind() != "use_declaration" {
        return;
    }
    if let Some(arg) = node.child_by_field_name("argument") {
        rust_use_tree(arg, &mut Vec::new(), src, map);
    }
}

fn rust_use_tree(node: Node<'_>, prefix: &mut Vec<String>, src: &[u8], map: &mut ImportMap) {
    match node.kind() {
        "identifier" | "type_identifier" => {
            if let Some(name) = text(node, src) {
                let full = prefix.iter().map(String::as_str).chain([name]);
                map.bind(name, Binding::RustPath(full.collect::<Vec<_>>().join("::")));
            }
        }
        "self" => {
            if let Some(last) = prefix.last() {
                let alias = last.clone();
                map.bind(&alias, Binding::RustPath(prefix.join("::")));
            }
        }
        "scoped_identifier" => {
            if let Some(segs) = rust_path_segments(node, src)
                && let Some(alias) = segs.last().cloned()
            {
                let full: Vec<&str> = prefix.iter().chain(&segs).map(String::as_str).collect();
                map.bind(&alias, Binding::RustPath(full.join("::")));
            }
        }
        "use_as_clause" => {
            let (Some(path), Some(alias)) = (
                node.child_by_field_name("path"),
                node.child_by_field_name("alias").and_then(|a| text(a, src)),
            ) else {
                return;
            };
            if let Some(segs) = rust_path_segments(path, src) {
                let full: Vec<&str> = prefix.iter().chain(&segs).map(String::as_str).collect();
                map.bind(alias, Binding::RustPath(full.join("::")));
            }
        }
        "scoped_use_list" => {
            let pushed = match node.child_by_field_name("path") {
                Some(path) => match rust_path_segments(path, src) {
                    Some(segs) => segs,
                    None => return,
                },
                None => Vec::new(),
            };
            let depth = prefix.len();
            prefix.extend(pushed);
            if let Some(list) = node.child_by_field_name("list") {
                rust_use_tree(list, prefix, src, map);
            }
            prefix.truncate(depth);
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                rust_use_tree(child, prefix, src, map);
            }
        }
        _ => {}
    }
}

/// What a call node becomes.
pub(crate) enum Target {
    /// The hint's `dst_name`.
    Hint(String),
    /// A call that cannot be resolved by design (receiver of unknown type): no hint.
    Unresolvable,
    /// A callee shape this module does not read: the caller falls back to the plain name.
    Unread,
}

/// A Rust callee as written: a path (`a::b::f`), a method on `self`, or a method on an
/// expression whose type is not lexically known.
enum RustCallee {
    Path(Vec<String>),
    SelfMethod(String),
    Method,
}

fn rust_callee(func: Node<'_>, src: &[u8]) -> Option<RustCallee> {
    match func.kind() {
        "identifier" => Some(RustCallee::Path(vec![text(func, src)?.to_string()])),
        "scoped_identifier" => rust_path_segments(func, src).map(RustCallee::Path),
        "generic_function" => rust_callee(func.child_by_field_name("function")?, src),
        "field_expression" => {
            let field = text(func.child_by_field_name("field")?, src)?.to_string();
            let value = func.child_by_field_name("value")?;
            Some(if value.kind() == "self" {
                RustCallee::SelfMethod(field)
            } else {
                RustCallee::Method
            })
        }
        _ => None,
    }
}

fn rust_target(func: Node<'_>, src: &[u8], imports: &ImportMap) -> Target {
    let Some(callee) = rust_callee(func, src) else {
        return Target::Unread;
    };
    Target::Hint(match callee {
        RustCallee::SelfMethod(name) => format!("self.{name}"),
        RustCallee::Method => return Target::Unresolvable,
        RustCallee::Path(segs) => match imports.get(&segs[0]) {
            Some(Binding::RustPath(full)) => {
                let mut out = full.clone();
                for seg in &segs[1..] {
                    out.push_str("::");
                    out.push_str(seg);
                }
                out
            }
            _ => segs.join("::"),
        },
    })
}

// ---- Python -----------------------------------------------------------------------------

fn python_import(node: Node<'_>, src: &[u8], map: &mut ImportMap) {
    match node.kind() {
        "import_statement" => {
            let mut cursor = node.walk();
            for child in node.children_by_field_name("name", &mut cursor) {
                match child.kind() {
                    "dotted_name" => {
                        if let Some(full) = text(child, src) {
                            let head = full.split('.').next().unwrap_or(full);
                            map.bind(head, Binding::Module(head.to_string()));
                        }
                    }
                    "aliased_import" => {
                        if let (Some(name), Some(alias)) = (
                            child.child_by_field_name("name").and_then(|n| text(n, src)),
                            child
                                .child_by_field_name("alias")
                                .and_then(|n| text(n, src)),
                        ) {
                            map.bind(alias, Binding::Module(name.to_string()));
                        }
                    }
                    _ => {}
                }
            }
        }
        "import_from_statement" => {
            let Some(module) = node
                .child_by_field_name("module_name")
                .and_then(|m| text(m, src))
            else {
                return;
            };
            let mut cursor = node.walk();
            for child in node.children_by_field_name("name", &mut cursor) {
                let (name, alias) = match child.kind() {
                    "dotted_name" => {
                        let Some(name) = text(child, src) else {
                            continue;
                        };
                        (name, name)
                    }
                    "aliased_import" => {
                        let (Some(name), Some(alias)) = (
                            child.child_by_field_name("name").and_then(|n| text(n, src)),
                            child
                                .child_by_field_name("alias")
                                .and_then(|n| text(n, src)),
                        ) else {
                            continue;
                        };
                        (name, alias)
                    }
                    _ => continue,
                };
                map.bind(
                    alias,
                    Binding::Symbol {
                        module: module.to_string(),
                        name: name.to_string(),
                    },
                );
            }
        }
        _ => {}
    }
}

/// `import a.b` then `a.b.c.f()` and `import a.b as m` then `m.c.f()` both name module
/// `a.b.c`; a relative base (`.` / `..x`) takes no extra dot.
fn join_module(base: &str, parts: &[String]) -> String {
    if parts.is_empty() {
        return base.to_string();
    }
    let rest = parts.join(".");
    if base.ends_with('.') {
        format!("{base}{rest}")
    } else {
        format!("{base}.{rest}")
    }
}

/// A callee written as a dotted chain of names (`f`, `a.f`, `a.b.f`, `self.f`, `this.f`).
enum ChainCallee {
    Chain(Vec<String>),
    /// A member of an expression that is not a name chain (`f().g()`, `x[0].g()`).
    Method,
}

fn chain_callee(
    func: Node<'_>,
    src: &[u8],
    member_kind: &str,
    prop_field: &str,
) -> Option<ChainCallee> {
    fn chain(
        node: Node<'_>,
        src: &[u8],
        member_kind: &str,
        prop_field: &str,
        out: &mut Vec<String>,
    ) -> bool {
        match node.kind() {
            "identifier" | "this" | "property_identifier" => match text(node, src) {
                Some(t) if is_ident(t) => {
                    out.push(t.to_string());
                    true
                }
                _ => false,
            },
            k if k == member_kind => {
                let object = node.child_by_field_name("object");
                let prop = node.child_by_field_name(prop_field);
                let (Some(object), Some(prop)) = (object, prop) else {
                    return false;
                };
                chain(object, src, member_kind, prop_field, out)
                    && chain(prop, src, member_kind, prop_field, out)
            }
            _ => false,
        }
    }
    let mut segs = Vec::new();
    if chain(func, src, member_kind, prop_field, &mut segs) {
        return Some(ChainCallee::Chain(segs));
    }
    if func.kind() == member_kind {
        let prop = text(func.child_by_field_name(prop_field)?, src)?;
        if is_ident(prop) {
            return Some(ChainCallee::Method);
        }
    }
    None
}

fn python_target(func: Node<'_>, src: &[u8], imports: &ImportMap) -> Target {
    let segs = match chain_callee(func, src, "attribute", "attribute") {
        None => return Target::Unread,
        Some(ChainCallee::Method) => return Target::Unresolvable,
        Some(ChainCallee::Chain(segs)) => segs,
    };
    let (head, name) = (&segs[0], &segs[segs.len() - 1]);
    if segs.len() == 1 {
        return Target::Hint(match imports.get(head) {
            Some(Binding::Symbol { module, name }) => format!("{module}{IMPORT_SEP}{name}"),
            _ => name.clone(),
        });
    }
    let mids = &segs[1..segs.len() - 1];
    Target::Hint(match imports.get(head) {
        Some(Binding::Module(base)) => format!("{}{IMPORT_SEP}{name}", join_module(base, mids)),
        Some(Binding::Symbol { module, name: sym }) if mids.is_empty() => {
            if is_capitalized(sym) {
                format!("{module}{IMPORT_SEP}{sym}.{name}")
            } else {
                format!(
                    "{}{IMPORT_SEP}{name}",
                    join_module(module, std::slice::from_ref(sym))
                )
            }
        }
        Some(_) => return Target::Unresolvable,
        None if segs.len() == 2 && is_self_receiver(head) => format!("self.{name}"),
        None if segs.len() == 2 && is_capitalized(head) => format!("{head}.{name}"),
        None => return Target::Unresolvable,
    })
}

// ---- TypeScript / JavaScript --------------------------------------------------------------

fn script_import(node: Node<'_>, src: &[u8], map: &mut ImportMap) {
    if node.kind() != "import_statement" {
        return;
    }
    let Some(spec) = node
        .child_by_field_name("source")
        .and_then(|s| text(s, src))
        .map(|s| s.trim_matches(['\'', '"', '`']).to_string())
    else {
        return;
    };
    let mut cursor = node.walk();
    for clause in node.children(&mut cursor) {
        if clause.kind() != "import_clause" {
            continue;
        }
        let mut inner = clause.walk();
        for part in clause.children(&mut inner) {
            match part.kind() {
                "named_imports" => {
                    let mut specs = part.walk();
                    for item in part.children(&mut specs) {
                        if item.kind() != "import_specifier" {
                            continue;
                        }
                        let Some(name) =
                            item.child_by_field_name("name").and_then(|n| text(n, src))
                        else {
                            continue;
                        };
                        let alias = item
                            .child_by_field_name("alias")
                            .and_then(|n| text(n, src))
                            .unwrap_or(name);
                        map.bind(
                            alias,
                            Binding::Symbol {
                                module: spec.clone(),
                                name: name.to_string(),
                            },
                        );
                    }
                }
                "namespace_import" => {
                    let mut ids = part.walk();
                    for id in part.children(&mut ids) {
                        if id.kind() == "identifier"
                            && let Some(alias) = text(id, src)
                        {
                            map.bind(alias, Binding::Module(spec.clone()));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn script_target(func: Node<'_>, src: &[u8], imports: &ImportMap) -> Target {
    let segs = match chain_callee(func, src, "member_expression", "property") {
        None => return Target::Unread,
        Some(ChainCallee::Method) => return Target::Unresolvable,
        Some(ChainCallee::Chain(segs)) => segs,
    };
    let (head, name) = (&segs[0], &segs[segs.len() - 1]);
    if segs.len() == 1 {
        return Target::Hint(match imports.get(head) {
            Some(Binding::Symbol { module, name }) => format!("{module}{IMPORT_SEP}{name}"),
            _ => name.clone(),
        });
    }
    if segs.len() > 2 {
        return Target::Unresolvable;
    }
    Target::Hint(match imports.get(head) {
        Some(Binding::Module(spec)) => format!("{spec}{IMPORT_SEP}{name}"),
        Some(Binding::Symbol { module, name: sym }) => {
            format!("{module}{IMPORT_SEP}{sym}.{name}")
        }
        Some(_) => return Target::Unresolvable,
        None if is_self_receiver(head) => format!("self.{name}"),
        None if is_capitalized(head) => format!("{head}.{name}"),
        None => return Target::Unresolvable,
    })
}

/// The hint target of a call node.
pub(crate) fn call_target(lang: &str, call: Node<'_>, src: &[u8], imports: &ImportMap) -> Target {
    let Some(func) = call.child_by_field_name("function") else {
        return Target::Unread;
    };
    match lang {
        "rust" => rust_target(func, src, imports),
        "python" => python_target(func, src, imports),
        "typescript" | "tsx" | "javascript" | "jsx" => script_target(func, src, imports),
        _ => Target::Unread,
    }
}

#[cfg(test)]
mod tests {
    use crate::extract_file;

    fn targets(lang: &str, path: &str, source: &str) -> Vec<(String, String)> {
        let ext = extract_file(1, path, lang, source, 1.0).unwrap();
        let mut out: Vec<_> = ext
            .edge_hints
            .into_iter()
            .map(|h| (h.src_name, h.dst_name))
            .collect();
        out.sort();
        out
    }

    fn has(hints: &[(String, String)], src: &str, dst: &str) -> bool {
        hints.iter().any(|(s, d)| s == src && d == dst)
    }

    #[test]
    fn rust_keeps_the_full_qualified_path() {
        let h = targets(
            "rust",
            "src/a.rs",
            "fn run() { crate::policy::validate(1); self::x::g(); super::up(); Self::new(); Foo::build(); local(); }",
        );
        for dst in [
            "crate::policy::validate",
            "self::x::g",
            "super::up",
            "Self::new",
            "Foo::build",
            "local",
        ] {
            assert!(has(&h, "run", dst), "{dst} in {h:?}");
        }
    }

    #[test]
    fn rust_use_aliases_are_expanded_before_matching() {
        let h = targets(
            "rust",
            "src/a.rs",
            "use crate::util::take as consume;\nuse crate::{io::{self, read as rd}, model::Mode};\nfn run() { consume(); io::open(); rd(); Mode::new(); }",
        );
        for dst in [
            "crate::util::take",
            "crate::io::open",
            "crate::io::read",
            "crate::model::Mode::new",
        ] {
            assert!(has(&h, "run", dst), "{dst} in {h:?}");
        }
    }

    #[test]
    fn rust_alias_bound_two_ways_is_not_expanded() {
        let h = targets(
            "rust",
            "src/a.rs",
            "use a::take;\nfn f() { use b::take; }\nfn run() { take(); }",
        );
        assert!(has(&h, "run", "take"), "{h:?}");
    }

    #[test]
    fn rust_self_methods_are_owner_bound_and_other_receivers_unknown() {
        let h = targets(
            "rust",
            "src/a.rs",
            "impl Foo { fn run(&self) { self.step(); self.inner.step2(); other.go(); make().go2(); } }",
        );
        assert!(has(&h, "run", "self.step"), "{h:?}");
        // `make()` inside `make().go2()` is a bare call of its own; no `go`, `go2`, `step2`.
        assert_eq!(
            h.iter().map(|(_, d)| d.as_str()).collect::<Vec<_>>(),
            vec!["make", "self.step"],
            "calls on a receiver of unknown type leave no hint"
        );
    }

    #[test]
    fn python_imports_become_module_specs() {
        let h = targets(
            "python",
            "pkg/a.py",
            "import os.path\nimport a.b as m\nfrom x.y import f as g, Cls\nfrom . import sib\nfrom ..up import h\n\ndef run():\n    g()\n    h()\n    m.c.f()\n    os.path.join()\n    Cls.make()\n    sib.go()\n",
        );
        for dst in [
            "x.y#f",
            "..up#h",
            "a.b.c#f",
            "os.path#join",
            "x.y#Cls.make",
            ".sib#go",
        ] {
            assert!(has(&h, "run", dst), "{dst} in {h:?}");
        }
    }

    #[test]
    fn python_self_and_capitalised_receivers_are_owner_bound() {
        let h = targets(
            "python",
            "a.py",
            "class K:\n    def run(self):\n        self.step()\n        K.make()\n        obj.go()\n        build().go2()\n",
        );
        for dst in ["self.step", "K.make"] {
            assert!(has(&h, "run", dst), "{dst} in {h:?}");
        }
        // `build()` inside `build().go2()` is a bare call of its own.
        assert_eq!(h.len(), 3, "unknown receivers leave no hint: {h:?}");
    }

    #[test]
    fn typescript_import_aliases_and_namespaces() {
        let h = targets(
            "typescript",
            "src/a.ts",
            "import { a as b, c } from './x';\nimport * as ns from '../lib/util';\nimport { Svc } from './svc';\nfunction run() { b(); c(); ns.fn(); Svc.make(); this.step(); other.go(); ns.deep.go3(); }",
        );
        for dst in [
            "./x#a",
            "./x#c",
            "../lib/util#fn",
            "./svc#Svc.make",
            "self.step",
        ] {
            assert!(has(&h, "run", dst), "{dst} in {h:?}");
        }
        assert_eq!(
            h.len(),
            5,
            "other.go() and ns.deep.go3() leave no hint: {h:?}"
        );
    }

    #[test]
    fn other_languages_keep_the_plain_callee_name() {
        let h = targets("go", "a.go", "package a\nfunc Run() { pkg.Do() }");
        assert!(has(&h, "Run", "Do"), "{h:?}");
    }
}
