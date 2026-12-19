//! End-to-end: index fixture projects whose two sides of a contract (ORM model and DDL, gRPC
//! client and `.proto` service, GraphQL operation and schema, event publisher and subscriber)
//! live in different files and languages, and check which edges the graph rebuild writes.

use crate::indexer::sync_index_force;
use sch_core::Config;
use sch_store::Store;
use std::fs;

fn indexed(files: &[(&str, &str)]) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in files {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let cfg = Config::for_project(dir.path());
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    (dir, store)
}

/// `(src name, dst name, confidence)` of every stored edge of `kind`, sorted.
fn edges(store: &Store, kind: &str) -> Vec<(String, String, f64)> {
    let names: std::collections::HashMap<i64, String> = store
        .all_symbols()
        .unwrap()
        .into_iter()
        .map(|s| (s.id, s.name))
        .collect();
    let mut out: Vec<(String, String, f64)> = store
        .all_edges()
        .unwrap()
        .into_iter()
        .filter(|e| e.kind.as_str() == kind)
        .map(|e| {
            (
                names[&e.src_id].clone(),
                names[&e.dst_id].clone(),
                e.confidence,
            )
        })
        .collect();
    out.sort_by(|a, b| (&a.0, &a.1).cmp(&(&b.0, &b.1)));
    out
}

fn pairs(store: &Store, kind: &str) -> Vec<(String, String)> {
    edges(store, kind)
        .into_iter()
        .map(|(a, b, _)| (a, b))
        .collect()
}

fn pair(a: &str, b: &str) -> (String, String) {
    (a.to_string(), b.to_string())
}

// ---- ORM model <-> table -------------------------------------------------------------------

const DDL: (&str, &str) = (
    "db/schema.sql",
    "-- CREATE TABLE commented_out (id int);\n\
     CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT);\n\
     CREATE TABLE IF NOT EXISTS orders (id INTEGER);\n\
     /* CREATE TABLE block_commented (id int); */\n\
     CREATE TABLE Invoices (id INTEGER);\n",
);

#[test]
fn orm_model_links_to_the_table_it_names() {
    let (_dir, store) = indexed(&[
        DDL,
        (
            "app/models.py",
            "class User(Base):\n    __tablename__ = \"users\"\n    id = Column(Integer)\n\n\
             class Order(Base):\n    __tablename__ = 'orders'\n",
        ),
    ]);
    assert_eq!(
        pairs(&store, "orm_map"),
        vec![pair("Order", "orders"), pair("User", "users")]
    );
}

#[test]
fn orm_model_with_look_alike_or_missing_or_commented_table_stays_unlinked() {
    let (_dir, store) = indexed(&[
        DDL,
        (
            "app/models.py",
            "class Singular(Base):\n    __tablename__ = \"user\"\n\n\
             class Ghost(Base):\n    __tablename__ = \"ghosts\"\n\n\
             class Hidden(Base):\n    __tablename__ = \"commented_out\"\n\n\
             class Blocked(Base):\n    __tablename__ = \"block_commented\"\n\n\
             class NotAModel:\n    table = \"users\"\n\n\
             class Dynamic(Base):\n    __tablename__ = prefix + \"users\"\n",
        ),
    ]);
    assert_eq!(pairs(&store, "orm_map"), Vec::<(String, String)>::new());
}

#[test]
fn orm_case_only_difference_links_with_lower_confidence_than_an_exact_name() {
    let (_dir, store) = indexed(&[
        DDL,
        (
            "app/models.py",
            "class Invoice(Base):\n    __tablename__ = \"invoices\"\n\n\
             class User(Base):\n    __tablename__ = \"users\"\n",
        ),
    ]);
    let found = edges(&store, "orm_map");
    let conf = |model: &str| found.iter().find(|e| e.0 == model).unwrap().2;
    assert_eq!(found.len(), 2, "{found:?}");
    assert!(conf("User") > conf("Invoice"), "{found:?}");
}

#[test]
fn orm_table_defined_under_two_schemas_is_ambiguous_and_stays_unlinked() {
    let (_dir, store) = indexed(&[
        (
            "db/a.sql",
            "CREATE TABLE tenant_a.accounts (id INTEGER);\nCREATE TABLE users (id INTEGER);\n",
        ),
        ("db/b.sql", "CREATE TABLE tenant_b.accounts (id INTEGER);\n"),
        (
            "app/models.py",
            "class Account(Base):\n    __tablename__ = \"accounts\"\n\n\
             class User(Base):\n    __tablename__ = \"users\"\n",
        ),
    ]);
    assert_eq!(pairs(&store, "orm_map"), vec![pair("User", "users")]);
}

#[test]
fn orm_sql_table_symbols_are_searchable() {
    let (_dir, store) = indexed(&[DDL]);
    let hit = store.get_symbols_by_exact_name("users", 5).unwrap();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0].kind, "table");
    assert_eq!(hit[0].file_path, "db/schema.sql");
}

// ---- gRPC client / .proto service / server handler ------------------------------------------

const PROTO: (&str, &str) = (
    "proto/greeter.proto",
    "syntax = \"proto3\";\n\
     package demo.v1;\n\
     // service Fake { rpc Nope (A) returns (B); }\n\
     service Greeter {\n\
       rpc SayHello (HelloRequest) returns (HelloReply);\n\
       rpc Chat (stream Msg) returns (stream Msg) { option (x) = { y: \"}\" }; }\n\
     }\n\
     service Other {\n\
       rpc SayHello (A) returns (B);\n\
     }\n",
);

