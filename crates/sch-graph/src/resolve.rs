//! Call-edge resolution: turns the hints the extractor stored (`StoredEdgeHint`) into edges.
//! The full rebuild and the scoped re-resolution share it, so both produce the same edges
//! for the same hints.
//!
//! Qualified calls are resolved through the module a path or import names, never through a
//! bare method name. Ported from:
//! - Graphify `symbol_resolution.py:351` `rust_scoped_call_survivors`: the qualifier is matched
//!   right to left against the candidate's file path inside the caller's crate, a scoped call
//!   never falls back to the bare-name branch, `std::fs::read` never binds a local `fs.rs`;
//!   `:418` `resolve_cross_file_raw_calls`: more than one survivor is not a guess; `:206`
//!   `find_unique_python_symbol`: an import-guided call resolves only to a unique symbol.
//! - Graphify ARCHITECTURE.md:418-440 (confidence labels; typed receivers bind by declared
//!   type, never by method name alone).
//! - codegraph `name-matcher.ts:12455` `rustWalkModules` (`crate`/`self`/`super`/sibling
//!   module/crate name heads) and `:13166` `rustPathTarget` (`Type::method` is an associated
//!   function of the type, a lowercase path never resolves to a method);
//!   `import-resolver.ts:476` `resolveImportPathUncached` (relative specifiers, extension and
//!   index probing, bare package specifiers stay external).
//!
//! Confidence (stored in `EdgeRecord::confidence`; `classify_edge` turns it and the rivals of
//! a source into the `~` / `?` markers): 0.98 same-file; 0.96 pinned by path, import or the
//! enclosing owner and unique; 0.8 method call on a receiver of unknown type whose name only
//! one method defines (inferred, never several); 0.6 several candidates left after path
//! matching (ambiguous, every candidate listed, none preferred); 0.9 a path whose module did
//! not match but whose crate holds exactly one such definition (`#[path]` test modules,
//! re-exports).

use sch_core::calls::{CallTarget, parse_call_target};
use sch_core::{EdgeProvenance, EdgeRecord, SymbolRecord};
use sch_store::StoredEdgeHint;
use std::collections::HashMap;

const SAME_FILE: f64 = 0.98;
const PINNED: f64 = 0.96;
const UNKNOWN_RECEIVER_UNIQUE: f64 = 0.8;
const AMBIGUOUS: f64 = 0.6;
/// A qualified path whose module did not match, bounded to the crate it names.
const IN_CRATE_UNIQUE: f64 = 0.9;
/// More candidates than this means the name says nothing.
const MAX_CANDIDATES: usize = 6;
/// Edges emitted for one hint.
const MAX_EDGES: usize = 4;

const CONTAINER_KINDS: [&str; 4] = ["impl", "trait", "class", "interface"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Python,
    Script,
    Other,
}

impl Lang {
    fn of(path: &str) -> Self {
        match path.rsplit_once('.').map(|(_, ext)| ext) {
            Some("rs") => Self::Rust,
            Some("py" | "pyi") => Self::Python,
            Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts") => Self::Script,
            _ => Self::Other,
        }
    }
}

struct SymInfo {
    file: String,
    owner: Option<String>,
}

/// Name-based edge resolution over a set of symbols.
pub struct ResolutionIndex {
    by_name: HashMap<String, Vec<i64>>,
    by_file_and_name: HashMap<(String, String), i64>,
    by_module_and_name: HashMap<(String, String), Vec<i64>>,
    by_owner_and_name: HashMap<(String, String), Vec<i64>>,
    info: HashMap<i64, SymInfo>,
}

/// `Foo<T>` and `a::Foo` both name the type `Foo`.
fn type_name(raw: &str) -> String {
    let head = raw.split('<').next().unwrap_or(raw).trim();
    head.rsplit("::").next().unwrap_or(head).trim().to_string()
}

fn module_name_for_path(rel_path: &str) -> Option<String> {
    let p = std::path::Path::new(rel_path);
    let stem = p.file_stem()?.to_str()?;
    if matches!(stem, "mod" | "lib" | "index" | "__init__") {
        p.parent()
            .and_then(|parent| parent.file_name())
            .and_then(|n| n.to_str())
            .map(str::to_string)
    } else {
        Some(stem.to_string())
    }
}

