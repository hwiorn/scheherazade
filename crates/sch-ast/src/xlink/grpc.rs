//! gRPC client and server facts of host-language files; `proto.rs` defines the contract side.
//!
//! Port of Auryn's gRPC stitch (MIT) `packages/grpc/src/auryn/ingestors/grpc/stitch.py`, which
//! reads the call graph of generated code. Generated stubs are usually not in the index, so the
//! same names are read from the source text instead:
//!
//! * client (`_stitch_clients` L293-325, `_STUB_SUFFIXES` L43): a function that builds a stub
//!   named `<Service>Stub` / `<Service>Client` (Python `GreeterStub(ch)`, tonic
//!   `GreeterClient::connect`, grpc-js `new GreeterClient(..)`, Ruby `Greeter::Stub.new`) and
//!   calls methods; the fact lists the service and every method name called in that function.
//! * server (`_stitch_servers` L180-290, base-name branch): a class whose base (or a Rust
//!   `impl <Trait> for`) names a service through `sch_core::xlink::service_candidates`; each
//!   method of it is a fact carrying the base text.
//!
//! * Go: `pb.NewGreeterClient(conn)` is the constructor of the generated `GreeterClient` stub
//!   (`_STUB_SUFFIXES` L43), and a struct that embeds `pb.UnimplementedGreeterServer` has the
//!   base `_service_candidates` L154 reads (`EMBEDS`, `ancestor_base_names` L248-272); its
//!   methods are found through their receiver. The embedding must be a direct, unnamed field
//!   of a struct (not of a nested one, not an interface); an embedding of another in-project
//!   struct is not followed (Auryn follows `EMBEDS` edges transitively).
//! * method-set fallback (`_stitch_servers` L274-281): every method of a concrete type is a
//!   `grpc.member` fact naming its type, and the graph rebuild links the type's methods to a
//!   service whose rpcs it all defines. The types Auryn leaves out (`_is_generated_grpc_type`
//!   L168-177, the `stub_owned` files L198-217, interfaces L212) are left out here too. Rust
//!   `impl` blocks are not members: a trait impl already names its service.
//!
//! * Node/JS registrations (`_stitch_registrations` L328-355, `_service_in_descriptor`
//!   L358-376, and the TS ingestor's `_handler_args` `file_parser.py` L419-486 that records
//!   them): a call with an object-literal argument whose values are named callables
//!   (`server.addService(pkg.Greeter.service, { sayHello: sayHello, chat })`) binds each handler
//!   to its key under the descriptor (the first argument that is neither the object nor an
//!   inline function). Auryn resolves a handler name across the whole project when it is
//!   unique there; here the handler must be the only function or method of that name in the
//!   same file, since a fact hangs on a symbol of its own file.
//!
//! Go registrations `pb.RegisterGreeterServer(s, &impl{})` have no reference: Auryn reads only
//! the embedding and the method set. A file is scanned only when it mentions `grpc`, `_pb` or
//! `tonic`.

use super::mask::{C_LIKE, GO, HASH, mask};
use super::{fact, go_receiver, innermost_callable, is_callable, unique_name};
use crate::ExtractedEdgeHint;
use regex::Regex;
use sch_core::SymbolRecord;
use sch_core::xlink::{
    FAMILY_GRPC_CLIENT, FAMILY_GRPC_MEMBER, FAMILY_GRPC_REGISTRATION, FAMILY_GRPC_SERVER,
    service_in_descriptor,
};
use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;
use tree_sitter::Node;

fn re(p: &str) -> Regex {
    Regex::new(p).expect("static regex")
}

static GATE: LazyLock<Regex> = LazyLock::new(|| re(r"grpc|_pb|tonic"));
static PY_STUB: LazyLock<Regex> = LazyLock::new(|| re(r"\b([A-Za-z]\w*?)Stub\s*\("));
static RUBY_STUB: LazyLock<Regex> = LazyLock::new(|| re(r"\b([A-Z]\w*)::Stub\.new\b"));
static RUST_CLIENT: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b([A-Z]\w*)Client::(?:new|connect|with_interceptor|with_origin|from_shared)\b")
});
static JS_CLIENT: LazyLock<Regex> =
    LazyLock::new(|| re(r"\bnew\s+(?:[\w.]+\.)?([A-Z]\w*)Client\s*\("));
static GO_CLIENT: LazyLock<Regex> = LazyLock::new(|| re(r"\bNew([A-Z]\w*)Client\s*\("));
static CALL: LazyLock<Regex> = LazyLock::new(|| re(r"\.\s*([A-Za-z_]\w*)\s*\("));

static PY_BASES: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*class\s+\w+\s*\(([^)]*)\)"));
static RUBY_BASE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*class\s+[\w:]+\s*<\s*([\w:]+)"));
static RUST_IMPL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*impl(?:<[^>]*>)?\s+([\w:]+)(?:<[^>]*>)?\s+for\s+"));
static GO_STRUCT: LazyLock<Regex> = LazyLock::new(|| re(r"^\w+(?:\s*\[[^\]]*\])?\s*struct\s*\{"));
static GO_EMBEDDED: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\*?\s*([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)?)(?:\[[^\]]*\])?$"));
static JS_BASES: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\bclass\s+\w+(?:<[^>{]*>)?(?:\s+extends\s+([\w.]+))?(?:<[^>{]*>)?(?:\s+implements\s+([\w.,\s]+))?",
    )
});

