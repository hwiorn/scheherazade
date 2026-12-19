//! End-to-end: index fixture projects whose two sides of a contract (ORM model and DDL, gRPC
//! client and `.proto` service, GraphQL operation and schema, event publisher and subscriber)
//! live in different files and languages, and check which edges the graph rebuild writes.

use crate::indexer::{sync_index_force, sync_paths};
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

const GO_GRPC: &[(&str, &str)] = &[
    (
        "clients/client.go",
        "package main\n\nimport (\n\t\"google.golang.org/grpc\"\n\tpb \"x/greeter\"\n)\n\n\
         func greetGo(conn *grpc.ClientConn) {\n\tc := pb.NewGreeterClient(conn)\n\tc.SayHello(ctx, req)\n}\n\n\
         func lookAlikeGo(conn *grpc.ClientConn) {\n\tc := pb.NewGreeterClientX(conn)\n\tc.SayHello(ctx, req)\n}\n",
    ),
    (
        "servers/embedded.go",
        "package main\n\nimport \"google.golang.org/grpc\"\n\ntype embeddedServer struct {\n\tpb.UnimplementedGreeterServer\n}\n\n\
         func (s *embeddedServer) SayHello(ctx context.Context, in *pb.HelloRequest) (*pb.HelloReply, error) {\n\treturn nil, nil\n}\n\n\
         func (s *embeddedServer) Chat(stream pb.Greeter_ChatServer) error {\n\treturn nil\n}\n",
    ),
    (
        "servers/plain.go",
        "package main\n\nimport \"google.golang.org/grpc\"\n\ntype plainServer struct{}\n\n\
         func (s *plainServer) SayHello(ctx context.Context) error { return nil }\n\n\
         func (s *plainServer) Chat(ctx context.Context) error { return nil }\n\n\
         func (s *plainServer) Close() {}\n",
    ),
    (
        "servers/partial.go",
        "package main\n\nimport \"google.golang.org/grpc\"\n\ntype partialServer struct{}\n\n\
         func (s *partialServer) SayHello(ctx context.Context) error { return nil }\n",
    ),
    (
        "pb/greeter_grpc.pb.go",
        "package pb\n\nimport \"google.golang.org/grpc\"\n\ntype greeterHelper struct{}\n\n\
         func (s *greeterHelper) SayHello(ctx context.Context) error { return nil }\n\n\
         func (s *greeterHelper) Chat(ctx context.Context) error { return nil }\n",
    ),
    (
        "servers/plain.ts",
        "import * as grpc from '@grpc/grpc-js';\nclass TsPlain {\n  sayHello(call, cb) {}\n  chat(call) {}\n}\n",
    ),
];

fn count(pairs: &[(String, String)], src: &str, dst: &str) -> usize {
    pairs.iter().filter(|(a, b)| a == src && b == dst).count()
}

#[test]
fn grpc_go_clients_embedded_servers_and_method_sets_link_to_the_rpcs() {
    let (_dir, store) = project_with(&[PROTO], GO_GRPC);
    let calls = pairs(&store, "grpc_link");
    assert!(
        calls.contains(&pair("greetGo", "demo.v1.Greeter/SayHello")),
        "{calls:?}"
    );
    // embedded.go (a base) and plain.go (a method set); partial.go and the generated helper are not.
    assert_eq!(
        count(&calls, "demo.v1.Greeter/SayHello", "SayHello"),
        2,
        "{calls:?}"
    );
    assert_eq!(
        count(&calls, "demo.v1.Greeter/Chat", "Chat"),
        2,
        "{calls:?}"
    );
    assert_eq!(
        count(&calls, "demo.v1.Greeter/SayHello", "sayHello"),
        1,
        "{calls:?}"
    );
    assert_eq!(
        count(&calls, "demo.v1.Greeter/Chat", "chat"),
        1,
        "{calls:?}"
    );
    assert!(
        calls
            .iter()
            .all(|(a, b)| a != "lookAlikeGo" && b != "Close"),
        "{calls:?}"
    );
    assert!(
        calls.iter().all(|(a, _)| a != "demo.v1.Other/SayHello"),
        "{calls:?}"
    );
    assert!(calls.contains(&pair("greetGo", "SayHello")), "{calls:?}");
}

