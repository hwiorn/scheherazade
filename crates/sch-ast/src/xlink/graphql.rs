//! GraphQL: root fields of `.graphql` schemas as `graphql_field` symbols named `Type.field`,
//! the root fields each operation document selects, and the resolvers that implement them.
//!
//! Port of Auryn's GraphQL seam (MIT), which keys everything on the ROOT coordinate
//! (`Query`/`Mutation`/`Subscription` + field; nested fields are out of scope there and here):
//!
//! * schema, `packages/core/src/auryn/core/graphql_seam.py` `parse_sdl` L~120-165: strings and
//!   comments neutralised first (`_strip`), `type`/`extend type` heads (`_TYPE_HEAD`), the body
//!   brace found past `implements` lists and directive arguments (`_body_brace`), directives
//!   and argument lists dropped before fields are read (`_FIELD`).
//! * operations, `operation_root_fields`: the definition's leading keyword picks the root, an
//!   anonymous `{ .. }` is a query, the root selection skips nested selections, arguments and
//!   directives, an alias gives way to the real field, inline fragments and same-document named
//!   spreads of the root type expand (cycle guarded). Documents come from `gql`/`graphql` tagged
//!   templates and `gql("...")` calls (`_TAGGED_TEMPLATE`, `_GQL_CALL_*`); a document held in
//!   a module-level constant reaches the functions that mention the constant
//!   (`assigned_name`, stitch.py `_module_facts` L397-425).
//! * resolvers, stitch.py: Ariadne `@query.field("x")` (`_ARIADNE_FIELD` L53,
//!   `_resolver_decorator_edges` L605-619), resolver-map literals `Query: { x: fn, y() {} }`
//!   (`_MAP_TYPE_BLOCK` L51, `_object_entries` L709-780), and class conventions (`Query` /
//!   `QueryType` owner, method `x`, `resolve_x` or camelCase; `_coordinate_candidates`
//!   L594-602). Inline arrow entries have no symbol to hang an edge on and are skipped.

use super::mask::{C_LIKE, GO, GRAPHQL, HASH, mask};
use super::{
    Definition, definition_symbol, fact, go_receiver, innermost_callable, is_callable, line_at,
    unique_name,
};
use crate::ExtractedEdgeHint;
use regex::Regex;
use sch_core::SymbolRecord;
use sch_core::xlink::{
    FAMILY_GRAPHQL_OP, FAMILY_GRAPHQL_RESOLVER, GRAPHQL_FIELD_KIND, GRAPHQL_MODE_CONVENTION,
    GRAPHQL_MODE_EXPLICIT,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

const ROOTS: [&str; 3] = ["Query", "Mutation", "Subscription"];

fn root_for_keyword(word: &str) -> Option<&'static str> {
    match word {
        "query" => Some("Query"),
        "mutation" => Some("Mutation"),
        "subscription" => Some("Subscription"),
        _ => None,
    }
}

static OPERATION_HEAD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^(query|mutation|subscription|fragment)\b"));
static FRAGMENT_HEAD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^fragment\s+([A-Za-z_]\w*)\s+on\s+([A-Za-z_]\w*)"));
static TYPE_HEAD: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(?:extend\s+)?(?:type|interface)\s+([A-Za-z_]\w*)"));
static DEF_WORD: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^(?:type|interface|input|enum|scalar|union|schema|directive|extend|fragment|query|mutation|subscription)\b",
    )
});
static FIELD: LazyLock<Regex> = LazyLock::new(|| re(r"([A-Za-z_]\w*)\s*:\s*([\[\]!\w]+)"));
static SDL_DEF: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"(?:^|[\s}])(?:extend\s+)?(?:type|interface|input|enum|scalar|union|directive)\s+[A-Za-z_@]|(?:^|[\s}])(?:extend\s+)?schema\s*[{@]",
    )
});

/// Index of the bracket closing the one at `open`; the text length when it never closes.
fn matching(b: &[u8], open: usize, o: u8, c: u8) -> usize {
    let mut depth = 0usize;
    for (i, ch) in b.iter().enumerate().skip(open) {
        if *ch == o {
            depth += 1;
        } else if *ch == c {
            depth -= 1;
            if depth == 0 {
                return i;
            }
        }
    }
    b.len()
}

fn is_ident_start(c: u8) -> bool {
    c.is_ascii_alphabetic() || c == b'_'
}