pub(super) fn facts(
    lang: &str,
    rel_path: &str,
    source: &str,
    root: Option<Node<'_>>,
    symbols: &[SymbolRecord],
) -> Vec<ExtractedEdgeHint> {
    if !GATE.is_match(source) {
        return Vec::new();
    }
    let syntax = match lang {
        "python" | "ruby" => &HASH,
        "rust" | "typescript" | "tsx" | "javascript" | "jsx" => &C_LIKE,
        "go" => &GO,
        _ => return Vec::new(),
    };
    let masked = mask(source, syntax);
    let mut out = client_facts(lang, &masked, symbols);
    out.extend(server_facts(lang, &masked, symbols));
    if !is_generated_file(rel_path) {
        out.extend(member_facts(lang, &masked, symbols));
    }
    if let (Some(root), "typescript" | "tsx" | "javascript" | "jsx") = (root, lang) {
        out.extend(registration_facts(root, source, symbols));
    }
    out
}

fn stub_pattern(lang: &str) -> Option<&'static Regex> {
    match lang {
        "python" => Some(&PY_STUB),
        "ruby" => Some(&RUBY_STUB),
        "rust" => Some(&RUST_CLIENT),
        "typescript" | "tsx" | "javascript" | "jsx" => Some(&JS_CLIENT),
        "go" => Some(&GO_CLIENT),
        _ => None,
    }
}

fn client_facts(lang: &str, masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let Some(stub) = stub_pattern(lang) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut owners: Vec<(&SymbolRecord, BTreeSet<String>)> = Vec::new();
    for caps in stub.captures_iter(masked) {
        let (Some(whole), Some(service)) = (caps.get(0), caps.get(1)) else {
            continue;
        };
        let Some(owner) = innermost_callable(symbols, whole.start()) else {
            continue;
        };
        match owners
            .iter_mut()
            .find(|(o, _)| o.byte_start == owner.byte_start)
        {
            Some((_, services)) => {
                services.insert(service.as_str().to_string());
            }
            None => owners.push((owner, BTreeSet::from([service.as_str().to_string()]))),
        }
    }
    for (owner, services) in owners {
        let Some(named) = unique_name(symbols, &owner.name) else {
            continue;
        };
        let body = masked.get(owner.byte_start..owner.byte_end).unwrap_or("");
        let calls: BTreeSet<&str> = CALL
            .captures_iter(body)
            .filter_map(|c| c.get(1).map(|m| m.as_str()))
            .collect();
        if calls.is_empty() {
            continue;
        }
        for service in services {
            let mut parts: Vec<&str> = vec![&service];
            parts.extend(calls.iter().copied());
            out.push(fact(&named.name, FAMILY_GRPC_CLIENT, &parts));
        }
    }
    out
}