/// The type or class whose body directly contains each symbol of one file.
fn owners_in_file(symbols: &[&SymbolRecord]) -> HashMap<i64, String> {
    let mut ordered: Vec<&SymbolRecord> = symbols.to_vec();
    ordered.sort_by_key(|s| (s.start_line, std::cmp::Reverse(s.end_line), s.id));
    let mut stack: Vec<&SymbolRecord> = Vec::new();
    let mut owners = HashMap::new();
    for s in ordered {
        while stack.last().is_some_and(|top| top.end_line < s.start_line) {
            stack.pop();
        }
        if let Some(top) = stack.last()
            && CONTAINER_KINDS.contains(&top.kind.as_str())
        {
            owners.insert(s.id, type_name(&top.name));
        }
        stack.push(s);
    }
    owners
}

fn components(path: &str) -> Vec<&str> {
    path.split('/').filter(|c| !c.is_empty()).collect()
}

fn dir_components(path: &str) -> Vec<&str> {
    let mut c = components(path);
    c.pop();
    c
}

fn stem(file_name: &str) -> &str {
    file_name.rsplit_once('.').map_or(file_name, |(s, _)| s)
}

/// Where a Rust file sits: the root of its crate and its module path below it.
#[derive(Debug, PartialEq, Eq)]
struct RustLoc {
    crate_root: String,
    /// The package directory (the one above `src`, `tests`, `examples` or `benches`): its
    /// integration tests and binaries reach its library by name, not by `crate::`.
    package_root: String,
    crate_name: String,
    module: Vec<String>,
}

impl RustLoc {
    fn of(path: &str) -> Self {
        let comps = components(path);
        let (crate_root, below): (String, Vec<&str>) =
            if let Some(i) = comps.iter().rposition(|c| *c == "src") {
                let rest = &comps[i + 1..];
                if rest.first() == Some(&"bin") && rest.len() > 1 {
                    (comps[..i + 3].join("/") + "/", rest[2..].to_vec())
                } else {
                    (comps[..i].join("/"), rest.to_vec())
                }
            } else if let Some(i) = comps
                .iter()
                .position(|c| matches!(*c, "tests" | "examples" | "benches"))
            {
                let end = (i + 2).min(comps.len());
                (comps[..end].join("/"), comps[end..].to_vec())
            } else {
                (String::new(), comps.clone())
            };
        let mut module: Vec<String> = below
            .iter()
            .enumerate()
            .map(|(n, c)| {
                if n + 1 == below.len() {
                    stem(c).to_string()
                } else {
                    c.to_string()
                }
            })
            .collect();
        if matches!(
            module.last().map(String::as_str),
            Some("mod" | "lib" | "main")
        ) {
            module.pop();
        }
        let package_root = comps
            .iter()
            .rposition(|c| *c == "src")
            .or_else(|| {
                comps
                    .iter()
                    .position(|c| matches!(*c, "tests" | "examples" | "benches"))
            })
            .map_or(String::new(), |i| comps[..i].join("/"));
        let crate_name = package_root
            .rsplit('/')
            .next()
            .unwrap_or("")
            .replace('-', "_");
        Self {
            crate_root,
            package_root,
            crate_name,
            module,
        }
    }
}

fn module_is<'a>(module: &[String], want: impl IntoIterator<Item = &'a str>) -> bool {
    let want: Vec<&str> = want.into_iter().collect();
    module.len() == want.len() && module.iter().zip(&want).all(|(a, b)| a == b)
}

fn module_ends_with(module: &[String], tail: &[&str]) -> bool {
    module.len() >= tail.len()
        && module[module.len() - tail.len()..]
            .iter()
            .zip(tail)
            .all(|(a, b)| a == b)
}

