//! Plain symbol references across the repositories of a workspace, found at query time.
//!
//! For the symbols a query shows, this offers two things to the sibling indexes by name, one
//! indexed lookup per name and sibling, and reads nothing else of them (the matching rules and
//! their Auryn source are in `sch_graph::crossrepo::plain`):
//!
//! - outbound: a call the symbol makes whose hint stayed unresolved in its own index and names a
//!   module of another repository is matched to the definition that module holds;
//! - inbound (what a change to the symbol reaches): the hints of the siblings that name it by
//!   the keys `reference_targets` lists, looked up through the hint target index, each checked
//!   again from the caller's side so that a call the caller's repository resolves, or finds
//!   ambiguous, is never offered.
//!
//! The repository a reference is written in is never one of the candidates: its own definitions
//! were tried first (ADR 0004 decision 3), and a key it defines itself is left to it.

use super::sibling_cache::Lease;
use anyhow::{Context, Result};
use sch_core::SymbolRecord;
use sch_graph::crossrepo::plain::{
    Definition, RefKey, Settled, Tier, module_matches, owners, parse_ref_key, reference_targets,
    settle,
};
use sch_graph::crossrepo::{CrossEnd, CrossLink, CrossUnlinked, LinkKind, is_safe_relative_path};
use sch_store::Store;
use std::collections::{BTreeSet, HashMap};

/// Most callers listed from one sibling for one symbol; a sibling with more says so.
const MAX_CALLERS_PER_REPO: usize = 100;

const EXACT_CONFIDENCE: f64 = 0.9;
const TAIL_CONFIDENCE: f64 = 0.75;

/// One repository of the set, the project queried first.
pub(super) struct Repo<'a> {
    pub name: &'a str,
    pub store: &'a Store,
}

/// What the references of the shown symbols found, to be added to the contract links.
#[derive(Default)]
pub(super) struct PlainLinks {
    pub links: Vec<CrossLink>,
    pub unlinked: Vec<CrossUnlinked>,
    pub dropped: usize,
    pub notes: Vec<String>,
}

/// The repositories of the set with their connections on loan from the cache.
pub(super) struct Leases<'a> {
    held: Vec<(&'a str, Lease<'a>)>,
}

impl<'a> Leases<'a> {
    pub(super) fn new(held: Vec<(&'a str, Lease<'a>)>) -> Self {
        Self { held }
    }

    pub(super) fn repos<'s>(&'s self, local: &'s Store, local_name: &'s str) -> Vec<Repo<'s>> {
        let mut repos = vec![Repo {
            name: local_name,
            store: local,
        }];
        repos.extend(self.held.iter().map(|(name, lease)| Repo {
            name,
            store: lease.store(),
        }));
        repos
    }
}

pub(super) fn plain_links(repos: &[Repo<'_>], symbols: &[&SymbolRecord]) -> Result<PlainLinks> {
    let mut finder = Finder {
        repos,
        by_name: HashMap::new(),
        owners: HashMap::new(),
        out: PlainLinks::default(),
    };
    let mut seen = BTreeSet::new();
    for symbol in symbols {
        if !seen.insert(symbol.id) {
            continue;
        }
        finder.outbound(symbol)?;
        finder.inbound(symbol)?;
    }
    Ok(finder.out)
}

struct Finder<'a, 'r> {
    repos: &'a [Repo<'r>],
    /// Symbols of a name per repository, looked up once per query.
    by_name: HashMap<(usize, String), Vec<SymbolRecord>>,
    /// The type each symbol of a file belongs to, per repository.
    owners: HashMap<(usize, String), HashMap<i64, String>>,
    out: PlainLinks,
}

impl Finder<'_, '_> {
    fn symbols_named(&mut self, repo: usize, name: &str) -> Result<&[SymbolRecord]> {
        let key = (repo, name.to_string());
        if !self.by_name.contains_key(&key) {
            let found = self.repos[repo]
                .store
                .symbols_by_names(&[name.to_string()])
                .with_context(|| format!("looking up {name} in {}", self.repos[repo].name))?;
            self.by_name.insert(key.clone(), found);
        }
        Ok(&self.by_name[&key])
    }