/// Base type names a class or impl header declares.
fn bases(lang: &str, header: &str) -> Vec<String> {
    let clean = |s: &str| s.trim().to_string();
    match lang {
        "python" => PY_BASES
            .captures(header)
            .and_then(|c| c.get(1))
            .map(|m| {
                m.as_str()
                    .split(',')
                    .filter(|b| !b.contains('='))
                    .map(clean)
                    .filter(|b| !b.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
        "ruby" => RUBY_BASE
            .captures(header)
            .and_then(|c| c.get(1))
            .map(|m| vec![clean(m.as_str())])
            .unwrap_or_default(),
        "rust" => RUST_IMPL
            .captures(header)
            .and_then(|c| c.get(1))
            .map(|m| vec![clean(m.as_str())])
            .unwrap_or_default(),
        _ => JS_BASES
            .captures(header)
            .map(|c| {
                let extends = c.get(1).map(|m| clean(m.as_str()));
                let implements = c
                    .get(2)
                    .into_iter()
                    .flat_map(|m| m.as_str().split(',').map(clean).collect::<Vec<_>>());
                extends
                    .into_iter()
                    .chain(implements)
                    .filter(|b| !b.is_empty())
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// The methods written inside `class`, not those of a function nested in one of them.
fn methods_of<'a>(
    symbols: &'a [SymbolRecord],
    class: &'a SymbolRecord,
) -> impl Iterator<Item = &'a SymbolRecord> {
    symbols.iter().filter(move |m| {
        is_callable(m)
            && m.byte_start > class.byte_start
            && m.byte_end <= class.byte_end
            && !symbols.iter().any(|mid| {
                is_callable(mid)
                    && mid.byte_start < m.byte_start
                    && m.byte_end <= mid.byte_end
                    && mid.byte_start > class.byte_start
            })
    })
}

/// A Go struct and the types it embeds directly.
struct GoStruct<'a> {
    sym: &'a SymbolRecord,
    embedded: Vec<String>,
}

fn go_structs<'a>(masked: &str, symbols: &'a [SymbolRecord]) -> Vec<GoStruct<'a>> {
    let mut out = Vec::new();
    for sym in symbols.iter().filter(|s| s.kind == "type") {
        let Some(text) = masked.get(sym.byte_start..sym.byte_end) else {
            continue;
        };
        let Some(head) = GO_STRUCT.find(text) else {
            continue;
        };
        let body = &text[head.end()..];
        let mut embedded = Vec::new();
        let (mut depth, mut start) = (0usize, 0usize);
        for (i, b) in body.bytes().enumerate() {
            match b {
                b'{' | b'(' | b'[' => depth += 1,
                b'}' | b')' | b']' if depth == 0 => {
                    embedded.extend(go_embedded(&body[start..i]));
                    break;
                }
                b'}' | b')' | b']' => depth -= 1,
                b'\n' | b';' if depth == 0 => {
                    embedded.extend(go_embedded(&body[start..i]));
                    start = i + 1;
                }
                _ => {}
            }
        }
        out.push(GoStruct { sym, embedded });
    }
    out
}

fn go_embedded(field: &str) -> Option<String> {
    GO_EMBEDDED
        .captures(field.trim())
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

/// The methods of each receiver type, in symbol order, read once per file.
fn go_methods_by_receiver<'a>(
    masked: &'a str,
    symbols: &'a [SymbolRecord],
) -> HashMap<&'a str, Vec<&'a SymbolRecord>> {
    let mut by_receiver: HashMap<&str, Vec<&SymbolRecord>> = HashMap::new();
    for method in symbols.iter().filter(|m| m.kind == "method") {
        if let Some(receiver) = go_receiver(masked, method) {
            by_receiver.entry(receiver).or_default().push(method);
        }
    }
    by_receiver
}

/// `unique_name` for the many lookups one file's extraction makes: a symbol by its name, absent
/// when the file defines that name more than once.
struct UniqueNames<'a>(HashMap<&'a str, Option<&'a SymbolRecord>>);

impl<'a> UniqueNames<'a> {
    fn of(symbols: &'a [SymbolRecord]) -> Self {
        let mut names = HashMap::new();
        for s in symbols {
            names
                .entry(s.name.as_str())
                .and_modify(|seen| *seen = None)
                .or_insert(Some(s));
        }
        Self(names)
    }

    fn get(&self, name: &str) -> Option<&'a SymbolRecord> {
        self.0.get(name).copied().flatten()
    }
}

fn server_facts(lang: &str, masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let mut out = Vec::new();
    let names = UniqueNames::of(symbols);
    if lang == "go" {
        let methods = go_methods_by_receiver(masked, symbols);
        for s in go_structs(masked, symbols) {
            for method in methods.get(s.sym.name.as_str()).into_iter().flatten() {
                if names.get(&method.name).is_none() {
                    continue;
                }
                for base in &s.embedded {
                    out.push(fact(&method.name, FAMILY_GRPC_SERVER, &[base]));
                }
            }
        }
        return out;
    }
    for class in symbols
        .iter()
        .filter(|s| matches!(s.kind.as_str(), "class" | "impl"))
    {
        let header = masked
            .get(class.byte_start..class.byte_end)
            .and_then(|t| t.lines().next())
            .unwrap_or("");
        let bases = bases(lang, header);
        if bases.is_empty() {
            continue;
        }
        for method in methods_of(symbols, class) {
            if names.get(&method.name).is_none() {
                continue;
            }
            for base in &bases {
                out.push(fact(&method.name, FAMILY_GRPC_SERVER, &[base]));
            }
        }
    }
    out
}

/// `_TRANSPARENT_CALLEES` (`file_parser.py` L62-63): wrappers that do not change what a value is.
const TRANSPARENT: [&str; 5] = [
    "parenthesized_expression",
    "non_null_expression",
    "as_expression",
    "satisfies_expression",
    "type_assertion",
];

fn named_children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor)
        .filter(|c| c.kind() != "comment")
        .collect()
}