/// How well a candidate's file matches a written module qualifier: 0 exact, 1 by suffix.
fn rust_module_tier(qual: &[&str], cand: &RustLoc, caller: &RustLoc) -> Option<u8> {
    let same_crate = cand.crate_root == caller.crate_root;
    let caller_then = |prefix_len: usize, tail: &[&str]| {
        module_is(
            &cand.module,
            caller.module[..prefix_len]
                .iter()
                .map(String::as_str)
                .chain(tail.iter().copied()),
        )
    };
    match qual[0] {
        "crate" => (same_crate && module_is(&cand.module, qual[1..].iter().copied())).then_some(0),
        "self" => (same_crate && caller_then(caller.module.len(), &qual[1..])).then_some(0),
        "super" => {
            let ups = qual.iter().take_while(|s| **s == "super").count();
            if ups > caller.module.len() {
                return None;
            }
            (same_crate && caller_then(caller.module.len() - ups, &qual[ups..])).then_some(0)
        }
        _ if same_crate => {
            if caller_then(caller.module.len(), qual)
                || module_is(&cand.module, qual.iter().copied())
            {
                Some(0)
            } else {
                module_ends_with(&cand.module, qual).then_some(1)
            }
        }
        head => {
            if cand.crate_name != head || head.is_empty() {
                return None;
            }
            let tail = &qual[1..];
            if module_is(&cand.module, tail.iter().copied()) {
                Some(0)
            } else {
                module_ends_with(&cand.module, tail).then_some(1)
            }
        }
    }
}

/// A Python file's dotted module as path components (`a/b.py` and `a/b/__init__.py` are `a.b`).
fn python_module(path: &str) -> Vec<String> {
    let comps = components(path);
    let mut out: Vec<String> = comps
        .iter()
        .enumerate()
        .map(|(n, c)| {
            if n + 1 == comps.len() {
                stem(c).to_string()
            } else {
                c.to_string()
            }
        })
        .collect();
    if out.last().map(String::as_str) == Some("__init__") {
        out.pop();
    }
    out
}

fn python_import_tier(spec: &str, cand_file: &str, caller_file: &str) -> Option<u8> {
    let dots = spec.chars().take_while(|c| *c == '.').count();
    let rest: Vec<&str> = spec[dots..].split('.').filter(|s| !s.is_empty()).collect();
    let module = python_module(cand_file);
    if dots > 0 {
        let mut base: Vec<String> = dir_components(caller_file)
            .into_iter()
            .map(str::to_string)
            .collect();
        for _ in 1..dots {
            base.pop()?;
        }
        base.extend(rest.iter().map(|s| s.to_string()));
        return (module == base).then_some(0);
    }
    if rest.is_empty() {
        return None;
    }
    if module.len() == rest.len() && module_ends_with(&module, &rest) {
        Some(0)
    } else if module_ends_with(&module, &rest) {
        Some(1)
    } else {
        None
    }
}

/// A TS/JS file as an import key: components without its extension and without `index`.
fn script_key(path: &str) -> Vec<String> {
    let comps = components(path);
    let mut out: Vec<String> = comps
        .iter()
        .enumerate()
        .map(|(n, c)| {
            if n + 1 == comps.len() {
                stem(c).to_string()
            } else {
                c.to_string()
            }
        })
        .collect();
    if out.last().map(String::as_str) == Some("index") {
        out.pop();
    }
    out
}

fn strip_script_ext(spec: &str) -> &str {
    for ext in [".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts"] {
        if let Some(s) = spec.strip_suffix(ext) {
            return s;
        }
    }
    spec
}

fn script_import_tier(spec: &str, cand_file: &str, caller_file: &str) -> Option<u8> {
    let key = script_key(cand_file);
    if spec.starts_with("./") || spec.starts_with("../") || spec == "." || spec == ".." {
        let mut target: Vec<String> = dir_components(caller_file)
            .into_iter()
            .map(str::to_string)
            .collect();
        for part in strip_script_ext(spec).split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    target.pop()?;
                }
                other => target.push(other.to_string()),
            }
        }
        if target.last().map(String::as_str) == Some("index") {
            target.pop();
        }
        return (key == target).then_some(0);
    }
    let aliased = spec
        .strip_prefix("@/")
        .or_else(|| spec.strip_prefix("~/"))
        .or_else(|| spec.strip_prefix("src/").map(|_| spec));
    let tail: Vec<&str> = strip_script_ext(aliased?)
        .split('/')
        .filter(|s| !s.is_empty() && *s != "index")
        .collect();
    if tail.is_empty() || !module_ends_with(&key, &tail) {
        return None;
    }
    Some(u8::from(key.len() != tail.len()))
}

