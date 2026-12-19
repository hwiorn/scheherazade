//! Plain symbol references across repositories: a call that stayed unresolved in its own
//! index, matched to the definition another repository holds.
//!
//! Port of how Auryn binds a plain reference to a sibling definition
//! (`docs/adr/0004-cross-repo-symbol-resolution.md` decisions 2, 3 and 6; `reconcile_linkages`,
//! `packages/core/src/auryn/core/linkage.py` L431-520, and its suffix rule L540-660, MIT):
//!
//! - the key of a reference is the module (or Rust crate and module) and the name, plus the
//!   class when it is a member, never a bare name: a call written without a module qualifier is
//!   no reference at all (`parse_ref_key`);
//! - only a definition a sibling exports is a target (Auryn stamps `linkage_key` on externally
//!   visible callables only): not a test, not a private name, not a Rust item without plain
//!   `pub`;
//! - the key must match exactly. Python keys are derived from file paths, so a definition whose
//!   module only ends with the written one (`packages/x/src/billing/core.py` for
//!   `billing.core`) matches by its tail, and only when it is the one such definition
//!   (`_FILE_PATH_KEYED_LANGS`, `_prefix_mismatch`); Rust keys are declared names and match
//!   exactly only;
//! - one definition is the link, two or more are surfaced as ambiguous and never merged
//!   (decision 6: "record all definers and flag it rather than picking one").
//!
//! Auryn rewrites nodes of one shared graph when this matches. Nothing of a sibling is stored
//! here: the caller offers the references of the symbols a query shows (and the references to
//! them) to targeted name lookups in the sibling indexes, and this module judges the match.

use crate::resolve::{Lang, RustLoc, module_ends_with, module_is, owners_in_file, python_module};
use sch_core::SymbolRecord;
use sch_core::calls::{CallTarget, parse_call_target};
use std::collections::{BTreeSet, HashMap};

/// The name `edge_types` and the output lines give these links.
pub const SYMBOL_REF: &str = "symbol_ref";

/// Heads of a Rust path that never name another repository.
const NON_REPOSITORY_HEADS: [&str; 8] = [
    "crate",
    "self",
    "super",
    "std",
    "core",
    "alloc",
    "proc_macro",
    "test",
];

/// Symbol kinds a call can end at.
const TARGET_KINDS: [&str; 5] = ["function", "class", "struct", "enum", "trait"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefLang {
    Python,
    Rust,
}

/// What a reference says about its target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefKey {
    pub lang: RefLang,
    /// Python: the dotted module. Rust: the crate, then the module path inside it.
    pub module: Vec<String>,
    /// The class or type the target is a member of.
    pub owner: Option<String>,
    pub name: String,
}

/// A sibling symbol with the type it is a member of, when it is one.
#[derive(Debug, Clone)]
pub struct Definition {
    pub symbol: SymbolRecord,
    pub owner: Option<String>,
}

/// How a definition's module matches the one a reference names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Exact,
    /// Python only: the definition's module ends with the written one.
    Suffix,
}

#[derive(Debug, Clone)]
pub enum Settled {
    Linked {
        repo: usize,
        definition: Definition,
        tier: Tier,
    },
    /// Several definitions fit the key: the repositories holding them (ascending) and the
    /// `(repository, symbol id)` of each.
    Ambiguous {
        repos: Vec<usize>,
        definitions: Vec<(usize, i64)>,
    },
    Unmatched,
}

fn is_name(part: &str) -> bool {
    !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_')
}

fn is_capitalized(s: &str) -> bool {
    s.chars().next().is_some_and(char::is_uppercase)
}

/// The key of a call hint written in `consumer_path`, or `None` when the hint names no module of
/// another repository: a bare or member call, a relative import, a standard-library or
/// third-party module, a language this does not read.
pub fn parse_ref_key(consumer_path: &str, dst: &str) -> Option<RefKey> {
    match Lang::of(consumer_path) {
        Lang::Python => python_key(dst),
        Lang::Rust => rust_key(dst),
        Lang::Script | Lang::Other => None,
    }
}

fn python_key(dst: &str) -> Option<RefKey> {
    let CallTarget::Import { spec, owner, name } = parse_call_target(dst) else {
        return None;
    };
    let module: Vec<String> = spec.split('.').map(str::to_string).collect();
    // One part (`json`, `time`) is as likely a standard-library module as a sibling's file, and
    // the standard-library names Auryn keeps apart (`_TERMINAL_ORIGINS`) are not known here.
    if module.len() < 2 || !module.iter().all(|p| is_name(p)) {
        return None;
    }
    if !is_name(name) || owner.is_some_and(|o| !is_name(o)) {
        return None;
    }
    Some(RefKey {
        lang: RefLang::Python,
        module,
        owner: owner.map(str::to_string),
        name: name.to_string(),
    })
}

fn rust_key(dst: &str) -> Option<RefKey> {
    let CallTarget::Path(segments) = parse_call_target(dst) else {
        return None;
    };
    let (name, qualifier) = segments.split_last()?;
    let head = qualifier.first()?;
    if NON_REPOSITORY_HEADS.contains(head) || is_capitalized(head) {
        return None;
    }
    if !segments.iter().all(|s| is_name(s)) {
        return None;
    }
    let mut module: Vec<String> = qualifier.iter().map(|s| s.to_string()).collect();
    let owner = match module.last() {
        Some(last) if is_capitalized(last) => module.pop(),
        _ => None,
    };
    Some(RefKey {
        lang: RefLang::Rust,
        module,
        owner,
        name: name.to_string(),
    })
}

