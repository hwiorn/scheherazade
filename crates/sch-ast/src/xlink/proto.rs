//! `.proto` services as `rpc` symbols named `package.Service/Method`.
//!
//! Port of Auryn's gRPC proto reader (MIT) `packages/grpc/src/auryn/ingestors/grpc/proto_parser.py`:
//! string literals and comments are neutralised before anything is scanned (L65-66) so a brace
//! or `//` inside an option string cannot break the service body, `package` is `_PACKAGE`
//! (L17), a service header is `_SERVICE` (L18) whose body is found by brace depth (L45-56), and
//! an rpc is `_RPC` (L20-23) with optional `stream` on either side. Best effort, never fails.

use super::mask::{PROTO, mask};
use super::{Definition, definition_symbol, line_at};
use regex::Regex;
use sch_core::SymbolRecord;
use sch_core::xlink::RPC_KIND;
use std::sync::LazyLock;

static PACKAGE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bpackage\s+([A-Za-z_][\w.]*)\s*;").expect("static regex"));
static SERVICE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bservice\s+([A-Za-z_]\w*)\s*\{").expect("static regex"));
static RPC: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\brpc\s+([A-Za-z_]\w*)\s*\(\s*(?:stream\s+)?[\w.]+\s*\)\s*returns\s*\(\s*(?:stream\s+)?[\w.]+\s*\)",
    )
    .expect("static regex")
});

/// Index of the `}` closing the `{` at `open`; the text length when it never closes.
fn closing_brace(text: &str, open: usize) -> usize {
    let mut depth = 0usize;
    for (i, b) in text.bytes().enumerate().skip(open) {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
    }
    text.len()
}

pub(super) fn rpc_symbols(
    rel_path: &str,
    source: &str,
    file_id: i64,
    weight: f64,
) -> Vec<SymbolRecord> {
    let masked = mask(source, &PROTO);
    let package = PACKAGE
        .captures(&masked)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string());
    let mut out = Vec::new();
    for service in SERVICE.captures_iter(&masked) {
        let (Some(whole), Some(name)) = (service.get(0), service.get(1)) else {
            continue;
        };
        let open = whole.end() - 1;
        let body = &masked[open..closing_brace(&masked, open)];
        let qualified = match &package {
            Some(pkg) => format!("{pkg}.{}", name.as_str()),
            None => name.as_str().to_string(),
        };
        for rpc in RPC.captures_iter(body) {
            let (Some(rpc_all), Some(method)) = (rpc.get(0), rpc.get(1)) else {
                continue;
            };
            let start = open + rpc_all.start();
            let end = open + rpc_all.end();
            let signature = source[start..end]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            out.push(definition_symbol(
                file_id,
                rel_path,
                weight,
                Definition {
                    name: &format!("{qualified}/{}", method.as_str()),
                    kind: RPC_KIND,
                    signature,
                    span: (start, end),
                    line: line_at(source, start),
                },
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(src: &str) -> Vec<String> {
        rpc_symbols("a.proto", src, 1, 1.0)
            .into_iter()
            .map(|s| s.name)
            .collect()
    }

    #[test]
    fn rpcs_are_named_by_package_service_and_method_with_streams_and_options() {
        let src = "package p.v1;\nservice A {\n rpc One (Req) returns (Res);\n \
                   rpc Two (stream Req) returns (stream Res) { option (o) = { k: \"}\" }; }\n}\n\
                   service B { rpc One (p.Req) returns (Res); }";
        assert_eq!(names(src), ["p.v1.A/One", "p.v1.A/Two", "p.v1.B/One"]);
    }

    #[test]
    fn commented_rpcs_and_services_and_a_missing_package_are_handled() {
        let src = "// service X { rpc No (A) returns (B); }\n\
                   /* rpc Hidden (A) returns (B); */\n\
                   service S { /* rpc Gone (A) returns (B); */ rpc Kept (A) returns (B); }";
        assert_eq!(names(src), ["S/Kept"]);
    }

    #[test]
    fn rpc_outside_a_service_and_unterminated_service_do_not_panic() {
        assert!(names("rpc Loose (A) returns (B);").is_empty());
        assert_eq!(names("service S { rpc A (X) returns (Y);"), ["S/A"]);
    }
}
