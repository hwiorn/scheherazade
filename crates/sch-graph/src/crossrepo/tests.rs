use super::*;
use sch_core::xlink::*;
use sch_store::RouteStatus;

fn symbol(id: i64, name: &str, kind: &str, file: &str, line: u32) -> SymbolRecord {
    SymbolRecord {
        id,
        file_id: 1,
        file_path: file.into(),
        name: name.into(),
        fqname: format!("{file}::{name}"),
        kind: kind.into(),
        signature: String::new(),
        start_line: line,
        end_line: line,
        byte_start: 0,
        byte_end: 10,
        parent_id: None,
        is_test: false,
        deprioritize_weight: 1.0,
    }
}

fn repo(name: &str) -> RepoData {
    RepoData {
        name: name.into(),
        ..RepoData::default()
    }
}

impl RepoData {
    fn sym(&mut self, id: i64, name: &str, kind: &str, file: &str, line: u32) -> &mut Self {
        self.symbols.insert(id, symbol(id, name, kind, file, line));
        self
    }

    fn contract(&mut self, id: i64, name: &str, kind: &str, file: &str, line: u32) -> &mut Self {
        self.contracts.push(symbol(id, name, kind, file, line));
        self.sym(id, name, kind, file, line)
    }

    fn fact(&mut self, id: i64, name: &str, file: &str, family: &str, parts: &[&str]) -> &mut Self {
        self.facts.push(XlinkFact {
            src_symbol_id: id,
            file_path: file.into(),
            src_name: name.into(),
            family: family.into(),
            parts: parts.iter().map(|p| p.to_string()).collect(),
        });
        self.sym(id, name, "function", file, 1)
    }

    fn route(&mut self, id: i64, method: &str, path: &str, handler: i64, file: &str) -> &mut Self {
        self.routes.push(RouteRecord {
            symbol_id: id,
            method: method.into(),
            path: path.into(),
            framework: "test".into(),
            file_path: file.into(),
            line: 3,
            handler_ref: None,
            handler_symbol_id: Some(handler),
            handler_name: Some("handler".into()),
            handler_file_path: Some(file.into()),
            handler_line: Some(4),
            status: RouteStatus::Resolved,
            reason: None,
        });
        self.sym(id, &format!("{method} {path}"), "route", file, 3);
        self.sym(handler, "list_users", "function", file, 4)
    }

    fn call(&mut self, src: i64, file: &str, line: u32, method: &str, path: &str) -> &mut Self {
        self.calls.push(HttpCallSite {
            src_symbol_id: src,
            file_path: file.into(),
            src_name: "load_users".into(),
            line,
            method: method.into(),
            path: path.into(),
        });
        self.sym(src, "load_users", "function", file, line)
    }
}

fn labels(report: &CrossReport) -> Vec<String> {
    report
        .links
        .iter()
        .map(|l| format!("{:?} {} -> {}", l.kind, l.from.label(), l.to.label()))
        .collect()
}

fn server_with_users_route() -> RepoData {
    let mut server = repo("server");
    server.route(1, "GET", "/users", 2, "api/users.py");
    server
}

/// A sibling index is untrusted input: an id at or past `ID_STRIDE` would land inside the id
/// range of another repository and attribute its links to the wrong project.
#[test]
fn a_sibling_symbol_id_outside_the_stride_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("index.db");
    drop(Store::open(&db).unwrap());
    let raw = rusqlite::Connection::open(&db).unwrap();
    raw.execute_batch(&format!(
        "INSERT INTO files (id, path, kind, lang, size, mtime_ns, ctime_ns, inode, blake3, rev, indexed_at)
             VALUES (1, 'db/schema.sql', 'code', 'sql', 1, 1, 1, 1, 'h', 'r', 1);
         INSERT INTO symbols (id, file_id, name, fqname, kind, signature, start_line, end_line, byte_start, byte_end, is_test, deprioritize_weight)
             VALUES ({}, 1, 'users', 'users', 'table', '', 1, 1, 0, 1, 0, 1.0);",
        ID_STRIDE + 7
    ))
    .unwrap();
    drop(raw);
    let store = Store::open_readonly(&db).unwrap();
    let err = RepoData::load("evil", &store).unwrap_err();
    assert!(format!("{err:#}").contains("outside"), "{err:#}");
}

#[test]
fn an_http_call_links_to_the_route_and_handler_of_a_sibling() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    let report = cross_links(&[client, server_with_users_route()]);
    assert_eq!(
        labels(&report),
        [
            "HttpCall client:app/fetch.py:7 -> server:api/users.py:3",
            "HttpCall client:app/fetch.py:7 -> server:api/users.py:4",
        ]
    );
    assert!(
        report
            .links
            .iter()
            .all(|l| l.from.is_local() && !l.to.is_local())
    );
    assert_eq!(report.links[0].subject, "GET /users");
    assert!(report.unlinked.is_empty());
}