/// `_unwrap_arg` L405-418: peel TypeScript wrappers off an argument (`<T>x` keeps its last
/// child, the others their first).
fn unwrap_arg(mut node: Node<'_>) -> Option<Node<'_>> {
    while TRANSPARENT.contains(&node.kind()) {
        let kids = named_children(node);
        node = if node.kind() == "type_assertion" {
            *kids.last()?
        } else {
            *kids.first()?
        };
    }
    Some(node)
}

/// `_callable_ref_name` L385-403: the simple name of a callable reference: `fn`, `a.b.Handler`,
/// `Handler.bind(this)`, through TypeScript wrappers; an anonymous function or a call result
/// (`.call(..)` invokes it) has none.
fn callable_ref_name<'s>(value: Node<'_>, source: &'s str) -> Option<&'s str> {
    let mut node = value;
    while TRANSPARENT.contains(&node.kind()) {
        node = named_children(node).into_iter().find(|c| {
            matches!(
                c.kind(),
                "identifier" | "member_expression" | "call_expression" | "subscript_expression"
            ) || TRANSPARENT.contains(&c.kind())
        })?;
    }
    if node.kind() == "call_expression" {
        let callee = node.child_by_field_name("function")?;
        let is_bind = callee.kind() == "member_expression"
            && callee
                .child_by_field_name("property")
                .and_then(|p| p.utf8_text(source.as_bytes()).ok())
                == Some("bind");
        if !is_bind {
            return None;
        }
        node = callee.child_by_field_name("object")?;
    }
    match node.kind() {
        "identifier" => node.utf8_text(source.as_bytes()).ok(),
        "member_expression" => node
            .child_by_field_name("property")?
            .utf8_text(source.as_bytes())
            .ok(),
        _ => None,
    }
}

/// `_handler_args` L419-486 of one call: `([(binding, handler name)], descriptor text)`. A key
/// keeps its last value within an object, a spread forgets the keys before it, and a later
/// object re-declaring a key with a value that has no name removes the binding.
fn handler_args<'s>(call: Node<'_>, source: &'s str) -> (Vec<(String, &'s str)>, Option<&'s str>) {
    let Some(args) = call
        .child_by_field_name("arguments")
        .filter(|a| a.kind() == "arguments")
    else {
        return (Vec::new(), None);
    };
    let positional: Vec<Node<'_>> = named_children(args)
        .into_iter()
        .filter_map(unwrap_arg)
        .collect();
    if !positional.iter().any(|a| a.kind() == "object") {
        return (Vec::new(), None);
    }
    let text = |n: Node<'_>| n.utf8_text(source.as_bytes()).ok();
    let mut bindings: Vec<(String, &'s str)> = Vec::new();
    let mut target = None;
    for arg in positional {
        if arg.kind() != "object" {
            if target.is_none() && !matches!(arg.kind(), "arrow_function" | "function_expression") {
                target = text(arg);
            }
            continue;
        }
        let mut last: Vec<(String, Option<&'s str>)> = Vec::new();
        let mut cursor = arg.walk();
        for prop in arg.children(&mut cursor) {
            let (key, value) = match prop.kind() {
                "spread_element" => {
                    last.clear();
                    continue;
                }
                "pair" => {
                    let key = prop
                        .child_by_field_name("key")
                        .and_then(text)
                        .map(|k| k.trim_matches(['"', '\'', '`']).to_string());
                    let value = prop
                        .child_by_field_name("value")
                        .and_then(|v| callable_ref_name(v, source));
                    (key, value)
                }
                "shorthand_property_identifier" | "shorthand_property_identifier_pattern" => {
                    (text(prop).map(String::from), text(prop))
                }
                _ => continue,
            };
            let Some(key) = key.filter(|k| !k.is_empty()) else {
                continue;
            };
            match last.iter_mut().find(|(k, _)| *k == key) {
                Some(entry) => entry.1 = value,
                None => last.push((key, value)),
            }
        }
        for (key, value) in last {
            match value {
                Some(handler) => match bindings.iter_mut().find(|(k, _)| *k == key) {
                    Some(entry) => entry.1 = handler,
                    None => bindings.push((key, handler)),
                },
                None => bindings.retain(|(k, _)| *k != key),
            }
        }
    }
    (bindings, target)
}

/// A `grpc.reg` fact per handler a registration call binds, on the handler's own symbol.
fn registration_facts(
    root: Node<'_>,
    source: &str,
    symbols: &[SymbolRecord],
) -> Vec<ExtractedEdgeHint> {
    let mut seen: BTreeSet<(&str, String, &str)> = BTreeSet::new();
    let mut out = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let mut cursor = node.walk();
        stack.extend(node.children(&mut cursor));
        if node.kind() != "call_expression" {
            continue;
        }
        let (bindings, target) = handler_args(node, source);
        // The call shape is generic; only a descriptor with a `.service` marker can name a
        // service (`_service_in_descriptor`), so any other target is left out of the index.
        let Some(target) = target.filter(|t| service_in_descriptor(t, &|_| true).is_some()) else {
            continue;
        };
        for (binding, handler) in bindings {
            let Some(owner) = unique_name(symbols, handler).filter(|s| is_callable(s)) else {
                continue;
            };
            if seen.insert((handler, binding.clone(), target)) {
                out.push(fact(
                    &owner.name,
                    FAMILY_GRPC_REGISTRATION,
                    &[target, &binding],
                ));
            }
        }
    }
    out
}

/// `_STUB_SUFFIXES` L43, tried in that order (`_service_from_stub` L379-383).
const STUB_SUFFIXES: [&str; 4] = ["BlockingStub", "FutureStub", "Stub", "Client"];

/// `_is_generated_grpc_type` L168-177: the names of generated stubs and server bases, which
/// are never a handler. `*Server`, `*Base` and `*Service` stay possible handlers.
fn is_generated_type(name: &str) -> bool {
    name.starts_with("Unimplemented")
        || name.ends_with("Servicer")
        || name.ends_with("ImplBase")
        || STUB_SUFFIXES
            .iter()
            .any(|s| name.len() > s.len() && name.ends_with(s))
}

/// Files whose types are generated stub helpers (`stub_owned` L198-217).
fn is_generated_file(rel_path: &str) -> bool {
    rel_path.ends_with("_grpc.pb.go") || rel_path.ends_with("_pb2_grpc.py")
}

