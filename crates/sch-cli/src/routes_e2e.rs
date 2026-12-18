//! End-to-end: index a mixed-framework project and read routes back through the store and graph.

use crate::indexer::{sync_index_force, sync_paths};
use sch_core::Config;
use sch_graph::GraphEngine;
use sch_store::{RouteStatus, Store};
use std::fs;

fn write(root: &std::path::Path, rel: &str, body: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

#[test]
fn routes_are_indexed_resolved_prefixed_and_reachable_from_handlers_and_urls() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "config/routes.rb",
        "Rails.application.routes.draw do\n  resources :posts, only: [:show]\n  get '/health', to: 'ops#ping'\nend\n",
    );
    write(
        root,
        "app/controllers/posts_controller.rb",
        "class PostsController\n  def show\n  end\nend\n",
    );
    write(
        root,
        "src/app.js",
        "import usersRouter from './routes/users';\nconst app = express();\napp.use('/api', usersRouter);\n",
    );
    write(
        root,
        "src/routes/users.js",
        "const router = express.Router();\nfunction listUsers(req, res) {}\nrouter.get('/users', listUsers);\nrouter.post('/users', (req, res) => { audit(req); });\nfunction audit(r) {}\n",
    );
    write(
        root,
        "api.py",
        "from fastapi import APIRouter\nrouter = APIRouter(prefix='/v1')\n\n@router.get('/items/{item_id}')\ndef read_item(item_id):\n    pass\n",
    );

    let cfg = Config::for_project(root);
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();

    let counts = store.route_counts().unwrap();
    assert_eq!(counts.total, 5, "show, health, GET+POST users, read_item");
    assert_eq!(
        counts.resolved, 3,
        "show, GET users, read_item; health has no controller, POST is inline"
    );

    let show = store.get_symbols_by_exact_name("show", 5).unwrap()[0].clone();
    let routes = store.routes_for_handler(show.id).unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(
        (routes[0].method.as_str(), routes[0].path.as_str()),
        ("GET", "/posts/:id")
    );
    assert_eq!(routes[0].file_path, "config/routes.rb");

    let health = store.routes_matching_path("/health", 5).unwrap();
    assert_eq!(health[0].status, RouteStatus::Unresolved);
    assert!(
        health[0]
            .reason
            .as_deref()
            .unwrap()
            .contains("OpsController")
    );

    let list = store.get_symbols_by_exact_name("listUsers", 5).unwrap()[0].clone();
    let users = store.routes_for_handler(list.id).unwrap();
    assert_eq!(users[0].path, "/api/users", "mounted under /api by app.js");

    let hit = store.routes_for_url(Some("GET"), "/api/users", 5).unwrap();
    assert_eq!(hit[0].handler_name.as_deref(), Some("listUsers"));
    let item = store.routes_for_url(None, "/v1/items/42", 5).unwrap();
    assert_eq!(item[0].handler_name.as_deref(), Some("read_item"));

    let eng = GraphEngine::from_store(&store).unwrap();
    let names: Vec<String> = eng
        .callers(list.id, 1)
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert!(names.contains(&"GET /users".to_string()), "{names:?}");
    assert_eq!(eng.routes_to(show.id).len(), 1);

    let inline = store.routes_matching_path("post /api/users", 5).unwrap();
    assert_eq!(inline.len(), 1, "POST /users is /api/users after the mount");
    let audit = store.get_symbols_by_exact_name("audit", 5).unwrap()[0].clone();
    let audit_callers: Vec<String> = eng
        .callers(audit.id, 1)
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert!(
        audit_callers.contains(&"POST /users".to_string()),
        "inline handler body calls attach to the route: {audit_callers:?}"
    );
}

#[test]
fn a_scoped_sync_keeps_route_bindings_and_route_to_handler_edges() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "src/app.js",
        "import usersRouter from './routes/users';\nconst app = express();\napp.use('/api', usersRouter);\n",
    );
    write(
        root,
        "src/routes/users.js",
        "const router = express.Router();\nfunction listUsers(req, res) {}\nrouter.get('/users', listUsers);\n",
    );
    let cfg = Config::for_project(root);
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    let before = store.route_counts().unwrap();
    assert_eq!((before.total, before.resolved), (1, 1));

    write(
        root,
        "src/routes/users.js",
        "const router = express.Router();\nfunction listUsers(req, res) { helper(); }\nfunction helper() {}\nrouter.get('/users', listUsers);\n",
    );
    sync_paths(&cfg, &mut store, &["src/routes/users.js".to_string()]).unwrap();

    let after = store.route_counts().unwrap();
    assert_eq!(
        (after.total, after.resolved),
        (1, 1),
        "the binding survives a scoped sync"
    );
    let list = store.get_symbols_by_exact_name("listUsers", 5).unwrap()[0].clone();
    let routes = store.routes_for_handler(list.id).unwrap();
    assert_eq!(
        routes[0].path, "/api/users",
        "the mount prefix is still applied"
    );
    let eng = GraphEngine::from_store(&store).unwrap();
    let names: Vec<String> = eng
        .callers(list.id, 1)
        .into_iter()
        .map(|n| n.name)
        .collect();
    assert!(names.contains(&"GET /users".to_string()), "{names:?}");
}