fn read_ident(b: &[u8], from: usize) -> usize {
    let mut j = from;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
        j += 1;
    }
    j
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b',') {
        i += 1;
    }
    i
}

/// `text` with every balanced `(...)` group and every directive `@name(...)` blanked, same length.
fn blank_args_and_directives(text: &str) -> String {
    let b = text.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'(' {
            let end = matching(b, i, b'(', b')').min(b.len() - 1);
            out[i..=end].fill(b' ');
            i = end + 1;
        } else if b[i] == b'@' {
            let mut end = read_ident(b, i + 1);
            let after = skip_ws(b, end);
            if b.get(after) == Some(&b'(') {
                end = matching(b, after, b'(', b')').min(b.len() - 1) + 1;
            }
            out[i..end].fill(b' ');
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

/// The `{` opening the body of a type whose header ends at `i`, past `implements A & B` and
/// directive arguments; `None` when the next definition starts first (a header without a body).
/// Port of `_body_brace`.
fn body_brace(text: &str, mut i: usize) -> Option<usize> {
    let b = text.as_bytes();
    let mut after_implements = false;
    while i < b.len() {
        match b[i] {
            b'{' => return Some(i),
            b'(' => i = matching(b, i, b'(', b')') + 1,
            b'&' => {
                after_implements = true;
                i += 1;
            }
            c if is_ident_start(c)
                && (i == 0
                    || !(b[i - 1].is_ascii_alphanumeric()
                        || b[i - 1] == b'_'
                        || b[i - 1] == b'@')) =>
            {
                let j = read_ident(b, i);
                let word = &text[i..j];
                let directive = i > 0 && b[i - 1] == b'@';
                if word == "implements" {
                    after_implements = true;
                } else if after_implements && !directive {
                    let k = skip_ws(b, j);
                    after_implements = b.get(k) == Some(&b'&');
                } else if DEF_WORD.is_match(&text[i..]) {
                    return None;
                }
                i = j;
            }
            _ => i += 1,
        }
    }
    None
}

/// Root fields declared by an SDL document: `(Type, field, byte offset of the field)`.
fn sdl_root_fields(text: &str) -> Vec<(String, String, usize)> {
    let masked = mask(text, &GRAPHQL);
    let b = masked.as_bytes();
    let mut out = Vec::new();
    for head in TYPE_HEAD.captures_iter(&masked) {
        let (Some(whole), Some(name)) = (head.get(0), head.get(1)) else {
            continue;
        };
        let name = name.as_str();
        if !ROOTS.contains(&name) || whole.as_str().contains("interface") {
            continue;
        }
        let Some(open) = body_brace(&masked, whole.end()) else {
            continue;
        };
        let close = matching(b, open, b'{', b'}');
        let body = &masked[open + 1..close.min(masked.len())];
        let flat = blank_args_and_directives(body);
        for f in FIELD.captures_iter(&flat) {
            if let Some(field) = f.get(1) {
                out.push((
                    name.to_string(),
                    field.as_str().to_string(),
                    open + 1 + field.start(),
                ));
            }
        }
    }
    out
}

pub(super) fn field_symbols(
    rel_path: &str,
    source: &str,
    file_id: i64,
    weight: f64,
) -> Vec<SymbolRecord> {
    sdl_root_fields(source)
        .into_iter()
        .map(|(ty, field, at)| {
            let line = source[at..].lines().next().unwrap_or("").trim().to_string();
            definition_symbol(
                file_id,
                rel_path,
                weight,
                Definition {
                    name: &format!("{ty}.{field}"),
                    kind: GRAPHQL_FIELD_KIND,
                    signature: line,
                    span: (at, at + field.len()),
                    line: line_at(source, at),
                },
            )
        })
        .collect()
}

/// Does the text define a schema rather than an operation? Only top-level definition headers
/// count, so an operation selecting a field named `type` stays an operation (`is_sdl`).
fn is_sdl(text: &str) -> bool {
    let masked = mask(text, &GRAPHQL);
    let b = masked.as_bytes();
    let mut flat = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' {
            i = matching(b, i, b'{', b'}') + 1;
            flat.extend_from_slice(b" {} ");
        } else {
            flat.push(b[i]);
            i += 1;
        }
    }
    SDL_DEF.is_match(&String::from_utf8_lossy(&flat))
}

/// Fragments of one document: name -> (type condition, selection body).
type Fragments = HashMap<String, (String, String)>;