#[test]
fn grpc_node_add_service_registrations_link_handlers_to_the_rpcs_their_descriptor_names() {
    let (_dir, store) = project_with(
        &[PROTO, GRPC_CLIENTS[2]],
        &[(
            "servers/registered.js",
            "const grpc = require('@grpc/grpc-js');\n\
             function handleHi(call, cb) {}\nfunction chat(call) {}\nfunction stray(call) {}\n\
             server.addService(pb.Greeter.service, { sayHello: handleHi, chat });\n\
             server.addService(pb.Unknown.service, { sayHello: stray });\n\
             configure('Greeter', { sayHello: stray });\n",
        )],
    );
    let calls = pairs(&store, "grpc_link");
    assert!(
        calls.contains(&pair("demo.v1.Greeter/SayHello", "handleHi")),
        "{calls:?}"
    );
    assert!(
        calls.contains(&pair("demo.v1.Greeter/Chat", "chat")),
        "{calls:?}"
    );
    assert!(calls.contains(&pair("greetTs", "handleHi")), "{calls:?}");
    assert!(
        calls.iter().all(|(a, b)| a != "stray" && b != "stray"),
        "no marker or an unknown service links nothing: {calls:?}"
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

// ---- GraphQL operation / schema root field / resolver ----------------------------------------

const GQL_SCHEMA: (&str, &str) = (
    "schema/schema.graphql",
    "# type Query { commented: String }\n\
     \"\"\"type Query { described: String }\"\"\"\n\
     type Query {\n  user(id: ID!): User @auth(role: ADMIN)\n  me: User\n  orders(filter: OrderFilter = {a: 1}): [Order!]!\n}\n\
     type Mutation { createOrder(input: In!): Order }\n\
     extend type Query { search(q: String): [Hit] }\n\
     type User { posts: [Post] }\n\
     input OrderFilter { status: String }\n",
);

const GQL_CODE: &[(&str, &str)] = &[
    (
        "clients/api.ts",
        "import { gql } from '@apollo/client';\n\
         const GET_ME = gql`query Me { me { id } }`;\n\
         function loadMe() { return client.query({ query: GET_ME }); }\n\
         function loadUser() { return client.query({ query: gql`query U($id: ID!) { who: user(id: $id) { name } }` }); }\n\
         function placeOrder() { return client.mutate({ mutation: gql`mutation { createOrder(input: {a: 1}) { id } }` }); }\n\
         function lookAlike() { return gql`query { userz { id } }`; }\n\
         function nested() { return gql`query { me { posts { id } } }`; }\n\
         function plain() { return client.query({ query: 'query { user }' }); }\n\
         function untouched() { return 1; }\n",
    ),
    (
        "clients/client.py",
        "from gql import gql\n\n\
         def fetch_orders(c):\n    return c.execute(gql(\"\"\"query { orders { id } }\"\"\"))\n",
    ),
    (
        "server/resolvers.js",
        "const graphql = require('graphql');\n\
         function resolveUser(parent, args) {}\n\
         function ghostResolver() {}\n\
         const resolvers = {\n  Query: { user: resolveUser, me() { return 1; }, orders: () => [], ghost: ghostResolver },\n  Mutation: { createOrder(_, args) {} },\n};\n",
    ),
    (
        "server/ariadne_app.py",
        "from ariadne import QueryType\nquery = QueryType()\n\n\
         @query.field(\"search\")\ndef resolve_search(*_, q=None):\n    pass\n",
    ),
    (
        "server/graphene_schema.py",
        "import graphene\n\nclass Query(graphene.ObjectType):\n    def resolve_me(self, info):\n        pass\n\n    def helper(self):\n        pass\n",
    ),
];

fn gql_project() -> (tempfile::TempDir, Store) {
    project_with(&[GQL_SCHEMA], GQL_CODE)
}

#[test]
fn graphql_schema_root_fields_are_symbols_and_nested_or_hidden_ones_are_not() {
    let (_dir, store) = indexed(&[GQL_SCHEMA]);
    let mut fields: Vec<String> = store
        .all_symbols()
        .unwrap()
        .into_iter()
        .filter(|s| s.kind == "graphql_field")
        .map(|s| s.name)
        .collect();
    fields.sort();
    assert_eq!(
        fields,
        [
            "Mutation.createOrder",
            "Query.me",
            "Query.orders",
            "Query.search",
            "Query.user"
        ]
    );
}

#[test]
fn graphql_operations_link_to_root_fields_and_through_them_to_the_resolver() {
    let (_dir, store) = gql_project();
    let links = pairs(&store, "graphql_link");
    for expected in [
        ("loadMe", "Query.me"),
        ("loadUser", "Query.user"),
        ("loadUser", "resolveUser"),
        ("placeOrder", "Mutation.createOrder"),
        ("placeOrder", "createOrder"),
        ("nested", "Query.me"),
        ("fetch_orders", "Query.orders"),
        ("Query.user", "resolveUser"),
        ("Query.me", "me"),
        ("Query.me", "resolve_me"),
        ("Mutation.createOrder", "createOrder"),
        ("Query.search", "resolve_search"),
    ] {
        assert!(
            links.contains(&pair(expected.0, expected.1)),
            "{expected:?} missing in {links:?}"
        );
    }
}

#[test]
fn graphql_go_resolver_structs_and_namespaced_ruby_types_resolve_root_fields() {
    let (_dir, store) = project_with(
        &[GQL_SCHEMA],
        &[
            (
                "graph/schema.resolvers.go",
                "package graph\n\nimport \"github.com/99designs/gqlgen/graphql\"\n\n\
                 type queryResolver struct{ *Resolver }\ntype mutationResolver struct{ *Resolver }\ntype userResolver struct{ *Resolver }\n\n\
                 func (r *queryResolver) User(ctx context.Context, id string) (*User, error) { return nil, nil }\n\n\
                 func (r *queryResolver) Orders(ctx context.Context) ([]*Order, error) { return nil, nil }\n\n\
                 func (r *queryResolver) Ghost(ctx context.Context) (*User, error) { return nil, nil }\n\n\
                 func (r *mutationResolver) CreateOrder(ctx context.Context) (*Order, error) { return nil, nil }\n\n\
                 func (r *userResolver) Posts(ctx context.Context) ([]*Post, error) { return nil, nil }\n",
            ),
            (
                "app/types/query_type.rb",
                "require 'graphql'\nclass Types::QueryType < Types::BaseObject\n  def me\n  end\n  def search\n  end\nend\n",
            ),
        ],
    );
    let links = pairs(&store, "graphql_link");
    for expected in [
        ("Query.user", "User"),
        ("Query.orders", "Orders"),
        ("Mutation.createOrder", "CreateOrder"),
        ("Query.me", "me"),
        ("Query.search", "search"),
    ] {
        assert!(
            links.contains(&pair(expected.0, expected.1)),
            "{expected:?} missing in {links:?}"
        );
    }
    for absent in ["Ghost", "Posts"] {
        assert!(
            links.iter().all(|(_, b)| b != absent),
            "{absent} resolves no root field: {links:?}"
        );
    }
}

#[test]
fn graphql_look_alikes_and_unknown_coordinates_do_not_link() {
    let (_dir, store) = gql_project();
    let links = pairs(&store, "graphql_link");
    for name in ["lookAlike", "plain", "untouched", "ghostResolver", "helper"] {
        assert!(
            links.iter().all(|(a, b)| a != name && b != name),
            "{name} must not link: {links:?}"
        );
    }
    assert!(
        links.iter().all(|(_, b)| b != "Query.posts"),
        "nested fields are not root coordinates: {links:?}"
    );
}

#[test]
fn graphql_field_with_two_resolvers_links_the_operation_to_the_field_only() {
    let (_dir, store) = gql_project();
    let links = pairs(&store, "graphql_link");
    assert!(links.contains(&pair("loadMe", "Query.me")), "{links:?}");
    assert!(
        !links.contains(&pair("loadMe", "me")) && !links.contains(&pair("loadMe", "resolve_me")),
        "two resolvers make the operation-to-resolver link ambiguous: {links:?}"
    );
}

// ---- event publisher / subscriber -----------------------------------------------------------

const EVENT_FILES: &[(&str, &str)] = &[
    (
        "events/publisher.py",
        "def publish_order(producer):\n    producer.send(\"orders.created\", payload)\n\n\
         def publish_dynamic(producer, tenant):\n    producer.send(\"orders.\" + tenant, payload)\n\n\
         def publish_url(client):\n    client.publish(\"https://example.com/orders\", 1)\n\n\
         def publish_commented(producer):\n    # producer.send(\"orders.created\", payload)\n    pass\n\n\
         def publish_versioned(producer):\n    producer.send(\"orders.created.v2\", payload)\n",
    ),
    (
        "events/subscriber.ts",
        "function onOrders(consumer) { consumer.subscribe(['orders.created', 'orders.refunded']); }\n\
         function onOther(consumer) { consumer.subscribe('orders.other'); }\n\
         function dynamicSub(c, t) { c.subscribe(t); }\n",
    ),
    (
        "events/bus.rs",
        "fn emit_refund(bus: &Bus) {\n    bus.publish(\"orders.refunded\", 1);\n}\n",
    ),
    (
        "events/worker.go",
        "package events\n\nfunc consumeNats(nc *Conn) {\n\tnc.Subscribe(\"orders.created\", handler)\n}\n",
    ),
];

#[test]
fn events_link_subscribers_to_publishers_of_the_same_literal_topic() {
    let (_dir, store) = indexed(EVENT_FILES);
    let links = pairs(&store, "event_link");
    assert_eq!(
        links,
        vec![
            pair("consumeNats", "publish_order"),
            pair("onOrders", "emit_refund"),
            pair("onOrders", "publish_order"),
        ]
    );
}

#[test]
fn go_events_read_the_argument_slot_the_client_uses_and_kafka_literals() {
    let (_dir, store) = indexed(&[
        (
            "events/pub.go",
            "package events\n\nfunc pubAmqp(ch *Channel) {\n\tch.Publish(\"exch\", \"rk.go\", false, false, msg)\n}\n\n\
             func pubKafka() {\n\tm := kafka.Message{Topic: \"k.topic\", Value: v}\n\t_ = m\n}\n\n\
             func pubExpvar() {\n\texpvar.Publish(\"metric.x\", v)\n}\n\n\
             func pubConcat(nc *Conn, id string) {\n\tnc.Publish(\"a.\"+id, d)\n}\n\n\
             func pubCommented(nc *Conn) {\n\t// nc.Publish(\"gone.topic\", d)\n}\n",
        ),
        (
            "events/sub.go",
            "package events\n\nfunc goSub() {\n\tr := kafka.ReaderConfig{GroupTopics: []string{\"k.topic\"}}\n\t_ = r\n}\n",
        ),
        (
            "events/sub.py",
            "def on_rk(c):\n    c.subscribe(['rk.go'])\n\ndef on_exch(c):\n    c.subscribe('exch')\n\ndef on_gone(c):\n    c.subscribe('gone.topic')\n",
        ),
        (
            "events/sub.ts",
            "function onKafka(c) { c.subscribe('k.topic'); }\nfunction onMetric(c) { c.subscribe('metric.x'); }\nfunction onDyn(c) { c.subscribe('a.'); }\n",
        ),
    ]);
    assert_eq!(
        pairs(&store, "event_link"),
        vec![
            pair("goSub", "pubKafka"),
            pair("onKafka", "pubKafka"),
            pair("on_rk", "pubAmqp"),
        ]
    );
}

#[test]
fn events_with_computed_commented_or_url_topics_do_not_link() {
    let (_dir, store) = indexed(EVENT_FILES);
    let links = pairs(&store, "event_link");
    for name in [
        "publish_dynamic",
        "publish_url",
        "publish_commented",
        "publish_versioned",
        "onOther",
        "dynamicSub",
    ] {
        assert!(
            links.iter().all(|(a, b)| a != name && b != name),
            "{name} must not link: {links:?}"
        );
    }
}

#[test]
fn events_topic_with_too_many_publishers_is_ambiguous_and_stays_unlinked() {
    let mut files: Vec<(String, String)> = (0..17)
        .map(|i| {
            (
                format!("pub/p{i}.py"),
                format!("def pub{i}(p):\n    p.send(\"busy\", 1)\n"),
            )
        })
        .collect();
    files.push((
        "sub/s.ts".into(),
        "function listen(c) { c.subscribe('busy'); }\n".into(),
    ));
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let (_dir, store) = indexed(&refs);
    assert_eq!(pairs(&store, "event_link"), Vec::<(String, String)>::new());
}

#[test]
fn events_published_and_subscribed_in_one_file_are_an_in_process_bus_and_do_not_link() {
    let (_dir, store) = indexed(&[(
        "bus/bus_test.rb",
        "def test_a(bus)\n  bus.subscribe(\"a.b\")\nend\n\ndef test_b(bus)\n  bus.publish(\"a.b\", 1)\nend\n",
    )]);
    assert_eq!(pairs(&store, "event_link"), Vec::<(String, String)>::new());
}

// ---- indexes built before the contract links existed -----------------------------------------

#[test]
fn an_index_from_before_the_contract_links_gains_them_on_the_next_sync() {
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in [
        DDL,
        (
            "app/models.py",
            "class User(Base):\n    __tablename__ = \"users\"\n",
        ),
    ] {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }
    let cfg = Config::for_project(dir.path());
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    assert_eq!(pairs(&store, "orm_map"), vec![pair("User", "users")]);

    // What a previous release left behind: no facts, no table symbols, no edges, old policy.
    store
        .connection()
        .execute_batch(
            "DELETE FROM edges WHERE kind = 'orm_map';
             DELETE FROM symbols WHERE kind = 'table';
             DELETE FROM edge_hint_rows WHERE kind_id =
                 (SELECT id FROM hint_names WHERE name = 'xlink_fact');
             UPDATE files SET extraction_policy = '9:compact';
             UPDATE sch_meta SET value = '9:compact' WHERE key = 'extraction_policy_version';",
        )
        .unwrap();
    assert_eq!(pairs(&store, "orm_map"), Vec::<(String, String)>::new());

    sync_index_force(&cfg, &mut store).unwrap();
    assert_eq!(pairs(&store, "orm_map"), vec![pair("User", "users")]);
}

#[test]
fn an_incremental_sync_keeps_links_and_follows_an_edit_of_either_side() {
    let dir = tempfile::tempdir().unwrap();
    let write = |rel: &str, body: &str| {
        let path = dir.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    write(DDL.0, DDL.1);
    write(
        "app/models.py",
        "class User(Base):\n    __tablename__ = \"users\"\n",
    );
    write("app/util.py", "def helper():\n    return 1\n");
    let cfg = Config::for_project(dir.path());
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    assert_eq!(pairs(&store, "orm_map"), vec![pair("User", "users")]);

    write(
        "app/util.py",
        "def helper():\n    return 2\n\ndef extra():\n    pass\n",
    );
    sync_paths(&cfg, &mut store, &["app/util.py".to_string()]).unwrap();
    assert_eq!(
        pairs(&store, "orm_map"),
        vec![pair("User", "users")],
        "editing an unrelated file must not drop the link"
    );

    write(
        "app/models.py",
        "class User(Base):\n    __tablename__ = \"orders\"\n",
    );
    sync_paths(&cfg, &mut store, &["app/models.py".to_string()]).unwrap();
    assert_eq!(pairs(&store, "orm_map"), vec![pair("User", "orders")]);

    write(
        DDL.0,
        "CREATE TABLE users (id INTEGER);\nCREATE TABLE ledger (id INTEGER);\n",
    );
    sync_paths(&cfg, &mut store, &[DDL.0.to_string()]).unwrap();
    assert_eq!(
        pairs(&store, "orm_map"),
        Vec::<(String, String)>::new(),
        "dropping the table from the DDL removes the link"
    );
}
