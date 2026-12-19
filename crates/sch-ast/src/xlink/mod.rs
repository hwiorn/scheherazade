//! Facts for the cross-language contract links beyond HTTP (`sch_graph::xlink` pairs them).
//!
//! Each submodule ports one Auryn (MIT) seam to text/tree-sitter extraction over the
//! languages this indexer parses; the module docs name the reference file and line of what
//! they match on. Contract definitions become symbols (`table`, `rpc`, `graphql_field`), the
//! using side becomes `xlink_fact` edge hints attributed to the enclosing symbol.

mod events;
mod graphql;
mod grpc;
mod mask;
mod orm;
mod proto;
mod sql;

use crate::ExtractedEdgeHint;
use sch_core::xlink::encode_fact;
use sch_core::{EdgeKind, SymbolRecord};
use tree_sitter::Node;

/// Symbols and fact hints one file contributes to the cross-language links.
pub fn extract(
    lang: &str,
    rel_path: &str,
    source: &str,
    root: Option<Node<'_>>,
    symbols: &[SymbolRecord],
    file_id: i64,
    deprioritize_weight: f64,
) -> (Vec<SymbolRecord>, Vec<ExtractedEdgeHint>) {
    let mut new_symbols = Vec::new();
    let mut hints = Vec::new();
    match (lang, root) {
        ("sql", _) => new_symbols.extend(sql::table_symbols(
            rel_path,
            source,
            file_id,
            deprioritize_weight,
        )),
        ("graphql", _) => new_symbols.extend(graphql::field_symbols(
            rel_path,
            source,
            file_id,
            deprioritize_weight,
        )),
        ("proto", _) => new_symbols.extend(proto::rpc_symbols(
            rel_path,
            source,
            file_id,
            deprioritize_weight,
        )),
        _ => {}
    }
    if let ("python", Some(root)) = (lang, root) {
        hints.extend(orm::sqlalchemy_facts(root, source, symbols));
    }
    hints.extend(grpc::facts(lang, rel_path, source, root, symbols));
    hints.extend(graphql::facts(lang, source, symbols));
    hints.extend(events::facts(lang, source, symbols));
    (new_symbols, hints)
}

/// A fact hint attributed to `owner`.
pub(crate) fn fact(owner: &str, family: &str, parts: &[&str]) -> ExtractedEdgeHint {
    ExtractedEdgeHint {
        src_name: owner.to_string(),
        dst_name: encode_fact(family, parts),
        kind: EdgeKind::XlinkFact,
    }
}

/// The name of the symbol `symbols` defines exactly once. The store finds a hint's source by
/// `(file, name)`, so a name defined twice in a file cannot be told apart and a fact on it would
/// land on the wrong symbol; such facts are dropped instead of guessed.
pub(crate) fn unique_name<'a>(symbols: &'a [SymbolRecord], name: &str) -> Option<&'a SymbolRecord> {
    let mut hits = symbols.iter().filter(|s| s.name == name);
    let first = hits.next()?;
    hits.next().is_none().then_some(first)
}

/// The innermost function or method holding `byte`.
pub(crate) fn innermost_callable(symbols: &[SymbolRecord], byte: usize) -> Option<&SymbolRecord> {
    symbols
        .iter()
        .filter(|s| is_callable(s) && s.byte_start <= byte && byte < s.byte_end)
        .min_by_key(|s| s.byte_end - s.byte_start)
}

static GO_RECEIVER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"^func\s*\(\s*(?:\w+\s+)?\*?\s*(\w+)(?:\[[^\]]*\])?\s*\)")
        .expect("static regex")
});

/// The receiver type of a Go method symbol, read from its (masked) text.
pub(crate) fn go_receiver<'a>(masked: &'a str, method: &SymbolRecord) -> Option<&'a str> {
    GO_RECEIVER
        .captures(masked.get(method.byte_start..method.byte_end)?)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())
}

pub(crate) fn is_callable(s: &SymbolRecord) -> bool {
    matches!(s.kind.as_str(), "function" | "method")
}

/// A contract-definition symbol: what a `.sql`, `.proto` or `.graphql` file declares.
pub(crate) struct Definition<'a> {
    pub name: &'a str,
    pub kind: &'a str,
    pub signature: String,
    /// Byte range in the file.
    pub span: (usize, usize),
    pub line: u32,
}

pub(crate) fn definition_symbol(
    file_id: i64,
    rel_path: &str,
    weight: f64,
    def: Definition<'_>,
) -> SymbolRecord {
    SymbolRecord {
        id: 0,
        file_id,
        file_path: rel_path.to_string(),
        name: def.name.to_string(),
        fqname: format!("{rel_path}::{}", def.name),
        kind: def.kind.to_string(),
        signature: def.signature,
        start_line: def.line,
        end_line: def.line,
        byte_start: def.span.0,
        byte_end: def.span.1,
        parent_id: None,
        is_test: false,
        deprioritize_weight: weight,
    }
}

