//! End-to-end: `explore` and `analyze_impact` given `edge_types` list only the edges of the kinds
//! asked for. Each contract kind gets a hub symbol with one edge of its kind and one plain call,
//! so a filter that lets a kind through when it was not asked for (or drops it when it was) is
//! seen on both tools.

use crate::indexer::sync_index_force;
use crate::mcp::McpServer;
use sch_core::{Config, ToolProfile};
use sch_store::Store;
use serde_json::{Value, json};
use std::fs;
use std::sync::Arc;

const KINDS: [&str; 5] = [
    "orm_map",
    "grpc_link",
    "graphql_link",
    "event_link",
    "http_call",
];

/// One contract kind: the symbol that has an edge of it, the neighbours it must show, and the
/// neighbour reached through a plain call that only an unfiltered or `calls` query shows.
struct Hub {
    kind: &'static str,
    name: &'static str,
    linked: &'static [&'static str],
    caller: &'static str,
}

const HUBS: [Hub; 5] = [
    Hub {
        kind: "orm_map",
        name: "Customer",
        linked: &["customers"],
        caller: "make_customer",
    },
    Hub {
        kind: "grpc_link",
        name: "greet_py",
        linked: &["demo.v1.Greeter/SayHello"],
        caller: "run_greeting",
    },
    Hub {
        kind: "graphql_link",
        name: "loadMe",
        linked: &["Query.me"],
        caller: "showScreen",
    },
    Hub {
        kind: "event_link",
        name: "publish_order",
        linked: &["onOrders", "consumeNats"],
        caller: "checkout",
    },
    Hub {
        kind: "http_call",
        name: "getUser",
        linked: &["loadUser", "pull_user"],
        caller: "boot",
    },
];

const FILES: &[(&str, &str)] = &[
    (
        "db/schema.sql",
        "CREATE TABLE customers (id INTEGER PRIMARY KEY);\n",
    ),
    (
        "app/models.py",
        "class Customer(Base):\n    __tablename__ = \"customers\"\n",
    ),
    (
        "app/service.py",
        "def make_customer():\n    return Customer()\n",
    ),
    (
        "proto/greeter.proto",
        "syntax = \"proto3\";\npackage demo.v1;\nservice Greeter {\n  rpc SayHello (HelloRequest) returns (HelloReply);\n}\n",
    ),
    (
        "clients/client.py",
        "import greeter_pb2_grpc\n\n\
         def greet_py(channel):\n    stub = greeter_pb2_grpc.GreeterStub(channel)\n    return stub.SayHello(req)\n",
    ),
    (
        "clients/wrapper.py",
        "def run_greeting():\n    return greet_py(None)\n",
    ),
    (
        "servers/server.py",
        "import greeter_pb2_grpc\n\n\
         class GreeterImpl(greeter_pb2_grpc.GreeterServicer):\n    def SayHello(self, request, context):\n        pass\n",
    ),
    ("schema/schema.graphql", "type Query {\n  me: User\n}\n"),
    (
        "clients/api.ts",
        "import { gql } from '@apollo/client';\n\
         const GET_ME = gql`query Me { me { id } }`;\n\
         function loadMe() { return client.query({ query: GET_ME }); }\n",
    ),
    (
        "clients/screen.ts",
        "function showScreen() { return loadMe(); }\n",
    ),
    (
        "events/publisher.py",
        "def publish_order(producer):\n    producer.send(\"orders.created\", payload)\n",
    ),
    (
        "events/subscriber.ts",
        "function onOrders(consumer) { consumer.subscribe(['orders.created']); }\n",
    ),
    (
        "events/worker.go",
        "package events\n\nfunc consumeNats(nc *Conn) {\n\tnc.Subscribe(\"orders.created\", handler)\n}\n",
    ),
    (
        "events/checkout.py",
        "def checkout(p):\n    return publish_order(p)\n",
    ),
    (
        "server/app.js",
        "const router = require('./users');\nconst app = express();\napp.use('/api', router);\n",
    ),
    (
        "server/users.js",
        "const router = express.Router();\nfunction getUser(req, res) {}\nrouter.get('/users/:id', getUser);\nfunction boot() { return getUser({}, {}); }\n",
    ),
    (
        "web/client.ts",
        "export function loadUser(id: number) { return fetch('/api/users/' + id); }\n",
    ),
    (
        "tools/sync.py",
        "import requests\ndef pull_user(i):\n    return requests.get(f'/api/users/{i}')\n",
    ),
];

async fn project() -> (tempfile::TempDir, Arc<McpServer>, Store) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in FILES {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let mut cfg = Config::for_project(dir.path());
    cfg.tool_profile = ToolProfile::Full;
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    (dir, McpServer::new(cfg).await.unwrap(), store)
}