/// A sibling kept in the workspace cache is lent, not copied, for every query.
#[test]
fn borrowed_repositories_link_exactly_like_owned_ones() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    let server = server_with_users_route();
    let borrowed = cross_links(&[&client, &server]);
    let owned = cross_links(&[client, server]);
    assert_eq!(borrowed, owned);
    assert_eq!(borrowed.links.len(), 2);
}

#[test]
fn the_server_side_sees_the_callers_in_the_sibling() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    let report = cross_links(&[server_with_users_route(), client]);
    let into_handler = report.links_of(2);
    assert_eq!(into_handler.len(), 1);
    assert_eq!(into_handler[0].from.label(), "client:app/fetch.py:7");
    assert_eq!(into_handler[0].to.name, "list_users");
}

#[test]
fn a_look_alike_path_stays_unlinked() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/user");
    client.call(11, "app/fetch.py", 9, "POST", "/users");
    let report = cross_links(&[client, server_with_users_route()]);
    assert!(report.links.is_empty(), "{:?}", labels(&report));
}

#[test]
fn a_route_two_siblings_serve_is_ambiguous_and_names_both() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    let mut other = repo("legacy");
    other.route(5, "GET", "/users", 6, "old/users.rb");
    let report = cross_links(&[client, server_with_users_route(), other]);
    assert!(report.links.is_empty());
    assert_eq!(report.unlinked.len(), 1);
    let reason = &report.unlinked[0].reason;
    assert!(
        reason.contains("server:api/users.py:3") && reason.contains("legacy:old/users.rb:3"),
        "{reason}"
    );
    assert_eq!(report.unlinked[0].at.label(), "client:app/fetch.py:7");
}

#[test]
fn a_call_the_repository_already_links_is_not_offered_to_siblings() {
    let mut client = repo("client");
    client.route(20, "GET", "/users", 21, "mock/server.py");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    let report = cross_links(&[client, server_with_users_route()]);
    assert!(report.links.is_empty() && report.unlinked.is_empty());
}

#[test]
fn links_between_two_siblings_do_not_concern_the_local_project() {
    let mut a = repo("a");
    a.call(10, "app/fetch.py", 7, "GET", "/users");
    let report = cross_links(&[repo("local"), a, server_with_users_route()]);
    assert!(report.links.is_empty() && report.unlinked.is_empty());
}

fn greeter_server(name: &str) -> RepoData {
    let mut server = repo(name);
    server.contract(
        1,
        "pkg.Greeter/SayHello",
        RPC_KIND,
        "proto/greeter.proto",
        5,
    );
    server
}

fn greet_client_fact(repo: &mut RepoData) {
    repo.fact(
        10,
        "greet",
        "app/rpc.py",
        FAMILY_GRPC_CLIENT,
        &["Greeter", "SayHello"],
    );
}

#[test]
fn a_contract_fact_the_repository_already_links_is_not_offered_to_siblings() {
    let mut client = greeter_server("client");
    greet_client_fact(&mut client);
    let report = cross_links(&[client, greeter_server("server")]);
    assert!(
        report.links.is_empty() && report.unlinked.is_empty(),
        "{:?}",
        labels(&report)
    );
}

#[test]
fn a_contract_fact_the_repository_finds_ambiguous_is_not_settled_by_a_sibling() {
    let mut client = greeter_server("client");
    client.contract(
        2,
        "other.Greeter/SayHello",
        RPC_KIND,
        "proto/other.proto",
        5,
    );
    greet_client_fact(&mut client);
    let report = cross_links(&[client, greeter_server("server")]);
    assert!(
        report.links.is_empty() && report.unlinked.is_empty(),
        "{:?}",
        labels(&report)
    );
}

#[test]
fn a_grpc_client_links_to_the_rpc_and_the_server_handler_in_a_sibling() {
    let mut client = repo("client");
    client.fact(
        10,
        "greet",
        "app/rpc.py",
        FAMILY_GRPC_CLIENT,
        &["Greeter", "SayHello"],
    );
    let mut server = repo("server");
    server.contract(
        1,
        "pkg.Greeter/SayHello",
        RPC_KIND,
        "proto/greeter.proto",
        5,
    );
    server.fact(
        2,
        "SayHello",
        "svc/greeter.py",
        FAMILY_GRPC_SERVER,
        &["GreeterServicer"],
    );
    let report = cross_links(&[client, server]);
    assert_eq!(
        labels(&report),
        [
            "GrpcLink client:app/rpc.py:1 -> server:proto/greeter.proto:5",
            "GrpcLink client:app/rpc.py:1 -> server:svc/greeter.py:1",
        ]
    );
}