pub(crate) fn line_at(source: &str, byte: usize) -> u32 {
    crate::xlang::line_at(source, byte)
}

#[cfg(test)]
mod robustness {
    use crate::extract_file;

    /// One representative source per language the extractors read. A multi-byte character
    /// inserted at every char boundary puts every cut and window of the byte-index code on every
    /// possible alignment; none may panic, because a panic in one file stops the whole sync.
    const SOURCES: [(&str, &str, &str); 11] = [
        (
            "typescript",
            "a.ts",
            "import { gql } from 'x/graphql';\nconst Q = gql`query { user(id: 1) { id } }`;\nfunction load() { return Q; }\nconst c = new GreeterClient(addr);\nfunction greet() { return c.sayHello({}); }\nbus.publish('orders', {});\nbus.subscribe('orders', () => {});\n",
        ),
        (
            "javascript",
            "b.js",
            "const resolvers = { Query: { user: (p, a) => find(a), async orders() { return []; } } };\nconst T = gql`mutation { go(i: 1) { id } }`;\nfunction run() { return T; }\n",
        ),
        (
            "python",
            "c.py",
            "class Order(Base):\n    __tablename__ = \"orders\"\n\n@query.field(\"user\")\ndef resolve_user(*_):\n    return 1\n\ndef greet():\n    stub = GreeterStub(channel)\n    return stub.SayHello(req)\n\nbus.publish('orders', 1)\nbus.subscribe(\"orders\", on_order)\n",
        ),
        (
            "go",
            "g.go",
            "package main\nimport (\n\t\"google.golang.org/grpc\"\n\tpb \"x/greeter\"\n)\ntype server struct {\n\tpb.UnimplementedGreeterServer\n\tname string `json:\"x\"`\n}\nfunc (s *server) SayHello(ctx int) error { return nil }\nfunc greet(conn *grpc.ClientConn) {\n\tc := pb.NewGreeterClient(conn)\n\tc.SayHello(ctx, \"가\") // note\n}\n",
        ),
        (
            "go",
            "h.go",
            "package graph\nimport \"github.com/99designs/gqlgen/graphql\"\ntype queryResolver struct{ *Resolver }\nfunc (r *queryResolver) Todos(ctx int) (string, error) { return \"é\", nil }\n",
        ),
        (
            "ruby",
            "i.rb",
            "# graphql\nrequire 'grpc'\nclass Types::QueryType < Types::Base\n  def user_list\n  end\nend\nstub = Demo::Greeter::Stub.new('x')\n",
        ),
        (
            "go",
            "j.go",
            "package events\nfunc pub(ch *Channel, nc *Conn) {\n\tch.Publish(\"ex\", \"rk\", false, false, msg) // 가\n\tnc.Publish(ctx, `t.é`, d)\n\tm := kafka.ReaderConfig{GroupTopics: []string{\"g😀\"}, Topic: \"t\"}\n\t/* nc.Subscribe(\"x\", cb) */\n}\n",
        ),
        (
            "typescript",
            "k.ts",
            "import * as grpc from '@grpc/grpc-js';\nfunction sayHello(call: any, cb: any) {}\nfunction chat(call: any) {}\nserver.addService((pkg.Greeter.service as any), { sayHello, 가: chat, 'é': sayHello.bind(this), ...rest, z: <any>chat });\n",
        ),
        (
            "proto",
            "d.proto",
            "syntax = \"proto3\";\npackage demo.v1;\n// service Fake { rpc No(A) returns (B); }\nservice Greeter {\n  rpc SayHello (HelloRequest) returns (HelloReply);\n}\n",
        ),
        (
            "sql",
            "e.sql",
            "-- CREATE TABLE no (id int);\nCREATE TABLE users (id int, name text DEFAULT 'it''s');\nINSERT INTO users VALUES (1, 'a;b');\nCREATE TABLE IF NOT EXISTS public.orders (id int);\n",
        ),
        (
            "graphql",
            "f.graphql",
            "\"\"\"desc { }\"\"\"\ntype Query implements Node @key(fields: \"id\") {\n  user(id: ID!): User\n  \"field doc\"\n  orders: [Order!]!\n}\nextend type Mutation { go: Boolean }\n",
        ),
    ];

    #[test]
    fn multibyte_text_at_every_char_boundary_never_panics_an_extractor() {
        for (lang, path, source) in SOURCES {
            for unit in ["가", "😀", "é"] {
                for repeat in [1, 100] {
                    let insert = unit.repeat(repeat);
                    for at in (0..=source.len()).filter(|i| source.is_char_boundary(*i)) {
                        let mut text = String::with_capacity(source.len() + insert.len());
                        text.push_str(&source[..at]);
                        text.push_str(&insert);
                        text.push_str(&source[at..]);
                        let _ = extract_file(1, path, lang, &text, 1.0);
                    }
                }
            }
        }
    }
}