const GRPC_CLIENTS: &[(&str, &str)] = &[
    (
        "clients/client.py",
        "import greeter_pb2_grpc\n\n\
         def greet_py(channel):\n    stub = greeter_pb2_grpc.GreeterStub(channel)\n    return stub.SayHello(req)\n\n\
         def look_alike_stub(channel):\n    stub = GreeterStubby(channel)\n    return stub.SayHello(req)\n\n\
         def no_stub(thing):\n    return thing.SayHello(1)\n",
    ),
    (
        "clients/client.rs",
        "use tonic::transport::Channel;\n\
         async fn greet_rs() {\n    let mut client = GreeterClient::connect(\"http://x\").await.unwrap();\n    client.say_hello(r).await;\n}\n\
         async fn http_rs() {\n    let c = HttpClient::new();\n    c.say_hello(r);\n}\n",
    ),
    (
        "clients/client.ts",
        "import * as grpc from '@grpc/grpc-js';\n\
         function greetTs() {\n  const client = new GreeterClient(addr, creds);\n  client.sayHello(req, cb);\n}\n",
    ),
    (
        "clients/client.rb",
        "require 'greeter_services_pb'\n\
         def greet_rb\n  stub = Demo::V1::Greeter::Stub.new(addr, :this_channel_is_insecure)\n  stub.say_hello(req)\nend\n",
    ),
];

const GRPC_SERVERS: &[(&str, &str)] = &[
    (
        "servers/server.py",
        "import greeter_pb2_grpc\n\n\
         class GreeterImpl(greeter_pb2_grpc.GreeterServicer):\n    def SayHello(self, request, context):\n        pass\n",
    ),
    (
        "servers/impostor.py",
        "import grpc\n\nclass Impostor(object):\n    def SayHello(self, request, context):\n        pass\n",
    ),
    (
        "servers/server.rs",
        "use tonic::{Request, Response};\n\
         struct MyGreeter;\n\
         impl greeter_server::Greeter for MyGreeter {\n    async fn say_hello(&self, r: Request<X>) {}\n}\n\
         impl std::fmt::Display for MyGreeter {\n    fn fmt(&self) {}\n}\n",
    ),
    (
        "servers/server.rb",
        "require 'greeter_services_pb'\n\
         class RubyGreeter < Demo::V1::Greeter::Service\n  def say_hello(req, call)\n  end\nend\n",
    ),
    (
        "servers/server.ts",
        "import * as grpc from '@grpc/grpc-js';\n\
         class TsGreeter implements GreeterServer {\n  sayHello(call, cb) {}\n}\n",
    ),
];

fn project_with(base: &[(&str, &str)], more: &[(&str, &str)]) -> (tempfile::TempDir, Store) {
    let mut files = base.to_vec();
    files.extend_from_slice(more);
    indexed(&files)
}

#[test]
fn grpc_clients_link_to_the_rpc_of_their_stub_and_through_it_to_the_handlers() {
    let (_dir, store) = project_with(&[PROTO], &[GRPC_CLIENTS, GRPC_SERVERS].concat());
    let calls = pairs(&store, "grpc_link");
    for client in ["greet_py", "greet_rs", "greetTs", "greet_rb"] {
        assert!(
            calls.contains(&pair(client, "demo.v1.Greeter/SayHello")),
            "{client} -> rpc missing in {calls:?}"
        );
    }
    for (rpc_handler, label) in [
        ("SayHello", "python"),
        ("say_hello", "rust/ruby"),
        ("sayHello", "ts"),
    ] {
        assert!(
            calls.contains(&pair("demo.v1.Greeter/SayHello", rpc_handler)),
            "rpc -> {label} handler {rpc_handler} missing in {calls:?}"
        );
    }
    assert!(calls.contains(&pair("greet_py", "SayHello")), "{calls:?}");
    assert!(calls.contains(&pair("greetTs", "sayHello")), "{calls:?}");
}

#[test]
fn grpc_look_alikes_do_not_link() {
    let (_dir, store) = project_with(&[PROTO], &[GRPC_CLIENTS, GRPC_SERVERS].concat());
    let calls = pairs(&store, "grpc_link");
    for src in ["look_alike_stub", "no_stub", "http_rs", "Impostor"] {
        assert!(
            calls.iter().all(|(a, b)| a != src && b != src),
            "{src} must not link: {calls:?}"
        );
    }
    assert!(
        calls.iter().all(|(a, _)| a != "demo.v1.Other/SayHello"),
        "Other service has no client or handler: {calls:?}"
    );
    assert!(
        !calls.iter().any(|(_, b)| b == "fmt"),
        "a std trait impl is not a handler: {calls:?}"
    );
}

#[test]
fn grpc_service_name_defined_in_two_packages_is_ambiguous_and_stays_unlinked() {
    let (_dir, store) = indexed(&[
        (
            "proto/v1.proto",
            "package a.v1;\nservice Greeter { rpc SayHello (A) returns (B); }\n",
        ),
        (
            "proto/v2.proto",
            "package a.v2;\nservice Greeter { rpc SayHello (A) returns (B); }\n",
        ),
        GRPC_CLIENTS[0],
    ]);
    let calls = pairs(&store, "grpc_link");
    assert!(
        calls.iter().all(|(a, _)| a != "greet_py"),
        "ambiguous service must not link: {calls:?}"
    );
}

#[test]
fn grpc_proto_rpcs_are_symbols_named_by_package_service_and_method() {
    let (_dir, store) = indexed(&[PROTO]);
    let mut rpcs: Vec<String> = store
        .all_symbols()
        .unwrap()
        .into_iter()
        .filter(|s| s.kind == "rpc")
        .map(|s| s.name)
        .collect();
    rpcs.sort();
    assert_eq!(
        rpcs,
        [
            "demo.v1.Greeter/Chat",
            "demo.v1.Greeter/SayHello",
            "demo.v1.Other/SayHello"
        ]
    );
}