/// One `grpc.member` fact per method of each concrete type with at least two methods (a service
/// needs two rpcs to count, `_build_contract` L139): the graph rebuild decides whether the
/// type's whole method set matches a service.
fn member_facts(lang: &str, masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let mut types: Vec<(&SymbolRecord, Vec<&SymbolRecord>)> = Vec::new();
    if lang == "go" {
        let by_receiver = go_methods_by_receiver(masked, symbols);
        for s in go_structs(masked, symbols) {
            let methods = by_receiver
                .get(s.sym.name.as_str())
                .cloned()
                .unwrap_or_default();
            types.push((s.sym, methods));
        }
    } else if matches!(
        lang,
        "python" | "ruby" | "typescript" | "tsx" | "javascript" | "jsx"
    ) {
        for class in symbols.iter().filter(|s| s.kind == "class") {
            types.push((class, methods_of(symbols, class).collect()));
        }
    }
    let mut types_named: HashMap<&str, usize> = HashMap::new();
    for (ty, _) in &types {
        *types_named.entry(ty.name.as_str()).or_default() += 1;
    }
    let names = UniqueNames::of(symbols);
    let mut out = Vec::new();
    for (ty, methods) in &types {
        let defined_once = types_named[ty.name.as_str()] == 1;
        if !defined_once || methods.len() < 2 || is_generated_type(&ty.name) {
            continue;
        }
        for method in methods {
            if names.get(&method.name).is_some() {
                out.push(fact(&method.name, FAMILY_GRPC_MEMBER, &[&ty.name]));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract_file;
    use sch_core::EdgeKind;
    use sch_core::xlink::{FAMILY_GRPC_MEMBER, FAMILY_GRPC_REGISTRATION, decode_fact};

    fn facts_of(lang: &str, path: &str, src: &str) -> Vec<(String, String, Vec<String>)> {
        extract_file(1, path, lang, src, 1.0)
            .unwrap()
            .edge_hints
            .into_iter()
            .filter(|h| h.kind == EdgeKind::XlinkFact)
            .filter_map(|h| {
                let (fam, parts) = decode_fact(&h.dst_name)?;
                Some((
                    h.src_name.clone(),
                    fam.to_string(),
                    parts.into_iter().map(str::to_string).collect(),
                ))
            })
            .collect()
    }

    #[test]
    fn python_client_lists_service_and_called_methods_of_the_function_holding_the_stub() {
        let src = "import grpc\ndef f(ch):\n    s = pb.GreeterStub(ch)\n    s.SayHello(r)  # s.Gone(r)\n    return s.Chat(r)\n";
        assert_eq!(
            facts_of("python", "a.py", src),
            [(
                "f".into(),
                FAMILY_GRPC_CLIENT.into(),
                vec![
                    "Greeter".into(),
                    "Chat".into(),
                    "GreeterStub".into(),
                    "SayHello".into()
                ]
            )]
        );
    }

    #[test]
    fn stub_look_alikes_and_ungated_files_yield_nothing() {
        let src = "import grpc\ndef f(ch):\n    s = GreeterStubby(ch)\n    s.SayHello(r)\n";
        assert!(facts_of("python", "a.py", src).is_empty());
        let src = "def f(ch):\n    s = GreeterStub(ch)\n    s.SayHello(r)\n";
        assert!(facts_of("python", "a.py", src).is_empty());
    }

    #[test]
    fn server_methods_carry_the_base_of_their_class_or_impl() {
        let py = "import grpc\nclass G(pb.GreeterServicer, metaclass=M):\n    def SayHello(self):\n        pass\n";
        assert_eq!(
            servers("python", "s.py", py),
            [("SayHello".to_string(), strs(&["pb.GreeterServicer"]))]
        );
        let rs = "use tonic::x;\nstruct T;\nimpl g_server::Greeter for T {\n    fn say_hello(&self) {}\n}\n";
        assert_eq!(
            servers("rust", "s.rs", rs),
            [("say_hello".to_string(), strs(&["g_server::Greeter"]))]
        );
        let rb = "require 'x_services_pb'\nclass S < A::Greeter::Service\n  def say_hello(r, c)\n  end\nend\n";
        assert_eq!(
            servers("ruby", "s.rb", rb),
            [("say_hello".to_string(), strs(&["A::Greeter::Service"]))]
        );
        let ts = "import 'grpc';\nclass H extends Base implements GreeterServer, Other {\n  sayHello() {}\n}\n";
        let found = servers("typescript", "s.ts", ts);
        let bases: Vec<&str> = found.iter().map(|f| f.1[0].as_str()).collect();
        assert_eq!(bases, ["Base", "GreeterServer", "Other"]);
    }

    fn of_family(
        found: Vec<(String, String, Vec<String>)>,
        family: &str,
    ) -> Vec<(String, Vec<String>)> {
        let mut out: Vec<_> = found
            .into_iter()
            .filter(|f| f.1 == family)
            .map(|f| (f.0, f.2))
            .collect();
        out.sort();
        out
    }

    fn servers(lang: &str, path: &str, src: &str) -> Vec<(String, Vec<String>)> {
        of_family(facts_of(lang, path, src), FAMILY_GRPC_SERVER)
    }

    fn strs(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|p| p.to_string()).collect()
    }

    const GO_CLIENT: &str = "package main\n\nimport (\n\t\"google.golang.org/grpc\"\n\tpb \"x/helloworld\"\n)\n\nfunc greet(conn *grpc.ClientConn) {\n\tc := pb.NewGreeterClient(conn)\n\tc.SayHello(ctx, req)\n\t// c.Gone(ctx, req)\n\tlog.Println(\"c.Quoted(\")\n}\n";

    #[test]
    fn go_client_lists_service_and_called_methods_of_the_function_holding_the_constructor() {
        assert_eq!(
            of_family(facts_of("go", "a.go", GO_CLIENT), FAMILY_GRPC_CLIENT),
            [(
                "greet".to_string(),
                strs(&["Greeter", "NewGreeterClient", "Println", "SayHello"])
            )]
        );
    }

    #[test]
    fn go_constructor_look_alikes_and_the_generated_constructor_itself_yield_nothing() {
        for body in [
            "c := pb.NewGreeterClientX(conn)\n\tc.SayHello(ctx, r)",
            "c := pb.newGreeterClient(conn)\n\tc.SayHello(ctx, r)",
            "c := pb.NewClient(conn)\n\tc.SayHello(ctx, r)",
            "// c := pb.NewGreeterClient(conn)\n\tc.SayHello(ctx, r)",
            "s := \"pb.NewGreeterClient(conn)\"\n\tc.SayHello(ctx, r)",
            "s := `pb.NewGreeterClient(conn)`\n\tc.SayHello(ctx, r)",
        ] {
            let src = format!(
                "package main\nimport \"google.golang.org/grpc\"\nfunc f() {{\n\t{body}\n}}\n"
            );
            assert!(
                of_family(facts_of("go", "a.go", &src), FAMILY_GRPC_CLIENT).is_empty(),
                "{body}"
            );
        }
        let generated = "package pb\nimport \"google.golang.org/grpc\"\nfunc NewGreeterClient(cc grpc.ClientConnInterface) GreeterClient {\n\treturn &greeterClient{cc}\n}\n";
        assert!(facts_of("go", "a_grpc.pb.go", generated).is_empty());
        let ungated = GO_CLIENT
            .replace("google.golang.org/grpc", "net/http")
            .replace("*grpc.ClientConn", "*Conn");
        assert!(facts_of("go", "a.go", &ungated).is_empty());
    }

    const GO_SERVER: &str = "package main\nimport \"google.golang.org/grpc\"\n\ntype server struct {\n\tpb.UnimplementedGreeterServer\n\tmu   sync.Mutex\n\tname string `json:\"pb.UnimplementedFooServer\"`\n}\n\nfunc (s *server) SayHello(ctx context.Context, in *pb.HelloRequest) (*pb.HelloReply, error) {\n\treturn nil, nil\n}\n\nfunc (server) Chat(stream pb.Greeter_ChatServer) error {\n\treturn nil\n}\n";

    #[test]
    fn go_methods_carry_the_generated_base_their_receiver_struct_embeds() {
        let found = facts_of("go", "s.go", GO_SERVER);
        assert_eq!(
            of_family(found, FAMILY_GRPC_SERVER),
            [
                ("Chat".to_string(), strs(&["pb.UnimplementedGreeterServer"])),
                (
                    "SayHello".to_string(),
                    strs(&["pb.UnimplementedGreeterServer"])
                ),
            ]
        );
    }

    #[test]
    fn go_embedding_look_alikes_are_not_bases() {
        for fields in [
            "x pb.UnimplementedGreeterServer",
            "// pb.UnimplementedGreeterServer",
            "inner struct {\n\t\tpb.UnimplementedGreeterServer\n\t}",
            "name string `pb.UnimplementedGreeterServer`",
        ] {
            let src = format!(
                "package main\nimport \"google.golang.org/grpc\"\ntype server struct {{\n\t{fields}\n}}\nfunc (s *server) SayHello() {{}}\n"
            );
            assert!(
                of_family(facts_of("go", "s.go", &src), FAMILY_GRPC_SERVER).is_empty(),
                "{fields}"
            );
        }
        let interface = "package main\nimport \"google.golang.org/grpc\"\ntype server interface {\n\tpb.UnimplementedGreeterServer\n}\nfunc (s *server) SayHello() {}\n";
        assert!(of_family(facts_of("go", "s.go", interface), FAMILY_GRPC_SERVER).is_empty());
        let two = GO_SERVER.replace(
            "func (server) Chat",
            "func (s *other) SayHello(x int) {}\nfunc (server) Chat",
        );
        let found = of_family(facts_of("go", "s.go", &two), FAMILY_GRPC_SERVER);
        assert_eq!(
            found.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(),
            ["Chat"],
            "a name defined on two receivers is dropped"
        );
    }

    #[test]
    fn a_type_the_file_defines_twice_has_no_member_facts() {
        for (lang, path, src) in [
            (
                "go",
                "s.go",
                "package main\nimport \"google.golang.org/grpc\"\ntype S struct{}\ntype S struct{}\nfunc (s *S) A() {}\nfunc (s *S) B() {}\n",
            ),
            (
                "python",
                "s.py",
                "import grpc\nclass S(object):\n    def a(self):\n        pass\n    def b(self):\n        pass\nclass S(object):\n    def c(self):\n        pass\n",
            ),
        ] {
            assert!(
                of_family(facts_of(lang, path, src), FAMILY_GRPC_MEMBER).is_empty(),
                "{lang}"
            );
        }
    }

    #[test]
    fn go_methods_of_one_type_come_in_source_order_and_each_type_keeps_its_own() {
        let src = "package main\nimport \"google.golang.org/grpc\"\ntype A struct{ pb.UnimplementedAServer }\ntype B struct{ pb.UnimplementedBServer }\nfunc (a *A) Zeta() {}\nfunc (b *B) Beta() {}\nfunc (a *A) Alpha() {}\nfunc (b B) Gamma() {}\n";
        let facts = facts_of("go", "s.go", src);
        let of = |family: &str, owner: &str| -> Vec<String> {
            facts
                .iter()
                .filter(|(_, fam, parts)| fam == family && parts[0].contains(owner))
                .map(|(name, _, _)| name.clone())
                .collect()
        };
        assert_eq!(
            of(FAMILY_GRPC_SERVER, "UnimplementedAServer"),
            ["Zeta", "Alpha"]
        );
        assert_eq!(
            of(FAMILY_GRPC_SERVER, "UnimplementedBServer"),
            ["Beta", "Gamma"]
        );
        assert_eq!(of(FAMILY_GRPC_MEMBER, "A"), ["Zeta", "Alpha"]);
        assert_eq!(of(FAMILY_GRPC_MEMBER, "B"), ["Beta", "Gamma"]);
    }

    #[test]
    fn every_method_of_a_concrete_type_is_a_member_for_the_method_set_fallback() {
        let found = of_family(facts_of("go", "s.go", GO_SERVER), FAMILY_GRPC_MEMBER);
        assert_eq!(
            found,
            [
                ("Chat".to_string(), strs(&["server"])),
                ("SayHello".to_string(), strs(&["server"]))
            ]
        );
        let py = "import grpc\nclass Impl(object):\n    def SayHello(self):\n        pass\n    def helper(self):\n        pass\n";
        assert_eq!(
            of_family(facts_of("python", "i.py", py), FAMILY_GRPC_MEMBER),
            [
                ("SayHello".to_string(), strs(&["Impl"])),
                ("helper".to_string(), strs(&["Impl"]))
            ]
        );
        let ts = "import 'grpc';\nclass H {\n  sayHello() {}\n  chat() {}\n}\n";
        assert_eq!(
            of_family(facts_of("typescript", "h.ts", ts), FAMILY_GRPC_MEMBER),
            [
                ("chat".to_string(), strs(&["H"])),
                ("sayHello".to_string(), strs(&["H"]))
            ]
        );
        let rb = "require 'x_services_pb'\nclass R\n  def say_hello(r, c)\n  end\n  def chat(r, c)\n  end\nend\n";
        assert_eq!(
            of_family(facts_of("ruby", "r.rb", rb), FAMILY_GRPC_MEMBER),
            [
                ("chat".to_string(), strs(&["R"])),
                ("say_hello".to_string(), strs(&["R"]))
            ]
        );
    }

    #[test]
    fn generated_stubs_interfaces_and_twice_defined_types_are_no_members() {
        for (path, lang, src) in [
            (
                "a_grpc.pb.go",
                "go",
                "package pb\nimport \"google.golang.org/grpc\"\ntype greeterServer struct{}\nfunc (s *greeterServer) SayHello() {}\n",
            ),
            (
                "a_pb2_grpc.py",
                "python",
                "import grpc\nclass Greeter(object):\n    def SayHello(self):\n        pass\n",
            ),
            (
                "a.py",
                "python",
                "import grpc\nclass GreeterStub(object):\n    def SayHello(self):\n        pass\n",
            ),
            (
                "a.py",
                "python",
                "import grpc\nclass GreeterClient(object):\n    def SayHello(self):\n        pass\n",
            ),
            (
                "a.py",
                "python",
                "import grpc\nclass GreeterServicer(object):\n    def SayHello(self):\n        pass\n",
            ),
            (
                "a.go",
                "go",
                "package pb\nimport \"google.golang.org/grpc\"\ntype UnimplementedGreeterServer struct{}\nfunc (UnimplementedGreeterServer) SayHello() {}\n",
            ),
            (
                "a.go",
                "go",
                "package pb\nimport \"google.golang.org/grpc\"\ntype GreeterServer interface{}\nfunc (g GreeterServer) SayHello() {}\n",
            ),
            (
                "a.ts",
                "typescript",
                "import 'grpc';\ninterface I {\n  sayHello(): void;\n  chat(): void;\n}\n",
            ),
            (
                "a.py",
                "python",
                "import grpc\nclass One(object):\n    def only(self):\n        pass\n",
            ),
            (
                "a.py",
                "python",
                "import grpc\nclass T(object):\n    def a(self):\n        pass\nclass T(object):\n    def b(self):\n        pass\n",
            ),
        ] {
            assert!(
                of_family(facts_of(lang, path, src), FAMILY_GRPC_MEMBER).is_empty(),
                "{path}: {src}"
            );
        }
    }

    #[test]
    fn a_method_name_defined_twice_in_a_file_carries_no_fact() {
        let py = "import grpc\nclass A(pb.GreeterServicer):\n    def SayHello(self):\n        pass\nclass B(pb.OtherServicer):\n    def SayHello(self):\n        pass\n";
        assert!(facts_of("python", "s.py", py).is_empty());
    }

    fn regs(lang: &str, path: &str, src: &str) -> Vec<(String, Vec<String>)> {
        of_family(facts_of(lang, path, src), FAMILY_GRPC_REGISTRATION)
    }

    fn reg(handler: &str, target: &str, binding: &str) -> (String, Vec<String>) {
        (handler.to_string(), strs(&[target, binding]))
    }

    const NODE_SERVER: &str = "const grpc = require('@grpc/grpc-js');\n\
        function sayHello(call, cb) {}\nfunction chat(call) {}\nfunction handleBye(call, cb) {}\n\
        server.addService(pkg.Greeter.service, { sayHello: sayHello, chat, bye: handleBye });\n";

    #[test]
    fn node_add_service_binds_each_named_handler_to_its_method_key_and_the_descriptor() {
        let target = "pkg.Greeter.service";
        assert_eq!(
            regs("javascript", "s.js", NODE_SERVER),
            [
                reg("chat", target, "chat"),
                reg("handleBye", target, "bye"),
                reg("sayHello", target, "sayHello"),
            ]
        );
        let ts = NODE_SERVER.replace("pkg.Greeter.service,", "(pkg.Greeter.service as any),");
        assert_eq!(regs("typescript", "s.ts", &ts).len(), 3);
        assert_eq!(
            regs("typescript", "s.ts", &ts)[0].1[0],
            "pkg.Greeter.service"
        );
    }

    #[test]
    fn node_registration_reads_member_bind_and_wrapped_handler_references() {
        let src = "import 'grpc';\nfunction say() {}\nfunction chatImpl() {}\nfunction wrapped() {}\n\
            s.addService(d.service, { a: handlers.say, b: chatImpl.bind(this), c: wrapped as any, 'quoted': (wrapped) });\n";
        let found = regs("typescript", "s.ts", src);
        let bindings: Vec<(&str, &str)> = found
            .iter()
            .map(|f| (f.0.as_str(), f.1[1].as_str()))
            .collect();
        assert_eq!(
            bindings,
            [
                ("chatImpl", "b"),
                ("say", "a"),
                ("wrapped", "c"),
                ("wrapped", "quoted")
            ]
        );
    }

    #[test]
    fn node_registration_look_alikes_are_not_handlers() {
        let defs = "import 'grpc';\nfunction f() {}\nfunction g() {}\nclass Svc {}\n";
        for call in [
            "s.addService(d.service, { a: () => 1 })",
            "s.addService(d.service, { a: function () {} })",
            "s.addService(d.service, { a: f(), b: f.call(this) })",
            "s.addService(d.service, { a: f, ...rest, b: g })",
            "s.addService(d.service, { a: f, a: () => 1 })",
            "s.addService(d.service, impl)",
            "new Server(d.service, { a: f })",
            "s.addService(d.service, { a: missing })",
            "s.addService(d.service, { a: Svc })",
            "s.addService(d.service, { a: f }, { a: () => 1 })",
        ] {
            let found = regs("javascript", "s.js", &format!("{defs}{call};\n"));
            let handlers: Vec<&str> = found.iter().map(|f| f.0.as_str()).collect();
            let expected: &[&str] = if call.contains("...rest") {
                &["g"]
            } else {
                &[]
            };
            assert_eq!(handlers, expected, "{call}");
        }
        let twice = "import 'grpc';\nfunction f() {}\nclass K { f() {} }\ns.addService(d.service, { a: f });\n";
        assert!(regs("javascript", "s.js", twice).is_empty());
        let ungated = "function f() {}\ns.addService(d.service, { a: f });\n";
        assert!(regs("javascript", "s.js", ungated).is_empty());
        let python = "import grpc\ndef f():\n    pass\ns.addService(d.service, {'a': f})\n";
        assert!(regs("python", "s.py", python).is_empty());
    }

    #[test]
    fn the_descriptor_is_the_first_argument_that_is_neither_the_object_nor_an_inline_function() {
        let src = "import 'grpc';\nfunction f() {}\nreg(() => 1, x.service, { a: f });\ns.add({ a: f }, d.service, d.other.service);\ncfg('Greeter', { a: f });\n";
        let targets: Vec<String> = regs("javascript", "s.js", src)
            .into_iter()
            .map(|f| f.1[0].clone())
            .collect();
        assert_eq!(targets, ["d.service", "x.service"]);
    }

    #[test]
    fn an_angle_bracket_assertion_keeps_its_expression_as_the_descriptor() {
        let src = "import 'grpc';\nfunction f() {}\ns.addService(<any>d.service, { a: f });\n";
        let found = regs("typescript", "s.ts", src);
        assert_eq!(found, [reg("f", "d.service", "a")]);
    }

    /// 300 servers of 20 methods each: the work per file must grow with the file, not with the
    /// product of its types and methods (6,000 methods took 12.5 s in a dev build when every
    /// method re-read every symbol). The bound is ten times what the linear version takes.
    #[test]
    fn a_go_file_with_thousands_of_server_methods_is_extracted_in_linear_time() {
        let mut src = String::from("package main\n\nimport \"google.golang.org/grpc\"\n\n");
        for n in 0..300 {
            src.push_str(&format!(
                "type Server{n} struct {{\n\tpb.UnimplementedSvc{n}Server\n}}\n\n"
            ));
            for m in 0..20 {
                src.push_str(&format!(
                    "func (s *Server{n}) Method{n}x{m}(ctx context.Context, r *pb.Req) (*pb.Resp, error) {{\n\treturn nil, nil\n}}\n\n"
                ));
            }
        }
        let started = std::time::Instant::now();
        let facts = facts_of("go", "server/main.go", &src);
        let elapsed = started.elapsed();
        let family = |f: &str| facts.iter().filter(|(_, fam, _)| fam == f).count();
        assert_eq!(family(FAMILY_GRPC_SERVER), 6000);
        assert_eq!(family(FAMILY_GRPC_MEMBER), 6000);
        assert!(
            facts.contains(&(
                "Method7x19".to_string(),
                FAMILY_GRPC_SERVER.to_string(),
                strs(&["pb.UnimplementedSvc7Server"])
            )),
            "{:?}",
            &facts[..3]
        );
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "extracting took {elapsed:?}"
        );
    }
}