/// Test-only code: a `tests/` directory, a `*_test(s)` file or a `test_*` file.
fn is_test_path(path: &str) -> bool {
    let comps = components(path);
    let Some(file) = comps.last() else {
        return false;
    };
    let stem = stem(file);
    comps[..comps.len() - 1].contains(&"tests")
        || stem.ends_with("_tests")
        || stem.ends_with("_test")
        || stem.starts_with("test_")
        || stem == "tests"
}

fn common_dir_depth(a: &str, b: &str) -> usize {
    dir_components(a)
        .iter()
        .zip(dir_components(b))
        .take_while(|(x, y)| **x == *y)
        .count()
}

impl ResolutionIndex {
    pub fn build(symbols: &[SymbolRecord]) -> Self {
        // Ids make duplicate names resolve the same way whichever query fetched them.
        let mut ordered: Vec<&SymbolRecord> = symbols.iter().collect();
        ordered.sort_by_key(|s| s.id);
        ordered.dedup_by_key(|s| s.id);
        let mut per_file: HashMap<&str, Vec<&SymbolRecord>> = HashMap::new();
        for s in &ordered {
            per_file.entry(s.file_path.as_str()).or_default().push(s);
        }
        let mut owners: HashMap<i64, String> = HashMap::new();
        for file_symbols in per_file.values() {
            owners.extend(owners_in_file(file_symbols));
        }
        let mut index = Self {
            by_name: HashMap::new(),
            by_file_and_name: HashMap::new(),
            by_module_and_name: HashMap::new(),
            by_owner_and_name: HashMap::new(),
            info: HashMap::with_capacity(ordered.len()),
        };
        for s in ordered {
            index.by_name.entry(s.name.clone()).or_default().push(s.id);
            index
                .by_file_and_name
                .insert((s.file_path.clone(), s.name.clone()), s.id);
            let owner = owners.remove(&s.id);
            if let Some(owner) = &owner {
                index
                    .by_owner_and_name
                    .entry((owner.clone(), s.name.clone()))
                    .or_default()
                    .push(s.id);
            }
            index.info.insert(
                s.id,
                SymInfo {
                    file: s.file_path.clone(),
                    owner,
                },
            );
            if let Some(mod_name) = module_name_for_path(&s.file_path) {
                index
                    .by_module_and_name
                    .entry((mod_name, s.name.clone()))
                    .or_default()
                    .push(s.id);
            }
        }
        index
    }

    pub fn src_id(&self, file_path: &str, src_name: &str) -> Option<i64> {
        self.by_file_and_name
            .get(&(file_path.to_string(), src_name.to_string()))
            .copied()
    }

    fn file_of(&self, id: i64) -> &str {
        self.info.get(&id).map_or("", |i| i.file.as_str())
    }

    fn owner_of(&self, id: i64) -> Option<&str> {
        self.info.get(&id).and_then(|i| i.owner.as_deref())
    }