    fn owner_of(&mut self, repo: usize, symbol: &SymbolRecord) -> Result<Option<String>> {
        let key = (repo, symbol.file_path.clone());
        if !self.owners.contains_key(&key) {
            let in_file = self.repos[repo]
                .store
                .symbols_for_files(std::slice::from_ref(&symbol.file_path))
                .with_context(|| {
                    format!("reading {} of {}", symbol.file_path, self.repos[repo].name)
                })?;
            self.owners.insert(key.clone(), owners(&in_file));
        }
        Ok(self.owners[&key].get(&symbol.id).cloned())
    }

    /// The definitions of `repo` that sit in the module `key` names.
    fn definitions(&mut self, repo: usize, key: &RefKey) -> Result<Vec<(usize, Definition)>> {
        let in_module: Vec<SymbolRecord> = self
            .symbols_named(repo, &key.name)?
            .iter()
            .filter(|s| module_matches(key, &s.file_path))
            .cloned()
            .collect();
        let mut found = Vec::with_capacity(in_module.len());
        for symbol in in_module {
            let owner = self.owner_of(repo, &symbol)?;
            found.push((repo, Definition { symbol, owner }));
        }
        Ok(found)
    }

    /// The definitions of every repository that fit `key`. The repository the reference is written
    /// in is not a candidate: `defined_by` has already found it to define nothing the key names.
    fn candidates(&mut self, key: &RefKey) -> Result<Vec<(usize, Definition)>> {
        let mut all = Vec::new();
        for repo in 0..self.repos.len() {
            all.extend(self.definitions(repo, key)?);
        }
        Ok(all)
    }

    /// Does the consumer's own repository define what `key` names? Then the reference is its to
    /// settle, whether or not it did.
    fn defined_by(&mut self, consumer: usize, key: &RefKey) -> Result<bool> {
        let own = self.definitions(consumer, key)?;
        Ok(!matches!(settle(key, &own), Settled::Unmatched))
    }

    fn end(&mut self, repo: usize, symbol: &SymbolRecord) -> Option<CrossEnd> {
        if !is_safe_relative_path(&symbol.file_path) {
            self.out.dropped += 1;
            return None;
        }
        Some(CrossEnd {
            repo: self.repos[repo].name.to_string(),
            repo_index: repo,
            symbol_id: symbol.id,
            name: symbol.name.clone(),
            path: symbol.file_path.clone(),
            line: symbol.start_line,
        })
    }

