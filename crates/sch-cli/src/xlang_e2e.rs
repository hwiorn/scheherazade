//! End-to-end: index a project whose clients and servers are in different languages and check
//! each outbound call lands on the handler that serves it.

use crate::indexer::sync_index_force;
use sch_core::{Config, EdgeKind};
use sch_graph::GraphEngine;
use sch_graph::xlang::{LinkStatus, http_callers_of_route, http_links, routes_called_by};
use sch_store::Store;
use std::fs;

fn write(root: &std::path::Path, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn indexed(files: &[(&str, &str)]) -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    for (rel, body) in files {
        write(dir.path(), rel, body);
    }
    let cfg = Config::for_project(dir.path());
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    (dir, store)
}

fn sym_id(store: &Store, name: &str) -> i64 {
    let hits = store.get_symbols_by_exact_name(name, 5).unwrap();
    assert_eq!(hits.len(), 1, "{name} must be unique in the fixture");
    hits[0].id
}

/// Names of the handlers the call made by `caller` resolves to.
fn handlers_of(store: &Store, caller: &str) -> Vec<String> {
    let links = routes_called_by(store, sym_id(store, caller)).unwrap();
    assert_eq!(links.len(), 1, "{caller} makes exactly one request");
    assert_eq!(links[0].status, LinkStatus::Resolved, "{:?}", links[0]);
    links[0]
        .routes
        .iter()
        .filter_map(|r| r.handler_name.clone())
        .collect()
}

const SERVERS: &[(&str, &str)] = &[
    (
        "server/app.js",
        "const router = require('./users');\nconst app = express();\napp.use('/api', router);\n",
    ),
    (
        "server/users.js",
        "const router = express.Router();\nfunction getUser(req, res) {}\nrouter.get('/users/:id', getUser);\n",
    ),
    (
        "server/orders.py",
        "from fastapi import APIRouter\nrouter = APIRouter(prefix='/api')\n\n@router.get('/orders/{order_id}')\ndef read_order(order_id):\n    pass\n",
    ),
    (
        "server/main.rs",
        "use axum::{routing::get, Router};\nasync fn ping() {}\nfn app() -> Router { Router::new().route(\"/api/ping\", get(ping)) }\n",
    ),
    (
        "config/routes.rb",
        "Rails.application.routes.draw do\n  namespace :api do\n    resources :widgets, only: [:show]\n  end\nend\n",
    ),
    (
        "app/controllers/api/widgets_controller.rb",
        "module Api\n  class WidgetsController\n    def show\n    end\n  end\nend\n",
    ),
];

const CLIENTS: &[(&str, &str)] = &[
    (
        "web/client.ts",
        "export function loadUser(id: number) { return fetch('/api/users/' + id); }\n\
         export function loadOrder(id: number) { return axios.get(`/api/orders/${id}`); }\n\
         export function pingServer() { return fetch('/api/ping'); }\n\
         export function loadWidget(id: number) { return fetch(`/api/widgets/${id}`); }\n\
         export function callThirdParty() { return fetch('https://example.com/ext/status'); }\n",
    ),
    (
        "tools/sync.py",
        "import requests\ndef pull_user(i):\n    return requests.get(f'/api/users/{i}')\n",
    ),
];

#[test]
fn each_client_call_resolves_to_the_handler_in_the_other_language() {
    let files: Vec<(&str, &str)> = SERVERS.iter().chain(CLIENTS).copied().collect();
    let (_dir, store) = indexed(&files);

    assert_eq!(
        handlers_of(&store, "loadUser"),
        ["getUser"],
        "TS -> Express (mounted /api)"
    );
    assert_eq!(
        handlers_of(&store, "loadOrder"),
        ["read_order"],
        "TS -> FastAPI"
    );
    assert_eq!(handlers_of(&store, "pingServer"), ["ping"], "TS -> axum");
    assert_eq!(
        handlers_of(&store, "loadWidget"),
        ["show"],
        "TS -> Rails (namespace api)"
    );
    assert_eq!(
        handlers_of(&store, "pull_user"),
        ["getUser"],
        "Python -> Express"
    );

    let third = routes_called_by(&store, sym_id(&store, "callThirdParty")).unwrap();
    assert_eq!(third[0].status, LinkStatus::Unresolved);
    assert!(
        third[0].routes.is_empty(),
        "an external call gets no invented target"
    );
    assert_eq!(third[0].call.path, "https://example.com/ext/status");
}

#[test]
fn route_side_and_graph_side_apis_see_the_callers() {
    let files: Vec<(&str, &str)> = SERVERS.iter().chain(CLIENTS).copied().collect();
    let (_dir, store) = indexed(&files);

    let get_user = sym_id(&store, "getUser");
    let route = store.routes_for_handler(get_user).unwrap().remove(0);
    let mut callers: Vec<String> = http_callers_of_route(&store, route.symbol_id)
        .unwrap()
        .into_iter()
        .map(|l| l.call.src_name)
        .collect();
    callers.sort();
    assert_eq!(callers, ["loadUser", "pull_user"]);

    let eng = GraphEngine::from_parts(store.all_symbols().unwrap(), store.all_edges().unwrap());
    let names: Vec<String> = eng
        .callers(get_user, 1)
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert!(names.contains(&"loadUser".to_string()), "{names:?}");
    assert!(names.contains(&"pull_user".to_string()), "{names:?}");
    let kinds: Vec<EdgeKind> = store
        .all_edges()
        .unwrap()
        .into_iter()
        .filter(|e| e.dst_id == get_user)
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&EdgeKind::HttpCall));
}

#[test]
fn two_handlers_for_one_url_are_ambiguous_with_both_candidates() {
    let (_dir, store) = indexed(&[
        (
            "a.py",
            "from fastapi import APIRouter\nrouter = APIRouter()\n\n@router.get('/api/things/{tid}')\ndef thing_a(tid):\n    pass\n",
        ),
        (
            "b.py",
            "from fastapi import APIRouter\nrouter = APIRouter()\n\n@router.get('/api/things/{tid}')\ndef thing_b(tid):\n    pass\n",
        ),
        (
            "c.ts",
            "export function loadThing(i: number) { return fetch(`/api/things/${i}`); }\n",
        ),
    ]);
    let link = routes_called_by(&store, sym_id(&store, "loadThing"))
        .unwrap()
        .remove(0);
    assert_eq!(link.status, LinkStatus::Ambiguous);
    let mut cands: Vec<_> = link
        .routes
        .iter()
        .filter_map(|r| r.handler_name.clone())
        .collect();
    cands.sort();
    assert_eq!(cands, ["thing_a", "thing_b"]);
}

#[test]
fn a_changed_url_relinks_after_an_incremental_sync() {
    let (dir, mut store) = indexed(&[
        (
            "s.py",
            "from fastapi import APIRouter\nrouter = APIRouter()\n\n@router.get('/api/a')\ndef serve_a():\n    pass\n\n@router.get('/api/b')\ndef serve_b():\n    pass\n",
        ),
        ("c.ts", "export function go() { return fetch('/api/a'); }\n"),
    ]);
    assert_eq!(handlers_of(&store, "go"), ["serve_a"]);
    write(
        dir.path(),
        "c.ts",
        "export function go() { return fetch('/api/b'); }\n",
    );
    let cfg = Config::for_project(dir.path());
    crate::indexer::sync_paths(&cfg, &mut store, &["c.ts".to_string()]).unwrap();
    assert_eq!(handlers_of(&store, "go"), ["serve_b"]);
    assert_eq!(http_links(&store).unwrap().len(), 1);
}
