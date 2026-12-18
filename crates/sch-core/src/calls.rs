//! The call-target grammar an extractor writes into an edge hint's `dst_name` and the
//! resolver reads back. One definition here keeps the extractor, the store's scoped
//! lookups and the resolver in agreement.
//!
//! | form                 | meaning                                                       |
//! |----------------------|---------------------------------------------------------------|
//! | `f`                  | bare call `f()`                                               |
//! | `.f`                 | method call on a receiver of unknown type                     |
//! | `self.f` `this.f` `cls.f` | method call on the enclosing impl/class                  |
//! | `Owner.f`            | call through a capitalised name (`Foo.create()`)              |
//! | `a::b::f`            | Rust path (use-aliases already expanded), also Ruby `Mod::f`  |
//! | `spec#f`             | `f` of the module an import names (`./x#f`, `pkg.mod#f`)      |
//! | `spec#Owner.f`       | method `f` of class `Owner` of the module an import names     |

/// Separates an import specifier from the symbol it names.
pub const IMPORT_SEP: char = '#';

/// One call target, parsed from a hint's `dst_name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallTarget<'a> {
    Bare(&'a str),
    Member(&'a str),
    SelfMember(&'a str),
    OwnerMember {
        owner: &'a str,
        name: &'a str,
    },
    Path(Vec<&'a str>),
    Import {
        spec: &'a str,
        owner: Option<&'a str>,
        name: &'a str,
    },
}

/// Receivers that name the enclosing impl or class.
pub fn is_self_receiver(head: &str) -> bool {
    matches!(head, "self" | "this" | "cls")
}

/// Parse a hint's `dst_name`. Every string parses: an unrecognised shape is a bare name.
pub fn parse_call_target(dst: &str) -> CallTarget<'_> {
    if let Some((spec, sym)) = dst.split_once(IMPORT_SEP) {
        return match sym.split_once('.') {
            Some((owner, name)) => CallTarget::Import {
                spec,
                owner: Some(owner),
                name,
            },
            None => CallTarget::Import {
                spec,
                owner: None,
                name: sym,
            },
        };
    }
    if let Some(name) = dst.strip_prefix('.') {
        return CallTarget::Member(name);
    }
    if dst.contains("::") {
        return CallTarget::Path(dst.split("::").collect());
    }
    if let Some((head, name)) = dst.split_once('.') {
        return if is_self_receiver(head) {
            CallTarget::SelfMember(name)
        } else {
            CallTarget::OwnerMember { owner: head, name }
        };
    }
    CallTarget::Bare(dst)
}

/// The name of the symbol a hint targets, whatever its form (`crate::a::f`, `./x#f`,
/// `self.f` and `f` all name `f`).
pub fn leaf_name(dst: &str) -> &str {
    dst.rsplit([IMPORT_SEP, '.', ':']).next().unwrap_or(dst)
}

/// Does a hint of this form carry more than a bare name?
pub fn is_qualified(dst: &str) -> bool {
    dst.contains([IMPORT_SEP, '.', ':'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_parses_to_its_variant() {
        assert_eq!(parse_call_target("f"), CallTarget::Bare("f"));
        assert_eq!(parse_call_target(".f"), CallTarget::Member("f"));
        assert_eq!(parse_call_target("self.f"), CallTarget::SelfMember("f"));
        assert_eq!(parse_call_target("this.f"), CallTarget::SelfMember("f"));
        assert_eq!(parse_call_target("cls.f"), CallTarget::SelfMember("f"));
        assert_eq!(
            parse_call_target("Foo.create"),
            CallTarget::OwnerMember {
                owner: "Foo",
                name: "create"
            }
        );
        assert_eq!(
            parse_call_target("crate::a::b::f"),
            CallTarget::Path(vec!["crate", "a", "b", "f"])
        );
        assert_eq!(
            parse_call_target("./x#f"),
            CallTarget::Import {
                spec: "./x",
                owner: None,
                name: "f"
            }
        );
        assert_eq!(
            parse_call_target("..pkg.mod#Cls.m"),
            CallTarget::Import {
                spec: "..pkg.mod",
                owner: Some("Cls"),
                name: "m"
            }
        );
    }

    #[test]
    fn leaf_name_is_the_symbol_in_every_form() {
        for (dst, leaf) in [
            ("f", "f"),
            (".f", "f"),
            ("self.f", "f"),
            ("Foo.create", "create"),
            ("crate::a::b::f", "f"),
            ("../x/y#f", "f"),
            ("pkg.mod#Cls.m", "m"),
        ] {
            assert_eq!(leaf_name(dst), leaf, "{dst}");
        }
    }

    #[test]
    fn only_a_bare_name_is_unqualified() {
        assert!(!is_qualified("f"));
        for dst in [".f", "self.f", "a::f", "./x#f"] {
            assert!(is_qualified(dst), "{dst}");
        }
    }
}