fn symbol_id(store: &Store, name: &str) -> i64 {
    let hits = store.get_symbols_by_exact_name(name, 5).unwrap();
    assert_eq!(hits.len(), 1, "{name} must be unique in the fixture");
    hits[0].id
}

/// The neighbour rows `explore` prints for `hub`: the comma-separated rows after `<- ` and
/// `-> `, without the `none` it prints for an empty side.
async fn explore_rows(srv: &McpServer, hub: &str, edge_types: Option<&str>) -> Vec<String> {
    let mut args = json!({"query": hub, "direction": "both"});
    if let Some(kinds) = edge_types {
        args["edge_types"] = json!(kinds);
    }
    let out = srv.dispatch_tool("explore", args).await.unwrap();
    out.as_str()
        .expect("explore returns text")
        .lines()
        .filter_map(|l| l.strip_prefix("<- ").or_else(|| l.strip_prefix("-> ")))
        .flat_map(|line| line.split(", "))
        .filter(|row| *row != "none")
        .map(str::to_string)
        .collect()
}

/// The `rows` `analyze_impact` returns for `id`.
async fn impact_rows(srv: &McpServer, id: i64, edge_types: Option<&str>) -> Vec<String> {
    let mut args = json!({"symbol_id": id, "direction": "both"});
    if let Some(kinds) = edge_types {
        args["edge_types"] = json!(kinds);
    }
    let out: Value = srv.dispatch_tool("analyze_impact", args).await.unwrap();
    out["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("no rows in {out}"))
        .iter()
        .map(|r| r.as_str().unwrap().to_string())
        .collect()
}

/// Whether a row names `name`; a `~` after the name marks a low-confidence edge.
fn mentions(rows: &[String], name: &str) -> bool {
    rows.iter().any(|r| {
        r.split_whitespace()
            .any(|word| word.trim_end_matches('~') == name)
    })
}

fn only_kind(rows: &[String], kind: &str) -> bool {
    let tag = format!("[{kind}]");
    rows.iter().all(|r| r.contains(&tag))
}

/// What a query with `edge_types=<asked>` must list for `hub`, for both tools.
async fn check(srv: &McpServer, store: &Store, hub: &Hub, asked: &str) {
    let id = symbol_id(store, hub.name);
    let views = [
        ("explore", explore_rows(srv, hub.name, Some(asked)).await),
        ("analyze_impact", impact_rows(srv, id, Some(asked)).await),
    ];
    for (tool, rows) in views {
        let label = format!("{tool} {} edge_types={asked}: {rows:?}", hub.name);
        if asked == hub.kind {
            assert!(!rows.is_empty() && only_kind(&rows, hub.kind), "{label}");
            for linked in hub.linked {
                assert!(mentions(&rows, linked), "{linked} missing in {label}");
            }
            assert!(!mentions(&rows, hub.caller), "{label}");
        } else if asked == "calls" {
            assert!(mentions(&rows, hub.caller), "{label}");
            assert!(rows.iter().all(|r| !r.contains('[')), "{label}");
            for linked in hub.linked {
                assert!(!mentions(&rows, linked), "{linked} not hidden in {label}");
            }
        } else {
            assert!(rows.is_empty(), "an unrelated kind lists nothing: {label}");
        }
    }
}

#[tokio::test]
async fn without_edge_types_every_kind_shows_beside_the_plain_call() {
    let (_dir, srv, store) = project().await;
    for hub in &HUBS {
        let id = symbol_id(&store, hub.name);
        for rows in [
            explore_rows(&srv, hub.name, None).await,
            impact_rows(&srv, id, None).await,
        ] {
            assert!(mentions(&rows, hub.caller), "{}: {rows:?}", hub.name);
            for linked in hub.linked {
                assert!(mentions(&rows, linked), "{}: {rows:?}", hub.name);
            }
            assert!(
                rows.iter().any(|r| r.contains(&format!("[{}]", hub.kind))),
                "{}: {rows:?}",
                hub.name
            );
        }
    }
}

#[tokio::test]
async fn edge_types_lists_only_the_chosen_contract_kind() {
    let (_dir, srv, store) = project().await;
    for hub in &HUBS {
        check(&srv, &store, hub, hub.kind).await;
    }
}

#[tokio::test]
async fn edge_types_calls_hides_every_contract_kind() {
    let (_dir, srv, store) = project().await;
    for hub in &HUBS {
        check(&srv, &store, hub, "calls").await;
    }
}

#[tokio::test]
async fn edge_types_of_another_contract_kind_lists_nothing() {
    let (_dir, srv, store) = project().await;
    for hub in &HUBS {
        for other in KINDS.iter().filter(|k| **k != hub.kind) {
            check(&srv, &store, hub, other).await;
        }
    }
}