/// The root fields an operation document selects, `(root type, field)`.
fn operation_root_fields(text: &str) -> Vec<(&'static str, String)> {
    let masked = mask(text, &GRAPHQL);
    let b = masked.as_bytes();
    let mut defs: Vec<(String, String)> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        i = skip_ws(b, i);
        let start = i;
        let mut j = i;
        while j < b.len() && b[j] != b'{' {
            if b[j] == b'(' {
                j = matching(b, j, b'(', b')');
            }
            j += 1;
        }
        if j >= b.len() {
            break;
        }
        let close = matching(b, j, b'{', b'}');
        defs.push((
            masked[start..j].trim().to_string(),
            masked[j + 1..close.min(masked.len())].to_string(),
        ));
        i = close + 1;
    }
    let mut fragments = Fragments::new();
    for (header, body) in &defs {
        if let Some(c) = FRAGMENT_HEAD.captures(header) {
            fragments.insert(c[1].to_string(), (c[2].to_string(), body.clone()));
        }
    }
    let mut out: Vec<(&'static str, String)> = Vec::new();
    for (header, body) in &defs {
        let root = match OPERATION_HEAD.captures(header) {
            Some(c) if &c[1] == "fragment" => continue,
            Some(c) => root_for_keyword(&c[1]),
            None if header.is_empty() => Some("Query"),
            None => None,
        };
        let Some(root) = root else { continue };
        let mut fields = Vec::new();
        root_selection(body, root, &fragments, &mut Vec::new(), &mut fields);
        for f in fields {
            if !out.contains(&(root, f.clone())) {
                out.push((root, f));
            }
        }
    }
    out
}

/// Fields at depth one of `body`. Port of `_root_selection` / `_expand_root`.
fn root_selection(
    body: &str,
    root: &str,
    fragments: &Fragments,
    visiting: &mut Vec<String>,
    out: &mut Vec<String>,
) {
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        i = skip_ws(b, i);
        let Some(&c) = b.get(i) else { break };
        match c {
            b'(' => i = matching(b, i, b'(', b')') + 1,
            b'{' => i = matching(b, i, b'{', b'}') + 1,
            b'@' => {
                i = skip_ws(b, read_ident(b, i + 1));
                if b.get(i) == Some(&b'(') {
                    i = matching(b, i, b'(', b')') + 1;
                }
            }
            b'.' if body[i..].starts_with("...") => {
                i = skip_ws(b, i + 3);
                let word_end = read_ident(b, i);
                let word = &body[i..word_end];
                let mut condition: Option<&str> = None;
                if word == "on" {
                    let t = skip_ws(b, word_end);
                    let t_end = read_ident(b, t);
                    condition = Some(&body[t..t_end]);
                    i = t_end;
                } else if !word.is_empty() {
                    if let Some((on, frag_body)) = fragments.get(word)
                        && on == root
                        && !visiting.iter().any(|v| v == word)
                    {
                        visiting.push(word.to_string());
                        root_selection(frag_body, root, fragments, visiting, out);
                        visiting.pop();
                    }
                    i = word_end;
                    continue;
                }
                i = skip_ws(b, i);
                while b.get(i) == Some(&b'@') {
                    i = skip_ws(b, read_ident(b, i + 1));
                    if b.get(i) == Some(&b'(') {
                        i = skip_ws(b, matching(b, i, b'(', b')') + 1);
                    }
                }
                if b.get(i) == Some(&b'{') {
                    let close = matching(b, i, b'{', b'}');
                    if condition.is_none_or(|t| t == root) {
                        root_selection(
                            &body[i + 1..close.min(body.len())],
                            root,
                            fragments,
                            visiting,
                            out,
                        );
                    }
                    i = close + 1;
                }
            }
            c if is_ident_start(c) => {
                let end = read_ident(b, i);
                let mut name = &body[i..end];
                let after = skip_ws(b, end);
                i = end;
                if b.get(after) == Some(&b':') {
                    let real = skip_ws(b, after + 1);
                    let real_end = read_ident(b, real);
                    if real_end > real {
                        name = &body[real..real_end];
                        i = real_end;
                    }
                }
                out.push(name.to_string());
            }
            _ => i += 1,
        }
    }
}

// ---- documents inside host code ----

