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
//! The method-set fallback (L275-281) and Go/Node registrations (L328-355) are not ported: the
//! first would link any class that happens to define every rpc name, the others need
//! descriptors the indexer does not read. A file is scanned only when it mentions `grpc`,
//! `_pb` or `tonic`.

use super::mask::{C_LIKE, HASH, mask};
use super::{fact, unique_name};
use crate::ExtractedEdgeHint;
use regex::Regex;
use sch_core::SymbolRecord;
use sch_core::xlink::{FAMILY_GRPC_CLIENT, FAMILY_GRPC_SERVER};
use std::collections::BTreeSet;
use std::sync::LazyLock;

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
static CALL: LazyLock<Regex> = LazyLock::new(|| re(r"\.\s*([A-Za-z_]\w*)\s*\("));

static PY_BASES: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*class\s+\w+\s*\(([^)]*)\)"));
static RUBY_BASE: LazyLock<Regex> = LazyLock::new(|| re(r"^\s*class\s+[\w:]+\s*<\s*([\w:]+)"));
static RUST_IMPL: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*impl(?:<[^>]*>)?\s+([\w:]+)(?:<[^>]*>)?\s+for\s+"));
static JS_BASES: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"\bclass\s+\w+(?:<[^>{]*>)?(?:\s+extends\s+([\w.]+))?(?:<[^>{]*>)?(?:\s+implements\s+([\w.,\s]+))?",
    )
});

fn is_callable(s: &SymbolRecord) -> bool {
    matches!(s.kind.as_str(), "function" | "method")
}

pub(super) fn facts(lang: &str, source: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    if !GATE.is_match(source) {
        return Vec::new();
    }
    let syntax = match lang {
        "python" | "ruby" => &HASH,
        "rust" | "typescript" | "tsx" | "javascript" | "jsx" => &C_LIKE,
        _ => return Vec::new(),
    };
    let masked = mask(source, syntax);
    let mut out = client_facts(lang, &masked, symbols);
    out.extend(server_facts(lang, &masked, symbols));
    out
}

fn stub_pattern(lang: &str) -> Option<&'static Regex> {
    match lang {
        "python" => Some(&PY_STUB),
        "ruby" => Some(&RUBY_STUB),
        "rust" => Some(&RUST_CLIENT),
        "typescript" | "tsx" | "javascript" | "jsx" => Some(&JS_CLIENT),
        _ => None,
    }
}

/// The innermost function or method holding `byte`.
fn innermost<'a>(symbols: &'a [SymbolRecord], byte: usize) -> Option<&'a SymbolRecord> {
    symbols
        .iter()
        .filter(|s| is_callable(s) && s.byte_start <= byte && byte < s.byte_end)
        .min_by_key(|s| s.byte_end - s.byte_start)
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
        let Some(owner) = innermost(symbols, whole.start()) else {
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

fn server_facts(lang: &str, masked: &str, symbols: &[SymbolRecord]) -> Vec<ExtractedEdgeHint> {
    let mut out = Vec::new();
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
        for method in symbols.iter().filter(|m| {
            is_callable(m)
                && m.byte_start > class.byte_start
                && m.byte_end <= class.byte_end
                && !symbols.iter().any(|mid| {
                    is_callable(mid)
                        && mid.byte_start < m.byte_start
                        && m.byte_end <= mid.byte_end
                        && mid.byte_start > class.byte_start
                })
        }) {
            if unique_name(symbols, &method.name).is_none() {
                continue;
            }
            for base in &bases {
                out.push(fact(&method.name, FAMILY_GRPC_SERVER, &[base]));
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
    use sch_core::xlink::decode_fact;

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
            facts_of("python", "s.py", py),
            [(
                "SayHello".into(),
                FAMILY_GRPC_SERVER.into(),
                vec!["pb.GreeterServicer".into()]
            )]
        );
        let rs = "use tonic::x;\nstruct T;\nimpl g_server::Greeter for T {\n    fn say_hello(&self) {}\n}\n";
        assert_eq!(
            facts_of("rust", "s.rs", rs),
            [(
                "say_hello".into(),
                FAMILY_GRPC_SERVER.into(),
                vec!["g_server::Greeter".into()]
            )]
        );
        let rb = "require 'x_services_pb'\nclass S < A::Greeter::Service\n  def say_hello(r, c)\n  end\nend\n";
        assert_eq!(
            facts_of("ruby", "s.rb", rb),
            [(
                "say_hello".into(),
                FAMILY_GRPC_SERVER.into(),
                vec!["A::Greeter::Service".into()]
            )]
        );
        let ts = "import 'grpc';\nclass H extends Base implements GreeterServer, Other {\n  sayHello() {}\n}\n";
        let found = facts_of("typescript", "s.ts", ts);
        let bases: Vec<&str> = found.iter().map(|f| f.2[0].as_str()).collect();
        assert_eq!(bases, ["Base", "GreeterServer", "Other"]);
    }

    #[test]
    fn a_method_name_defined_twice_in_a_file_carries_no_fact() {
        let py = "import grpc\nclass A(pb.GreeterServicer):\n    def SayHello(self):\n        pass\nclass B(pb.OtherServicer):\n    def SayHello(self):\n        pass\n";
        assert!(facts_of("python", "s.py", py).is_empty());
    }
}