    /// Candidates with `name` that are not members of a type (free functions, classes, ...).
    fn free_named(&self, name: &str) -> Vec<i64> {
        self.by_name
            .get(name)
            .map(|ids| {
                ids.iter()
                    .copied()
                    .filter(|id| self.owner_of(*id).is_none())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Resolve one hint, appending its edges.
    pub fn resolve(&self, h: &StoredEdgeHint, resolved: &mut Vec<EdgeRecord>) {
        let Some(src_id) = self.src_id(&h.file_path, &h.src_name) else {
            return;
        };
        let lang = Lang::of(&h.file_path);
        let mut emit = Emitter {
            src_id,
            kind: h.kind,
            out: resolved,
        };
        // Route and other non-call hints keep their own target encodings (`rails:Users#index`).
        if lang == Lang::Other || h.kind != sch_core::EdgeKind::Calls {
            self.resolve_legacy(h, &mut emit);
            return;
        }
        match parse_call_target(&h.dst_name) {
            CallTarget::Bare(name) => self.resolve_bare(h, src_id, name, &mut emit),
            CallTarget::Member(name) => self.resolve_member(h, src_id, name, &mut emit),
            CallTarget::SelfMember(name) => self.resolve_self_member(h, src_id, name, &mut emit),
            CallTarget::OwnerMember { owner, name } => {
                self.resolve_owner_member(h, owner, name, &mut emit)
            }
            CallTarget::Path(segs) if lang == Lang::Rust => {
                self.resolve_rust_path(h, src_id, &segs, &mut emit)
            }
            CallTarget::Path(_) => {}
            CallTarget::Import { spec, owner, name } if lang != Lang::Rust => {
                self.resolve_import(h, lang, spec, owner, name, &mut emit)
            }
            CallTarget::Import { .. } => {}
        }
    }

    fn resolve_bare(&self, h: &StoredEdgeHint, src_id: i64, name: &str, emit: &mut Emitter<'_>) {
        let free = self.free_named(name);
        let local: Vec<i64> = free
            .iter()
            .copied()
            .filter(|id| self.file_of(*id) == h.file_path)
            .collect();
        if let Some(&dst) = local.last() {
            if dst != src_id {
                emit.edge(dst, SAME_FILE);
            }
            return;
        }
        // A bare name of another file reaches the caller through a glob import or the
        // prelude, so for Rust it names something of the caller's own crate.
        let free = if Lang::of(&h.file_path) == Lang::Rust {
            let caller = RustLoc::of(&h.file_path);
            free.into_iter()
                .filter(|id| RustLoc::of(self.file_of(*id)).package_root == caller.package_root)
                .collect()
        } else {
            free
        };
        emit.candidates(free, src_id, 0.92, 0.7);
    }

    fn resolve_member(&self, h: &StoredEdgeHint, src_id: i64, name: &str, emit: &mut Emitter<'_>) {
        let caller_loc = (Lang::of(&h.file_path) == Lang::Rust).then(|| RustLoc::of(&h.file_path));
        let caller_is_test = is_test_path(&h.file_path);
        let methods: Vec<i64> = self
            .by_name
            .get(name)
            .map(|ids| {
                ids.iter()
                    .copied()
                    .filter(|id| self.owner_of(*id).is_some())
                    // A method of another crate is not reachable without a path or an import
                    // naming that crate, and a test helper is not called by production code.
                    .filter(|id| {
                        caller_loc.as_ref().is_none_or(|c| {
                            RustLoc::of(self.file_of(*id)).package_root == c.package_root
                        })
                    })
                    .filter(|id| caller_is_test || !is_test_path(self.file_of(*id)))
                    .collect()
            })
            .unwrap_or_default();
        let local: Vec<i64> = methods
            .iter()
            .copied()
            .filter(|id| self.file_of(*id) == h.file_path)
            .collect();
        let pool = if local.is_empty() { methods } else { local };
        // Without the receiver's type the name is all there is: a name that several types
        // define says nothing, so only a single definition becomes an (inferred) edge.
        if pool.len() == 1 {
            emit.candidates(pool, src_id, UNKNOWN_RECEIVER_UNIQUE, AMBIGUOUS);
        }
    }

    /// Members of `owner` named `name`: those in the caller's file when it has any, else in
    /// the caller's crate (Rust) or anywhere.
    fn owner_members(&self, h: &StoredEdgeHint, owner: &str, name: &str) -> Vec<i64> {
        let all = self
            .by_owner_and_name
            .get(&(owner.to_string(), name.to_string()))
            .cloned()
            .unwrap_or_default();
        let local: Vec<i64> = all
            .iter()
            .copied()
            .filter(|id| self.file_of(*id) == h.file_path)
            .collect();
        if !local.is_empty() {
            return local;
        }
        if Lang::of(&h.file_path) == Lang::Rust {
            let caller = RustLoc::of(&h.file_path);
            return all
                .into_iter()
                .filter(|id| RustLoc::of(self.file_of(*id)).package_root == caller.package_root)
                .collect();
        }
        all
    }

    fn resolve_self_member(
        &self,
        h: &StoredEdgeHint,
        src_id: i64,
        name: &str,
        emit: &mut Emitter<'_>,
    ) {
        let Some(owner) = self.owner_of(src_id) else {
            return;
        };
        emit.candidates(
            self.owner_members(h, owner, name),
            src_id,
            PINNED,
            AMBIGUOUS,
        );
    }

    fn resolve_owner_member(
        &self,
        h: &StoredEdgeHint,
        owner: &str,
        name: &str,
        emit: &mut Emitter<'_>,
    ) {
        let members = self.owner_members(h, owner, name);
        let in_file = members.iter().all(|id| self.file_of(*id) == h.file_path);
        let unique = if in_file { PINNED } else { 0.9 };
        emit.candidates(members, emit.src_id, unique, AMBIGUOUS);
    }

    fn resolve_rust_path(
        &self,
        h: &StoredEdgeHint,
        src_id: i64,
        segs: &[&str],
        emit: &mut Emitter<'_>,
    ) {
        let Some((&leaf, qual)) = segs.split_last() else {
            return;
        };
        if qual.is_empty() {
            return self.resolve_bare(h, src_id, leaf, emit);
        }
        let caller = RustLoc::of(&h.file_path);
        let owner_seg = qual
            .last()
            .filter(|s| s.chars().next().is_some_and(char::is_uppercase));
        if qual == ["Self"] {
            let Some(owner) = self.owner_of(src_id) else {
                return;
            };
            return emit.candidates(
                self.owner_members(h, owner, leaf),
                src_id,
                PINNED,
                AMBIGUOUS,
            );
        }
        let (pool, module_qual): (Vec<i64>, &[&str]) = match owner_seg {
            Some(owner) => (
                self.by_owner_and_name
                    .get(&((*owner).to_string(), leaf.to_string()))
                    .cloned()
                    .unwrap_or_default(),
                &qual[..qual.len() - 1],
            ),
            None => (self.free_named(leaf), qual),
        };
        let pool_all = pool.clone();
        let mut scored: Vec<(u8, i64)> = pool
            .into_iter()
            .filter_map(|id| {
                let cand = RustLoc::of(self.file_of(id));
                if module_qual.is_empty() {
                    return (cand.package_root == caller.package_root).then_some((0, id));
                }
                let tier = rust_module_tier(module_qual, &cand, &caller).or_else(|| {
                    // `super::f` written inside an inline `mod tests { .. }` names the
                    // enclosing file's own item.
                    (module_qual[0] == "super"
                        && module_qual.len() == 1
                        && self.file_of(id) == h.file_path)
                        .then_some(0)
                });
                tier.map(|t| (t, id))
            })
            .collect();
        let best = scored.iter().map(|(t, _)| *t).min();
        scored.retain(|(t, _)| Some(*t) == best);
        let mut ids: Vec<i64> = scored.into_iter().map(|(_, id)| id).collect();
        let local: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| self.file_of(*id) == h.file_path)
            .collect();
        if module_qual.is_empty() && !local.is_empty() {
            ids = local;
        }
        if ids.is_empty() && !module_qual.is_empty() {
            return self.resolve_rust_in_crate(&caller, module_qual[0], pool_all, src_id, emit);
        }
        emit.candidates(ids, src_id, PINNED, AMBIGUOUS);
    }

    /// The module tree is not always the file tree (`#[path]` test modules, `pub use`
    /// re-exports, renamed modules). A qualifier that names the caller's own crate (`crate`,
    /// `self`, `super`) or a project crate still bounds the search to that crate; a single
    /// definition there is an inferred edge, several are not guessed between.
    fn resolve_rust_in_crate(
        &self,
        caller: &RustLoc,
        head: &str,
        pool: Vec<i64>,
        src_id: i64,
        emit: &mut Emitter<'_>,
    ) {
        let crate_local = matches!(head, "crate" | "self" | "super");
        let mut in_crate: Vec<i64> = pool
            .into_iter()
            .filter(|id| *id != src_id)
            .filter(|id| {
                let cand = RustLoc::of(self.file_of(*id));
                if crate_local {
                    cand.package_root == caller.package_root
                } else {
                    !head.is_empty() && cand.crate_name == head
                }
            })
            .collect();
        in_crate.sort_unstable();
        in_crate.dedup();
        if in_crate.len() == 1 {
            emit.edge(in_crate[0], IN_CRATE_UNIQUE);
        }
    }

    fn resolve_import(
        &self,
        h: &StoredEdgeHint,
        lang: Lang,
        spec: &str,
        owner: Option<&str>,
        name: &str,
        emit: &mut Emitter<'_>,
    ) {
        let pool: Vec<i64> = match owner {
            Some(owner) => self
                .by_owner_and_name
                .get(&(owner.to_string(), name.to_string()))
                .cloned()
                .unwrap_or_default(),
            None => self.free_named(name),
        };
        let tier = |file: &str| match lang {
            Lang::Python => python_import_tier(spec, file, &h.file_path),
            _ => script_import_tier(spec, file, &h.file_path),
        };
        let wanted_lang = if lang == Lang::Python {
            Lang::Python
        } else {
            Lang::Script
        };
        let mut scored: Vec<(u8, i64)> = pool
            .into_iter()
            .filter(|id| Lang::of(self.file_of(*id)) == wanted_lang)
            .filter_map(|id| tier(self.file_of(id)).map(|t| (t, id)))
            .collect();
        let best = scored.iter().map(|(t, _)| *t).min();
        scored.retain(|(t, _)| Some(*t) == best);
        let mut ids: Vec<i64> = scored.into_iter().map(|(_, id)| id).collect();
        // Several files end in the same module path (one tree checked out twice): the one
        // nearest the caller wins only when it is strictly nearest.
        if ids.len() > 1 {
            let depth = |id: &i64| common_dir_depth(self.file_of(*id), &h.file_path);
            if let Some(max) = ids.iter().map(depth).max() {
                ids.retain(|id| depth(id) == max);
            }
        }
        emit.candidates(ids, emit.src_id, PINNED, AMBIGUOUS);
    }

    /// Languages without import extraction: the name-based rules that predate qualified paths.
    fn resolve_legacy(&self, h: &StoredEdgeHint, emit: &mut Emitter<'_>) {
        let src_id = emit.src_id;
        // 0. Explicitly module-qualified call (`other::format`) resolves to the target module first
        if let Some((qual, sym_name)) = h.dst_name.rsplit_once("::") {
            if let Some(mod_targets) = self
                .by_module_and_name
                .get(&(qual.to_string(), sym_name.to_string()))
            {
                let conf = if mod_targets.len() == 1 { 0.96 } else { 0.85 };
                for &dst_id in mod_targets.iter().take(4).filter(|&&d| d != src_id) {
                    emit.edge(dst_id, conf);
                }
                return;
            }
            if let Some(targets) = self.by_name.get(sym_name)
                && targets.len() <= MAX_CANDIDATES
            {
                let conf = if targets.len() == 1 { 0.88 } else { 0.65 };
                let elsewhere = targets
                    .iter()
                    .filter(|&&d| d != src_id && self.file_of(d) != h.file_path)
                    .take(4);
                for &dst_id in elsewhere {
                    emit.edge(dst_id, conf);
                }
            }
            return;
        }
        // 1. Prefer same-file target first for unqualified calls (highest precision)
        if let Some(&local_dst) = self
            .by_file_and_name
            .get(&(h.file_path.clone(), h.dst_name.clone()))
        {
            if local_dst != src_id {
                emit.edge(local_dst, SAME_FILE);
            }
            return;
        }
        // 2. Cross-file fallback only for low-ambiguity symbol names (<= 6 definitions)
        if let Some(targets) = self.by_name.get(&h.dst_name)
            && targets.len() <= MAX_CANDIDATES
        {
            let conf = if targets.len() == 1 { 0.92 } else { 0.7 };
            for &dst_id in targets.iter().take(4).filter(|&&d| d != src_id) {
                emit.edge(dst_id, conf);
            }
        }
    }
}

struct Emitter<'a> {
    src_id: i64,
    kind: sch_core::EdgeKind,
    out: &'a mut Vec<EdgeRecord>,
}

impl Emitter<'_> {
    fn edge(&mut self, dst_id: i64, confidence: f64) {
        self.out.push(EdgeRecord {
            src_id: self.src_id,
            dst_id,
            kind: self.kind,
            provenance: EdgeProvenance::Extracted,
            confidence,
        });
    }

    /// One candidate is an edge at `unique`; several are listed, all at `several`, none
    /// preferred; too many name nothing.
    fn candidates(&mut self, mut ids: Vec<i64>, src_id: i64, unique: f64, several: f64) {
        ids.sort_unstable();
        ids.dedup();
        ids.retain(|id| *id != src_id);
        if ids.is_empty() || ids.len() > MAX_CANDIDATES {
            return;
        }
        let confidence = if ids.len() == 1 { unique } else { several };
        for id in ids.into_iter().take(MAX_EDGES) {
            self.edge(id, confidence);
        }
    }
}

#[cfg(test)]
mod tests;