static TAGGED: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:gql|graphql)\s*`([^`]*)`"));
static CALL_TRIPLE: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?s)\bgql\s*\(\s*[rRbBuU]?(?:"""(.*?)"""|'''(.*?)''')\s*\)"#));
static CALL_QUOTED: LazyLock<Regex> =
    LazyLock::new(|| re(r#"\bgql\s*\(\s*(?:"((?:[^"\\\n]|\\.)*)"|'((?:[^'\\\n]|\\.)*)')\s*\)"#));
static ASSIGNED: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?:\b(?:const|let|var)\s+)?([A-Za-z_]\w*)\s*(?::[^=\n]+)?=\s*$"));
static GATE: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)graphql|gql|apollo|graphene|strawberry|ariadne"));

struct Document<'a> {
    text: &'a str,
    start: usize,
}

fn documents<'a>(source: &'a str, masked: &str) -> Vec<Document<'a>> {
    let mut out = Vec::new();
    for pat in [&*TAGGED, &*CALL_TRIPLE, &*CALL_QUOTED] {
        for c in pat.captures_iter(masked) {
            if let (Some(whole), Some(inner)) = (c.get(0), c.iter().skip(1).flatten().next()) {
                out.push(Document {
                    text: &source[inner.start()..inner.end()],
                    start: whole.start(),
                });
            }
        }
    }
    out
}

/// Operation facts and resolver facts of one host file.
pub(super) fn facts(lang: &str, source: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    if !GATE.is_match(source) {
        return Vec::new();
    }
    if lang == "go" {
        return convention_facts(lang, &mask(source, &GO), symbols);
    }
    let (syntax, is_js) = match lang {
        "python" | "ruby" => (&HASH, false),
        "typescript" | "tsx" | "javascript" | "jsx" => (&C_LIKE, true),
        _ => return Vec::new(),
    };
    let masked = mask(source, syntax);
    let mut out = operation_facts(source, &masked, symbols);
    match lang {
        "python" => out.extend(ariadne_facts(&masked, symbols)),
        _ if is_js => out.extend(resolver_map_facts(&masked, symbols)),
        _ => {}
    }
    if matches!(lang, "python" | "ruby") {
        out.extend(convention_facts(lang, &masked, symbols));
    }
    out
}

fn operation_facts(source: &str, masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let mut out = Vec::new();
    let mut seen: BTreeSet<(String, String, String)> = BTreeSet::new();
    let mut push =
        |owner: &SymbolRecord, root: &str, field: &str, out: &mut Vec<ExtractedEdgeHint>| {
            if unique_name(symbols, &owner.name).is_some()
                && seen.insert((owner.name.clone(), root.to_string(), field.to_string()))
            {
                out.push(fact(&owner.name, FAMILY_GRAPHQL_OP, &[root, field]));
            }
        };
    for doc in documents(source, masked) {
        if is_sdl(doc.text) {
            continue;
        }
        let fields = operation_root_fields(doc.text);
        if fields.is_empty() {
            continue;
        }
        if let Some(owner) = innermost_callable(symbols, doc.start) {
            for (root, field) in &fields {
                push(owner, root, field, &mut out);
            }
            continue;
        }
        let mut from = doc.start.saturating_sub(300);
        while !masked.is_char_boundary(from) {
            from += 1;
        }
        let before = &masked[from..doc.start];
        let Some(name) = ASSIGNED.captures(before).map(|c| c[1].to_string()) else {
            continue;
        };
        let mention = re(&format!(r"\b{}\b", regex::escape(&name)));
        for owner in symbols.iter().filter(|s| is_callable(s)) {
            let body = masked.get(owner.byte_start..owner.byte_end).unwrap_or("");
            if mention.is_match(body) {
                for (root, field) in &fields {
                    push(owner, root, field, &mut out);
                }
            }
        }
    }
    out
}

static ARIADNE: LazyLock<Regex> = LazyLock::new(|| {
    re(r#"@(\w+)\.field\(\s*['"]([^'"]+)['"]\s*\)\s*(?:@[^\n]*\n\s*)*(?:async\s+)?def\s+(\w+)"#)
});

fn ariadne_facts(masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    ARIADNE
        .captures_iter(masked)
        .filter_map(|c| {
            let root = root_for_keyword(&c[1].to_ascii_lowercase())?;
            let owner = unique_name(symbols, &c[3])?;
            Some(fact(
                &owner.name,
                FAMILY_GRAPHQL_RESOLVER,
                &[GRAPHQL_MODE_EXPLICIT, root, &c[2]],
            ))
        })
        .collect()
}

static MAP_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| re(r"\b(Query|Mutation|Subscription)\s*:\s*\{"));

/// Top-level entries of an object literal body: `(key, bare identifier value | None, is method)`.
fn object_entries(body: &str) -> Vec<(String, Option<String>, bool)> {
    let b = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        i = skip_ws(b, i);
        let (key, key_end) = match b.get(i) {
            Some(b'"') | Some(b'\'') => {
                let q = b[i];
                let end = b[i + 1..]
                    .iter()
                    .position(|c| *c == q)
                    .map_or(b.len(), |p| i + 1 + p);
                (
                    body[i + 1..end.min(b.len())].to_string(),
                    (end + 1).min(b.len()),
                )
            }
            Some(c) if is_ident_start(*c) => {
                let end = read_ident(b, i);
                (body[i..end].to_string(), end)
            }
            Some(_) => {
                i += 1;
                continue;
            }
            None => break,
        };
        let mut key = key;
        let mut j = skip_ws(b, key_end);
        if key == "async" && b.get(j).is_some_and(|c| is_ident_start(*c)) {
            let end = read_ident(b, j);
            key = body[j..end].to_string();
            j = skip_ws(b, end);
        }
        match b.get(j) {
            Some(b'(') => {
                let after_args = skip_ws(b, matching(b, j, b'(', b')') + 1);
                i = if b.get(after_args) == Some(&b'{') {
                    matching(b, after_args, b'{', b'}') + 1
                } else {
                    after_args
                };
                out.push((key, None, true));
            }
            Some(b':') => {
                let v = skip_ws(b, j + 1);
                let v_end = read_ident(b, v);
                let after = (v_end..b.len())
                    .find(|k| !b[*k].is_ascii_whitespace())
                    .unwrap_or(b.len());
                let bare = v_end > v && matches!(b.get(after), None | Some(b','));
                out.push((key, bare.then(|| body[v..v_end].to_string()), false));
                i = v;
                while i < b.len() && b[i] != b',' {
                    i = match b[i] {
                        b'(' => matching(b, i, b'(', b')') + 1,
                        b'{' => matching(b, i, b'{', b'}') + 1,
                        b'[' => matching(b, i, b'[', b']') + 1,
                        _ => i + 1,
                    };
                }
            }
            _ => {
                out.push((key.clone(), Some(key), false));
                i = j;
            }
        }
    }
    out
}

fn resolver_map_facts(masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let b = masked.as_bytes();
    let mut out = Vec::new();
    for c in MAP_BLOCK.captures_iter(masked) {
        let (Some(whole), Some(root)) = (c.get(0), c.get(1)) else {
            continue;
        };
        let open = whole.end() - 1;
        let close = matching(b, open, b'{', b'}').min(masked.len());
        for (key, value, is_method) in object_entries(&masked[open + 1..close]) {
            let owner = if is_method {
                symbols
                    .iter()
                    .filter(|s| s.name == key && s.kind == "method")
                    .filter(|s| s.byte_start > open && s.byte_end <= close + 1)
                    .collect::<Vec<_>>()
            } else {
                value
                    .iter()
                    .flat_map(|v| {
                        symbols
                            .iter()
                            .filter(move |s| is_callable(s) && s.name == *v)
                    })
                    .collect()
            };
            let [owner] = owner.as_slice() else { continue };
            if unique_name(symbols, &owner.name).is_some() {
                out.push(fact(
                    &owner.name,
                    FAMILY_GRAPHQL_RESOLVER,
                    &[GRAPHQL_MODE_EXPLICIT, root.as_str(), &key],
                ));
            }
        }
    }
    out
}

fn camel(snake: &str) -> String {
    let mut parts = snake.split('_').filter(|p| !p.is_empty());
    let mut out = parts.next().unwrap_or("").to_string();
    for p in parts {
        let mut cs = p.chars();
        if let Some(f) = cs.next() {
            out.extend(f.to_uppercase());
            out.push_str(cs.as_str());
        }
    }
    out
}

/// The root type a class or struct named `owner` stands for. Port of `_owner_types` (stitch.py
/// L580-591): the last segment of a `::` or `.` path, `QueryType` (graphql-ruby), `queryResolver`
/// (Go gqlgen) and `<Type>Resolver`; compared ignoring case, as `get_convention` L311-312 does.
fn owner_root(owner: &str) -> Option<&'static str> {
    let base = owner.rsplit([':', '.']).next().unwrap_or(owner);
    let mut names = vec![base];
    if base.len() > 4 && base.ends_with("Type") {
        names.push(&base[..base.len() - 4]);
    }
    if base.len() > 8 && base.to_ascii_lowercase().ends_with("resolver") {
        names.push(&base[..base.len() - 8]);
    }
    names
        .into_iter()
        .find_map(|n| ROOTS.iter().copied().find(|r| r.eq_ignore_ascii_case(n)))
}

/// Port of `_resolver_method_edges` / `_coordinate_candidates` (L548-602) for classes (graphene,
/// strawberry, graphql-ruby) and Go structs (gqlgen: `func (r *queryResolver) Todos`) named like
/// a root type: the method name, `resolve_x` -> `x`, snake -> camel. The schema field is found
/// at link time, ignoring case.
fn convention_facts(lang: &str, masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let mut owners: Vec<(&'static str, Vec<&SymbolRecord>)> = Vec::new();
    if lang == "go" {
        for method in symbols.iter().filter(|s| s.kind == "method") {
            let Some(root) = go_receiver(masked, method).and_then(owner_root) else {
                continue;
            };
            match owners.iter_mut().find(|(r, _)| *r == root) {
                Some((_, methods)) => methods.push(method),
                None => owners.push((root, vec![method])),
            }
        }
    } else {
        for class in symbols.iter().filter(|s| s.kind == "class") {
            let Some(root) = owner_root(&class.name) else {
                continue;
            };
            let methods = symbols
                .iter()
                .filter(|m| {
                    is_callable(m)
                        && m.byte_start > class.byte_start
                        && m.byte_end <= class.byte_end
                })
                .collect();
            owners.push((root, methods));
        }
    }
    let mut out = Vec::new();
    for (root, methods) in owners {
        for method in methods {
            if method.name.starts_with('_')
                || masked.get(method.byte_start..method.byte_end).is_none()
                || unique_name(symbols, &method.name).is_none()
            {
                continue;
            }
            let base = method.name.strip_prefix("resolve_").unwrap_or(&method.name);
            let mut cands: Vec<String> = vec![base.to_string(), camel(base)];
            cands.dedup();
            let mut parts: Vec<&str> = vec![GRAPHQL_MODE_CONVENTION, root];
            parts.extend(cands.iter().map(String::as_str));
            out.push(fact(&method.name, FAMILY_GRAPHQL_RESOLVER, &parts));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract_file;
    use sch_core::EdgeKind;
    use sch_core::xlink::decode_fact;

    fn ops(doc: &str) -> Vec<String> {
        operation_root_fields(doc)
            .into_iter()
            .map(|(r, f)| format!("{r}.{f}"))
            .collect()
    }

    #[test]
    fn schema_root_fields_survive_arguments_directives_and_descriptions() {
        let sdl = "\"\"\"type Query { no: Int }\"\"\"\n# type Query { no2: Int }\n\
                   type Query implements Node & Other @key(fields: \"id\") {\n  \"desc { }\"\n  a(x: In = {k: 1}): T @d(r: {z: 1})\n  b: [T!]!\n}\n\
                   extend type Mutation { c: T }\ntype Plain { d: T }\ninterface Query2 { e: T }\ntype Query";
        let fields: Vec<String> = sdl_root_fields(sdl)
            .into_iter()
            .map(|(t, f, _)| format!("{t}.{f}"))
            .collect();
        assert_eq!(fields, ["Query.a", "Query.b", "Mutation.c"]);
    }

    #[test]
    fn a_header_without_a_body_does_not_swallow_the_next_type() {
        let fields = sdl_root_fields("type Query\ntype Other { x: Int }\n");
        assert!(fields.is_empty(), "{fields:?}");
    }

    #[test]
    fn operations_pick_the_root_by_keyword_and_see_through_aliases_and_fragments() {
        assert_eq!(
            ops("query Q($a: Int = 1) { a b(x: 2) { c } }"),
            ["Query.a", "Query.b"]
        );
        assert_eq!(ops("{ me }"), ["Query.me"]);
        assert_eq!(ops("mutation { go(i: {a: 1}) { id } }"), ["Mutation.go"]);
        assert_eq!(ops("query { who: user(id: 1) { n } }"), ["Query.user"]);
        assert_eq!(
            ops(
                "query { ...F ... on Query { b } ... on User { no } ... @include(if: true) { d } }\nfragment F on Query { a ...F }"
            ),
            ["Query.a", "Query.b", "Query.d"]
        );
        assert_eq!(
            ops("query { ...U }\nfragment U on User { name }"),
            Vec::<String>::new()
        );
        assert_eq!(ops("fragment U on Query { a }"), Vec::<String>::new());
    }

    #[test]
    fn schema_documents_are_told_from_operations() {
        assert!(is_sdl("type Query { a: Int }"));
        assert!(is_sdl("extend schema @link(url: \"x\")"));
        assert!(!is_sdl("query { type schema }"));
    }

    fn hints(lang: &str, path: &str, src: &str) -> Vec<(String, Vec<String>)> {
        extract_file(1, path, lang, src, 1.0)
            .unwrap()
            .edge_hints
            .into_iter()
            .filter(|h| h.kind == EdgeKind::XlinkFact)
            .filter_map(|h| {
                let (fam, parts) = decode_fact(&h.dst_name)?;
                let mut all = vec![fam.to_string()];
                all.extend(parts.into_iter().map(str::to_string));
                Some((h.src_name, all))
            })
            .collect()
    }

    /// The text before a module-level document is read from 300 bytes back; that cut must never
    /// fall inside a multi-byte character, whatever the padding or the script.
    #[test]
    fn multibyte_text_before_a_module_level_document_never_splits_a_character() {
        for unit in ["가", "é", "😀", "x"] {
            for pad in 0..5 {
                let literal = unit.repeat(300 / unit.len() + 20);
                let ts = format!(
                    "import {{ gql }} from 'x/graphql';\nconst msg = \"{literal}\";\n{}\nconst Q = gql`query {{ a }}`;\nfunction use() {{ return Q; }}\n",
                    "y".repeat(pad)
                );
                for (lang, path) in [("typescript", "a.ts"), ("javascript", "a.js")] {
                    let found = hints(lang, path, &ts);
                    assert!(
                        found
                            .iter()
                            .any(|(_, parts)| parts.contains(&"Query".to_string())),
                        "{lang} unit {unit:?} pad {pad}: {found:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn documents_reach_the_function_holding_them_or_mentioning_their_constant() {
        let ts = "import { gql } from 'x/graphql';\nconst Q = gql`query { a }`;\nfunction use() { return Q; }\nfunction other() { return gql`mutation { m }`; }\nfunction idle() {}\n";
        let found = hints("typescript", "a.ts", ts);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.contains(&(
            "use".into(),
            vec![FAMILY_GRAPHQL_OP.into(), "Query".into(), "a".into()]
        )));
        assert!(found.contains(&(
            "other".into(),
            vec![FAMILY_GRAPHQL_OP.into(), "Mutation".into(), "m".into()]
        )));
    }

    /// 500 documents in 500 functions of one file each reach their own function, whatever the
    /// per-document work costs.
    #[test]
    fn a_file_with_many_documents_gives_each_function_its_own_fact() {
        let mut ts = String::from("import { gql } from 'x/graphql';\n");
        for i in 0..500 {
            ts.push_str(&format!(
                "function f{i}() {{ return gql`query {{ field{i} }}`; }}\n"
            ));
        }
        let found = hints("typescript", "a.ts", &ts);
        assert_eq!(found.len(), 500);
        for i in 0..500 {
            assert!(
                found.contains(&(
                    format!("f{i}"),
                    vec![
                        FAMILY_GRAPHQL_OP.into(),
                        "Query".into(),
                        format!("field{i}")
                    ]
                )),
                "f{i} lost its fact"
            );
        }
    }

    #[test]
    fn commented_out_documents_and_schema_literals_yield_nothing() {
        let ts = "// gql`query { a }`\nfunction f() { return gql`type Query { a: Int }`; }\n";
        assert!(hints("typescript", "a.ts", ts).is_empty());
    }

    #[test]
    fn resolver_maps_ariadne_and_class_conventions_become_resolver_facts() {
        let js = "const graphql = 1;\nfunction r() {}\nconst m = { Query: { a: r, b() {}, c: () => 1, d: other }, Mutation: { async e() {} } };\n";
        let found = hints("javascript", "a.js", js);
        let want = |n: &str, root: &str, f: &str| {
            (
                n.to_string(),
                vec![
                    FAMILY_GRAPHQL_RESOLVER.to_string(),
                    GRAPHQL_MODE_EXPLICIT.into(),
                    root.into(),
                    f.into(),
                ],
            )
        };
        assert_eq!(found.len(), 3, "{found:?}");
        assert!(found.contains(&want("r", "Query", "a")));
        assert!(found.contains(&want("b", "Query", "b")));
        assert!(found.contains(&want("e", "Mutation", "e")));
        let py = "import ariadne\n@query.field(\"search\")\ndef resolve_search():\n    pass\n";
        assert_eq!(
            hints("python", "a.py", py),
            [(
                "resolve_search".into(),
                vec![
                    FAMILY_GRAPHQL_RESOLVER.into(),
                    GRAPHQL_MODE_EXPLICIT.into(),
                    "Query".into(),
                    "search".into()
                ]
            )]
        );
        let rb = "# graphql\nclass QueryType < Base\n  def user_list\n  end\n  def _hidden\n  end\nend\n";
        assert_eq!(
            hints("ruby", "a.rb", rb),
            [(
                "user_list".into(),
                vec![
                    FAMILY_GRAPHQL_RESOLVER.into(),
                    GRAPHQL_MODE_CONVENTION.into(),
                    "Query".into(),
                    "user_list".into(),
                    "userList".into()
                ]
            )]
        );
    }

    fn convention(name: &str, root: &str, fields: &[&str]) -> (String, Vec<String>) {
        let mut parts = vec![
            FAMILY_GRAPHQL_RESOLVER.to_string(),
            GRAPHQL_MODE_CONVENTION.into(),
            root.into(),
        ];
        parts.extend(fields.iter().map(|f| f.to_string()));
        (name.into(), parts)
    }

    #[test]
    fn go_gqlgen_resolver_structs_named_after_a_root_type_bind_their_methods() {
        let go = "package graph\nimport \"github.com/99designs/gqlgen/graphql\"\n\
                  type queryResolver struct{ *Resolver }\ntype mutationResolver struct{ *Resolver }\n\
                  type todoResolver struct{ *Resolver }\ntype Resolver struct{}\n\
                  func (r *queryResolver) Todos(ctx context.Context) ([]*Todo, error) { return nil, nil }\n\
                  func (r *mutationResolver) CreateTodo(ctx context.Context) (*Todo, error) { return nil, nil }\n\
                  func (r *todoResolver) User(ctx context.Context) (*User, error) { return nil, nil }\n\
                  func (r *Resolver) Query() QueryResolver { return &queryResolver{r} }\n";
        let mut found = hints("go", "schema.resolvers.go", go);
        found.sort();
        assert_eq!(
            found,
            [
                convention("CreateTodo", "Mutation", &["CreateTodo"]),
                convention("Todos", "Query", &["Todos"]),
            ]
        );
    }

    #[test]
    fn go_resolver_look_alikes_and_duplicate_method_names_bind_nothing() {
        for owner in [
            "queryResolverX",
            "Resolver",
            "notquery",
            "queryresolvers",
            "Querys",
        ] {
            let go = format!(
                "package graph\nimport \"gqlgen\"\ntype {owner} struct{{}}\nfunc (r *{owner}) Todos() error {{ return nil }}\n"
            );
            assert!(hints("go", "a.go", &go).is_empty(), "{owner}");
        }
        let twice = "package graph\nimport \"gqlgen\"\ntype queryResolver struct{}\ntype mutationResolver struct{}\n\
                     func (r *queryResolver) Todo() error { return nil }\nfunc (r *mutationResolver) Todo() error { return nil }\n";
        assert!(hints("go", "a.go", twice).is_empty());
        let ungated = "package graph\ntype queryResolver struct{}\nfunc (r *queryResolver) Todos() error { return nil }\n";
        assert!(hints("go", "a.go", ungated).is_empty());
    }

    #[test]
    fn a_namespaced_or_suffixed_owner_name_is_read_like_auryns_owner_types() {
        let rb = "# graphql\nclass Types::QueryType < Types::Base\n  def user\n  end\nend\n";
        assert_eq!(
            hints("ruby", "a.rb", rb),
            [convention("user", "Query", &["user"])]
        );
        let py = "# graphql\nclass MutationResolver:\n    def go(self):\n        pass\n";
        assert_eq!(
            hints("python", "a.py", py),
            [convention("go", "Mutation", &["go"])]
        );
        let other = "# graphql\nclass Types::UserType < Types::Base\n  def name\n  end\nend\n";
        assert!(hints("ruby", "a.rb", other).is_empty());
    }
}
