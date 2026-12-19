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