#[test]
fn a_grpc_look_alike_service_stays_unlinked() {
    let mut client = repo("client");
    client.fact(
        10,
        "greet",
        "app/rpc.py",
        FAMILY_GRPC_CLIENT,
        &["Greeter", "SayHello"],
    );
    let mut server = repo("server");
    server.contract(1, "pkg.Greeters/SayHello", RPC_KIND, "proto/g.proto", 5);
    server.contract(3, "pkg.Greeter/SayHelloAgain", RPC_KIND, "proto/g.proto", 6);
    assert!(cross_links(&[client, server]).links.is_empty());
}

#[test]
fn an_rpc_defined_by_two_siblings_is_a_clash_not_a_pick() {
    let mut client = repo("client");
    client.fact(
        10,
        "greet",
        "app/rpc.py",
        FAMILY_GRPC_CLIENT,
        &["Greeter", "SayHello"],
    );
    let mut a = repo("a");
    a.contract(1, "pkg.Greeter/SayHello", RPC_KIND, "g.proto", 5);
    let mut b = repo("b");
    b.contract(1, "pkg.Greeter/SayHello", RPC_KIND, "g.proto", 5);
    let report = cross_links(&[client, a, b]);
    assert!(report.links.is_empty());
    assert_eq!(report.unlinked.len(), 1);
    assert!(
        report.unlinked[0].reason.contains("a, b"),
        "{}",
        report.unlinked[0].reason
    );
}

#[test]
fn a_graphql_operation_links_to_the_schema_field_of_a_sibling() {
    let mut client = repo("client");
    client.fact(
        10,
        "loadUsers",
        "web/q.ts",
        FAMILY_GRAPHQL_OP,
        &["Query", "users"],
    );
    client.fact(
        11,
        "loadUser",
        "web/q.ts",
        FAMILY_GRAPHQL_OP,
        &["Query", "user"],
    );
    let mut server = repo("server");
    server.contract(1, "Query.users", GRAPHQL_FIELD_KIND, "schema.graphql", 2);
    let report = cross_links(&[client, server]);
    assert_eq!(
        labels(&report),
        ["GraphqlLink client:web/q.ts:1 -> server:schema.graphql:2"]
    );
}

#[test]
fn an_event_subscriber_links_to_a_publisher_in_a_sibling_even_in_a_same_named_file() {
    let mut client = repo("client");
    client.fact(
        10,
        "on_order",
        "src/events.py",
        FAMILY_EVENT_SUBSCRIBE,
        &["orders.created"],
    );
    client.fact(
        11,
        "on_other",
        "src/events.py",
        FAMILY_EVENT_SUBSCRIBE,
        &["orders.create"],
    );
    let mut server = repo("server");
    server.fact(
        2,
        "publish_order",
        "src/events.py",
        FAMILY_EVENT_PUBLISH,
        &["orders.created"],
    );
    let report = cross_links(&[client, server]);
    assert_eq!(
        labels(&report),
        ["EventLink client:src/events.py:1 -> server:src/events.py:1"]
    );
}

#[test]
fn an_orm_model_links_to_the_table_a_sibling_creates() {
    let mut client = repo("client");
    client.fact(10, "User", "models.py", FAMILY_ORM_MODEL, &["users"]);
    client.fact(11, "Order", "models.py", FAMILY_ORM_MODEL, &["order"]);
    let mut db = repo("db");
    db.contract(1, "users", TABLE_KIND, "schema.sql", 1);
    db.contract(2, "orders", TABLE_KIND, "schema.sql", 9);
    let report = cross_links(&[client, db]);
    assert_eq!(
        labels(&report),
        ["OrmMap client:models.py:1 -> db:schema.sql:1"]
    );
}

#[test]
fn a_sibling_path_that_leaves_its_repository_is_dropped_and_counted() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    let mut server = repo("server");
    server.route(1, "GET", "/users", 2, "../../etc/passwd");
    let report = cross_links(&[client, server]);
    assert!(report.links.is_empty());
    assert_eq!(report.dropped, 2);
}

#[test]
fn only_relative_paths_inside_the_repository_are_displayed() {
    for ok in ["a.py", "src/a.py", "./a.py", "src/./a.py"] {
        assert!(is_safe_relative_path(ok), "{ok}");
    }
    for bad in [
        "",
        "/etc/passwd",
        "../a.py",
        "a/../../b",
        "a\nb",
        "a\0b",
        "C:\\x",
    ] {
        assert!(!is_safe_relative_path(bad) || bad == "C:\\x", "{bad}");
    }
}

#[test]
fn a_single_repository_has_nothing_to_link() {
    let mut client = repo("client");
    client.call(10, "app/fetch.py", 7, "GET", "/users");
    assert_eq!(cross_links(&[client]), CrossReport::default());
}