    fn repo_names(&self, repos: &[usize]) -> String {
        repos
            .iter()
            .map(|r| self.repos[*r].name)
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn ambiguous_reason(&self, repos: &[usize], definitions: usize) -> String {
        format!(
            "{definitions} definitions fit this reference, in {}",
            self.repo_names(repos)
        )
    }

    /// The calls of a symbol of the project queried.
    fn outbound(&mut self, symbol: &SymbolRecord) -> Result<()> {
        let local = self.repos[0].store;
        if local.hint_owner_symbol(&symbol.file_path, &symbol.name)? != Some(symbol.id) {
            return Ok(());
        }
        let mut offered = BTreeSet::new();
        for dst in local.call_hint_targets(&symbol.file_path, &symbol.name)? {
            if !offered.insert(dst.clone()) {
                continue;
            }
            let Some(key) = parse_ref_key(&symbol.file_path, &dst) else {
                continue;
            };
            if local.has_call_edge_to_name(symbol.id, &key.name)? || self.defined_by(0, &key)? {
                continue;
            }
            let candidates = self.candidates(&key)?;
            match settle(&key, &candidates) {
                Settled::Linked {
                    repo,
                    definition,
                    tier,
                } => {
                    let (from, to) = (self.end(0, symbol), self.end(repo, &definition.symbol));
                    if let (Some(from), Some(to)) = (from, to) {
                        self.out.links.push(link(from, to, tier, dst));
                    }
                }
                Settled::Ambiguous { repos, definitions } => {
                    if let Some(at) = self.end(0, symbol) {
                        let reason = self.ambiguous_reason(&repos, definitions.len());
                        self.out.unlinked.push(unlinked(at, dst, reason));
                    }
                }
                Settled::Unmatched => {}
            }
        }
        Ok(())
    }

    /// The calls of the siblings that name a symbol of the project queried.
    fn inbound(&mut self, symbol: &SymbolRecord) -> Result<()> {
        let owner = self.owner_of(0, symbol)?;
        let targets = reference_targets(symbol, owner.as_deref());
        if targets.is_empty() {
            return Ok(());
        }
        let mut listed = BTreeSet::new();
        for consumer in 1..self.repos.len() {
            let store = self.repos[consumer].store;
            let mut sites = store
                .call_hint_sites_to(&targets, MAX_CALLERS_PER_REPO + 1)
                .with_context(|| format!("reading the callers in {}", self.repos[consumer].name))?;
            if sites.len() > MAX_CALLERS_PER_REPO {
                sites.truncate(MAX_CALLERS_PER_REPO);
                self.out.notes.push(format!(
                    "workspace: more than {MAX_CALLERS_PER_REPO} calls to {} in {}; the first {MAX_CALLERS_PER_REPO} are shown",
                    symbol.name, self.repos[consumer].name
                ));
            }
            for site in sites {
                let Some(caller) = store.hint_owner_symbol(&site.file_path, &site.src_name)? else {
                    continue;
                };
                if !listed.insert((consumer, caller, site.dst_name.clone())) {
                    continue;
                }
                let Some(key) = parse_ref_key(&site.file_path, &site.dst_name) else {
                    continue;
                };
                if store.has_call_edge_to_name(caller, &key.name)?
                    || self.defined_by(consumer, &key)?
                {
                    continue;
                }
                let candidates = self.candidates(&key)?;
                match settle(&key, &candidates) {
                    Settled::Linked {
                        repo: 0,
                        definition,
                        tier,
                    } if definition.symbol.id == symbol.id => {
                        let Some(caller) = store.symbols_by_ids(&[caller])?.pop() else {
                            continue;
                        };
                        let (from, to) = (self.end(consumer, &caller), self.end(0, symbol));
                        if let (Some(from), Some(to)) = (from, to) {
                            self.out.links.push(link(from, to, tier, site.dst_name));
                        }
                    }
                    Settled::Ambiguous { repos, definitions }
                        if definitions.contains(&(0, symbol.id)) =>
                    {
                        if let Some(at) = self.end(0, symbol) {
                            let reason = format!(
                                "called as {} from {} {}, which {}",
                                site.dst_name,
                                self.repos[consumer].name,
                                site.file_path,
                                self.ambiguous_reason(&repos, definitions.len())
                            );
                            self.out
                                .unlinked
                                .push(unlinked(at, site.dst_name.clone(), reason));
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

fn link(from: CrossEnd, to: CrossEnd, tier: Tier, subject: String) -> CrossLink {
    CrossLink {
        kind: LinkKind::SymbolRef,
        from,
        to,
        confidence: match tier {
            Tier::Exact => EXACT_CONFIDENCE,
            Tier::Suffix => TAIL_CONFIDENCE,
        },
        subject,
    }
}

fn unlinked(at: CrossEnd, subject: String, reason: String) -> CrossUnlinked {
    CrossUnlinked {
        kind: LinkKind::SymbolRef,
        at,
        subject,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sch_core::{EdgeKind, EdgeProvenance, EdgeRecord, FileStat};

    fn stat() -> FileStat {
        FileStat {
            size: 1,
            mtime_ns: 1,
            ctime_ns: 1,
            inode: 1,
        }
    }

    /// One symbol of a test index: name (a capitalized name is a class), first line, last line.
    type Sym<'a> = (&'a str, u32, u32);

    fn record(name: &str, start: u32, end: u32, kind: &str, signature: &str) -> SymbolRecord {
        SymbolRecord {
            id: 0,
            file_id: 0,
            file_path: String::new(),
            name: name.into(),
            fqname: String::new(),
            kind: kind.into(),
            signature: signature.into(),
            start_line: start,
            end_line: end,
            byte_start: 0,
            byte_end: 1,
            parent_id: None,
            is_test: false,
            deprioritize_weight: 1.0,
        }
    }

    type FileFixture<'a> = (&'a str, &'a [Sym<'a>], &'a [(&'a str, &'a str)]);

    /// An index of Python files, each with its functions and the call hints written under a
    /// function name. No edge is resolved: tests add the edges they want.
    fn index(files: &[FileFixture<'_>]) -> Store {
        let mut store = Store::open_in_memory().unwrap();
        for (path, symbols, hints) in files {
            let records: Vec<SymbolRecord> = symbols
                .iter()
                .map(|(name, start, end)| {
                    let class = name.starts_with(char::is_uppercase);
                    record(
                        name,
                        *start,
                        *end,
                        if class { "class" } else { "function" },
                        "def f():",
                    )
                })
                .collect();
            let hints: Vec<(String, String, EdgeKind)> = hints
                .iter()
                .map(|(src, dst)| (src.to_string(), dst.to_string(), EdgeKind::Calls))
                .collect();
            store
                .commit_code_file(path, "python", &stat(), "h", "r", &records, &hints)
                .unwrap();
        }
        store
    }

    fn symbol(store: &Store, name: &str) -> SymbolRecord {
        store
            .symbols_by_names(&[name.to_string()])
            .unwrap()
            .pop()
            .unwrap_or_else(|| panic!("no symbol {name}"))
    }

    fn resolve_locally(store: &mut Store, src: &str, dst: &str) {
        let (src, dst) = (symbol(store, src), symbol(store, dst));
        store
            .replace_extracted_edges_from(
                &[src.id],
                &[EdgeRecord {
                    src_id: src.id,
                    dst_id: dst.id,
                    kind: EdgeKind::Calls,
                    provenance: EdgeProvenance::Extracted,
                    confidence: 0.9,
                }],
            )
            .unwrap();
    }

    fn run(stores: &[(&str, &Store)], shown: &[&str]) -> PlainLinks {
        let repos: Vec<Repo<'_>> = stores
            .iter()
            .map(|(name, store)| Repo { name, store })
            .collect();
        let symbols: Vec<SymbolRecord> = shown.iter().map(|n| symbol(stores[0].1, n)).collect();
        let refs: Vec<&SymbolRecord> = symbols.iter().collect();
        plain_links(&repos, &refs).unwrap()
    }

    fn labels(found: &PlainLinks) -> Vec<String> {
        found
            .links
            .iter()
            .map(|l| format!("{} -> {}", l.from.label(), l.to.label()))
            .collect()
    }

    const CHARGE: (&str, &[Sym<'static>], &[(&str, &str)]) =
        ("billing/core.py", &[("charge", 1, 3)], &[]);
    const PAY: (&str, &[Sym<'static>], &[(&str, &str)]) = (
        "app/main.py",
        &[("pay", 1, 3)],
        &[("pay", "billing.core#charge")],
    );

    #[test]
    fn an_unresolved_call_links_forward_and_the_same_pair_links_backward() {
        let (app, billing) = (index(&[PAY]), index(&[CHARGE]));
        let forward = run(&[("app", &app), ("billing", &billing)], &["pay"]);
        assert_eq!(
            labels(&forward),
            ["app:app/main.py:1 -> billing:billing/core.py:1"]
        );
        let backward = run(&[("billing", &billing), ("app", &app)], &["charge"]);
        assert_eq!(
            labels(&backward),
            ["app:app/main.py:1 -> billing:billing/core.py:1"]
        );
        assert!(forward.unlinked.is_empty() && backward.unlinked.is_empty());
    }

    #[test]
    fn a_call_the_project_resolved_itself_is_not_offered() {
        let mut app = index(&[PAY, ("app/helpers.py", &[("charge", 1, 2)], &[])]);
        resolve_locally(&mut app, "pay", "charge");
        let billing = index(&[CHARGE]);
        let stores = [("app", &app), ("billing", &billing)];
        assert!(run(&stores, &["pay"]).links.is_empty(), "outbound");
        let reversed = [("billing", &billing), ("app", &app)];
        assert!(run(&reversed, &["charge"]).links.is_empty(), "inbound");
    }

    #[test]
    fn a_module_the_calling_project_defines_is_its_own_to_settle() {
        let app = index(&[PAY, ("app/billing/core.py", &[("charge", 1, 2)], &[])]);
        let billing = index(&[CHARGE]);
        let stores = [("app", &app), ("billing", &billing)];
        assert!(run(&stores, &["pay"]).links.is_empty(), "outbound");
        let reversed = [("billing", &billing), ("app", &app)];
        assert!(run(&reversed, &["charge"]).links.is_empty(), "inbound");
    }

    #[test]
    fn another_sibling_defining_the_key_makes_it_ambiguous_for_both_directions() {
        let app = index(&[PAY]);
        let (a, b) = (index(&[CHARGE]), index(&[CHARGE]));
        let stores = [("app", &app), ("a", &a), ("b", &b)];
        let forward = run(&stores, &["pay"]);
        assert!(forward.links.is_empty());
        assert_eq!(forward.unlinked.len(), 1);
        assert_eq!(
            forward.unlinked[0].reason,
            "2 definitions fit this reference, in a, b"
        );
        let reversed = [("a", &a), ("app", &app), ("b", &b)];
        let backward = run(&reversed, &["charge"]);
        assert!(backward.links.is_empty(), "never picked between");
        assert_eq!(backward.unlinked.len(), 1);
        assert!(
            backward.unlinked[0].reason.starts_with(
                "called as billing.core#charge from app app/main.py, which 2 definitions"
            ),
            "{}",
            backward.unlinked[0].reason
        );
    }

    #[test]
    fn a_caller_is_listed_once_however_often_it_calls() {
        let app = index(&[(
            "app/main.py",
            &[("pay", 1, 3)],
            &[
                ("pay", "billing.core#charge"),
                ("pay", "billing.core#charge"),
            ],
        )]);
        let billing = index(&[CHARGE]);
        let reversed = [("billing", &billing), ("app", &app)];
        assert_eq!(run(&reversed, &["charge"]).links.len(), 1);
        let stores = [("app", &app), ("billing", &billing)];
        assert_eq!(run(&stores, &["pay"]).links.len(), 1);
    }

    #[test]
    fn a_symbol_shown_twice_is_matched_once() {
        let (app, billing) = (index(&[PAY]), index(&[CHARGE]));
        let stores = [("app", &app), ("billing", &billing)];
        assert_eq!(run(&stores, &["pay", "pay"]).links.len(), 1);
    }

    #[test]
    fn hints_of_a_shared_name_belong_to_the_last_symbol_of_that_name_only() {
        let app = index(&[(
            "app/main.py",
            &[("run", 1, 3), ("run", 5, 8)],
            &[("run", "billing.core#charge")],
        )]);
        let billing = index(&[CHARGE]);
        let stores = [("app", &app), ("billing", &billing)];
        let owners = app.symbols_by_names(&["run".to_string()]).unwrap();
        let last = owners.iter().map(|s| s.id).max().unwrap();
        let repos: Vec<Repo<'_>> = stores
            .iter()
            .map(|(name, store)| Repo { name, store })
            .collect();
        for symbol in &owners {
            let found = plain_links(&repos, &[symbol]).unwrap();
            assert_eq!(
                found.links.len(),
                usize::from(symbol.id == last),
                "{}",
                symbol.id
            );
        }
    }

    #[test]
    fn a_sibling_with_very_many_callers_says_the_list_is_cut() {
        let names: Vec<String> = (0..MAX_CALLERS_PER_REPO + 5)
            .map(|i| format!("c{i}"))
            .collect();
        let syms: Vec<Sym<'_>> = names
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str(), i as u32 * 2 + 1, i as u32 * 2 + 2))
            .collect();
        let hints: Vec<(&str, &str)> = names
            .iter()
            .map(|n| (n.as_str(), "billing.core#charge"))
            .collect();
        let app = index(&[("app/main.py", &syms, &hints)]);
        let billing = index(&[CHARGE]);
        let reversed = [("billing", &billing), ("app", &app)];
        let found = run(&reversed, &["charge"]);
        assert_eq!(found.links.len(), MAX_CALLERS_PER_REPO);
        assert_eq!(found.notes.len(), 1, "{:?}", found.notes);
        assert!(found.notes[0].contains("more than 100 calls to charge in app"));
    }

    #[test]
    fn a_tail_match_is_not_the_target_of_a_call_an_exact_definition_answers() {
        let local = index(&[
            ("billing/core.py", &[("charge", 1, 3)], &[]),
            ("vendor/billing/core.py", &[("charge", 1, 3)], &[]),
        ]);
        let app = index(&[PAY]);
        let both = local.symbols_by_names(&["charge".to_string()]).unwrap();
        let (exact, tail) = (
            both.iter()
                .find(|s| s.file_path == "billing/core.py")
                .unwrap(),
            both.iter()
                .find(|s| s.file_path.starts_with("vendor"))
                .unwrap(),
        );
        let repos = [
            Repo {
                name: "billing",
                store: &local,
            },
            Repo {
                name: "app",
                store: &app,
            },
        ];
        assert_eq!(plain_links(&repos, &[exact]).unwrap().links.len(), 1);
        let found = plain_links(&repos, &[tail]).unwrap();
        assert!(found.links.is_empty() && found.unlinked.is_empty());
    }

    #[test]
    fn a_tail_match_is_not_called_ambiguous_when_exact_definitions_are() {
        let local = index(&[("vendor/billing/core.py", &[("charge", 1, 3)], &[])]);
        let (a, b) = (index(&[CHARGE]), index(&[CHARGE]));
        let app = index(&[PAY]);
        let tail = symbol(&local, "charge");
        let repos = [
            Repo {
                name: "billing",
                store: &local,
            },
            Repo {
                name: "app",
                store: &app,
            },
            Repo {
                name: "a",
                store: &a,
            },
            Repo {
                name: "b",
                store: &b,
            },
        ];
        let found = plain_links(&repos, &[&tail]).unwrap();
        assert!(
            found.links.is_empty() && found.unlinked.is_empty(),
            "{:?}",
            found.unlinked.len()
        );
    }

    #[test]
    fn a_class_member_is_matched_by_its_class_from_either_end() {
        let billing = index(&[("billing/core.py", &[("Ledger", 1, 9), ("post", 3, 5)], &[])]);
        let app = index(&[(
            "app/main.py",
            &[("pay", 1, 3)],
            &[("pay", "billing.core#Ledger.post")],
        )]);
        let stores = [("app", &app), ("billing", &billing)];
        assert_eq!(run(&stores, &["pay"]).links.len(), 1);
        let reversed = [("billing", &billing), ("app", &app)];
        assert_eq!(run(&reversed, &["post"]).links.len(), 1);
        let other = index(&[(
            "app/main.py",
            &[("pay", 1, 3)],
            &[("pay", "billing.core#Other.post")],
        )]);
        let stores = [("app", &other), ("billing", &billing)];
        assert!(run(&stores, &["pay"]).links.is_empty());
    }
}