/// Can another repository's code reach this symbol by a path, and is it a definition at all?
fn is_exported(symbol: &SymbolRecord, owner: Option<&str>) -> bool {
    if symbol.is_test || !TARGET_KINDS.contains(&symbol.kind.as_str()) {
        return false;
    }
    match Lang::of(&symbol.file_path) {
        Lang::Python => !symbol.name.starts_with('_') && owner.is_none_or(|o| !o.starts_with('_')),
        Lang::Rust => symbol.signature.starts_with("pub "),
        Lang::Script | Lang::Other => false,
    }
}

/// Does a definition in `path` sit in the module `key` names? The cheap half of `accept`, for
/// narrowing the symbols of a name before their owners are looked up.
pub fn module_matches(key: &RefKey, path: &str) -> bool {
    module_tier(key, path).is_some()
}

/// The type or class that directly contains each symbol of one file, by symbol id.
pub fn owners(file_symbols: &[SymbolRecord]) -> HashMap<i64, String> {
    owners_in_file(&file_symbols.iter().collect::<Vec<_>>())
}

fn module_tier(key: &RefKey, path: &str) -> Option<Tier> {
    match (key.lang, Lang::of(path)) {
        (RefLang::Python, Lang::Python) => {
            let module = python_module(path);
            let spec: Vec<&str> = key.module.iter().map(String::as_str).collect();
            if module_is(&module, spec.iter().copied()) {
                Some(Tier::Exact)
            } else {
                module_ends_with(&module, &spec).then_some(Tier::Suffix)
            }
        }
        (RefLang::Rust, Lang::Rust) => {
            let loc = RustLoc::of(path);
            let (head, tail) = key.module.split_first()?;
            (loc.in_src
                && loc.crate_name == *head
                && module_is(&loc.module, tail.iter().map(String::as_str)))
            .then_some(Tier::Exact)
        }
        _ => None,
    }
}

/// How `definition` answers `key`, `None` when it does not.
pub fn accept(key: &RefKey, definition: &Definition) -> Option<Tier> {
    let symbol = &definition.symbol;
    if symbol.name != key.name
        || definition.owner != key.owner
        || !is_exported(symbol, definition.owner.as_deref())
    {
        return None;
    }
    module_tier(key, &symbol.file_path)
}

/// The single definition `candidates` (each with the index of its repository) holds for `key`.
/// An exact module match wins over tail matches; more than one match of the winning tier is
/// ambiguous.
pub fn settle(key: &RefKey, candidates: &[(usize, Definition)]) -> Settled {
    let mut accepted: Vec<(Tier, usize, &Definition)> = Vec::new();
    for (repo, definition) in candidates {
        let Some(tier) = accept(key, definition) else {
            continue;
        };
        let duplicate = accepted
            .iter()
            .any(|(_, r, d)| r == repo && d.symbol.id == definition.symbol.id);
        if !duplicate {
            accepted.push((tier, *repo, definition));
        }
    }
    let Some(best) = accepted.iter().map(|(tier, ..)| *tier).min() else {
        return Settled::Unmatched;
    };
    let mut winners = accepted.into_iter().filter(|(tier, ..)| *tier == best);
    let first = winners.next().expect("a tier was chosen from the matches");
    let rest: Vec<(usize, i64)> = winners
        .map(|(_, repo, definition)| (repo, definition.symbol.id))
        .collect();
    if rest.is_empty() {
        let (tier, repo, definition) = first;
        return Settled::Linked {
            repo,
            definition: definition.clone(),
            tier,
        };
    }
    let mut definitions = vec![(first.1, first.2.symbol.id)];
    definitions.extend(rest);
    definitions.sort_unstable();
    let repos: BTreeSet<usize> = definitions.iter().map(|(repo, _)| *repo).collect();
    Settled::Ambiguous {
        repos: repos.into_iter().collect(),
        definitions,
    }
}

/// Every hint target that `accept`s `symbol`: what another repository would have to have written
/// to call it. Empty when no reference can accept the symbol. The reverse lookup of `settle`.
pub fn reference_targets(symbol: &SymbolRecord, owner: Option<&str>) -> Vec<String> {
    if !is_exported(symbol, owner) {
        return Vec::new();
    }
    let member = |sep: &str| match owner {
        Some(o) => format!("{o}{sep}{}", symbol.name),
        None => symbol.name.clone(),
    };
    match Lang::of(&symbol.file_path) {
        Lang::Python => {
            let module = python_module(&symbol.file_path);
            (0..module.len().saturating_sub(1))
                .map(|skip| format!("{}#{}", module[skip..].join("."), member(".")))
                .collect()
        }
        Lang::Rust => {
            let loc = RustLoc::of(&symbol.file_path);
            if !loc.in_src || loc.crate_name.is_empty() {
                return Vec::new();
            }
            let path: Vec<&str> = std::iter::once(loc.crate_name.as_str())
                .chain(loc.module.iter().map(String::as_str))
                .collect();
            vec![format!("{}::{}", path.join("::"), member("::"))]
        }
        Lang::Script | Lang::Other => Vec::new(),
    }
}

#[cfg(test)]
mod tests;
