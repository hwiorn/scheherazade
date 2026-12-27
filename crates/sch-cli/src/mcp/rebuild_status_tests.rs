//! The MCP server while the one-time rebuild of the document index runs: it answers at once, says
//! in a `status:` line what is unavailable and how far the rebuild is, and serves the code tools.

use super::McpServer;
use crate::indexer::sync_index_force;
use sch_core::{Config, ToolProfile};
use sch_store::{RebuildOptions, RowHook, Store};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const GUIDE: &str = "# 首都\n东京是日本的首都。\n\n# Zebra\nquuxzebra is a long note about zebras, which keeps the one fallback row of the explore budget tests wide enough to matter, so that a notice line has to be fitted beside it.\n\n# Third\nplain closing section\n";

/// A project with a code file and a document, indexed, and then left as 0.6.0 left an index:
/// the document FTS table declared with the old tokenizer. Returns its config.
fn seeded(root: &Path) -> Config {
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
    std::fs::write(root.join("guide.md"), GUIDE).unwrap();
    let mut cfg = Config::for_project(root);
    cfg.mason_root = root.join("mason");
    cfg.tool_profile = ToolProfile::Full;
    cfg.emacs_enabled = true;
    let mut store = Store::open(&cfg.db_path).unwrap();
    sync_index_force(&cfg, &mut store).unwrap();
    store
        .connection()
        .execute_batch(
            "DROP TABLE fts_doc_sections;
             CREATE VIRTUAL TABLE fts_doc_sections USING fts5(content, tokenize='unicode61');
             INSERT INTO fts_doc_sections(rowid, content)
                 SELECT id, heading_path || char(10) || text FROM doc_sections;",
        )
        .unwrap();
    // A sync that has just run would be skipped for the next 5 s: the tests want to see it run.
    store.set_meta("graph_dirty", "1").unwrap();
    cfg
}

/// Stops the rebuild at row `at` until `release` is sent; `reached` fires when it gets there.
fn barrier_at(at: usize) -> (RowHook, mpsc::Sender<()>, mpsc::Receiver<()>) {
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let reached_tx = Mutex::new(reached_tx);
    let hook: RowHook = Arc::new(move |done| {
        if done == at {
            let _ = reached_tx.lock().unwrap().send(());
            let _ = release_rx.lock().unwrap().recv();
        }
        Ok(())
    });
    (hook, release_tx, reached_rx)
}

struct Paused {
    _dir: tempfile::TempDir,
    cfg: Config,
    srv: Arc<McpServer>,
    release: mpsc::Sender<()>,
}

impl Paused {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cfg = seeded(dir.path());
        let (hook, release, reached) = barrier_at(1);
        let srv = McpServer::open_with(
            cfg.clone(),
            true,
            RebuildOptions {
                row_hook: Some(hook),
                ..RebuildOptions::default()
            },
        )
        .await
        .unwrap();
        reached.recv_timeout(Duration::from_secs(10)).unwrap();
        Self {
            _dir: dir,
            cfg,
            srv,
            release,
        }
    }

    /// Lets the rebuild finish and waits for it.
    fn finish(&self) {
        self.release.send(()).unwrap();
        let rebuild = self.srv.rebuild.as_ref().unwrap();
        assert!(rebuild.wait_while_running(Duration::from_secs(30)));
    }
}

async fn rpc(srv: &McpServer, method: &str, params: Value) -> Value {
    srv.handle_jsonrpc(json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}))
        .await
        .unwrap()
}

async fn call(srv: &McpServer, name: &str, args: Value) -> String {
    let resp = rpc(srv, "tools/call", json!({"name": name, "arguments": args})).await;
    resp["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

const RUNNING_PREFIX: &str = "status: rebuilding the document index (one time after an upgrade): ";

#[tokio::test]
async fn initialize_and_tools_list_answer_while_the_rebuild_is_paused() {
    let paused = Paused::new().await;
    let started = Instant::now();
    let init = rpc(&paused.srv, "initialize", json!({})).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "scheherazade");
    let list = rpc(&paused.srv, "tools/list", json!({})).await;
    assert!(list["result"]["tools"].as_array().unwrap().len() > 3);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "{:?}",
        started.elapsed()
    );
    paused.finish();
}

#[tokio::test]
async fn a_document_search_while_it_runs_says_so_and_shows_no_results() {
    let paused = Paused::new().await;
    let text = call(&paused.srv, "search_documents", json!({"query": "zebra"})).await;
    assert!(text.starts_with(RUNNING_PREFIX), "{text}");
    assert!(text.contains("1 of 3 sections"), "{text}");
    assert!(
        text.contains(
            "document search is unavailable until it finishes; code tools are unaffected"
        ),
        "{text}"
    );
    assert!(text.contains("no document results"), "{text}");
    assert!(
        !text.contains("guide.md"),
        "no hit may be shown from the old table: {text}"
    );
    paused.finish();
}

#[tokio::test]
async fn explore_with_no_symbol_match_says_the_documents_were_not_searched() {
    let paused = Paused::new().await;
    let text = call(&paused.srv, "explore", json!({"query": "quuxzebra"})).await;
    assert!(text.starts_with(RUNNING_PREFIX), "{text}");
    assert!(text.contains("no symbols match"), "{text}");
    assert!(!text.contains("docs fallback"), "{text}");
    paused.finish();
}

#[tokio::test]
async fn a_code_tool_answers_normally_while_the_rebuild_runs() {
    let paused = Paused::new().await;
    let text = call(&paused.srv, "find_symbol", json!({"query": "alpha"})).await;
    assert!(text.contains("alpha"), "{text}");
    assert!(
        !text.contains("document search"),
        "a code answer carries no document status: {text}"
    );
    paused.finish();
}

#[tokio::test]
async fn a_sync_request_while_it_runs_does_not_wait_for_the_lock_and_catches_up_after() {
    let paused = Paused::new().await;
    std::fs::write(
        paused.cfg.project_root.join("src/lib.rs"),
        "pub fn alpha() -> i32 { 1 }\npub fn gamma() -> i32 { 3 }\n",
    )
    .unwrap();
    let started = Instant::now();
    let during = call(&paused.srv, "find_symbol", json!({"query": "gamma"})).await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert!(
        during.contains("<document index rebuilding>"),
        "the answer says the edit is not indexed yet: {during}"
    );
    assert!(!during.contains("gamma #"), "{during}");
    paused.finish();
    let after = call(&paused.srv, "find_symbol", json!({"query": "gamma"})).await;
    assert!(
        after.contains("gamma"),
        "the first request after it syncs: {after}"
    );
    assert!(!after.contains("<document index rebuilding>"), "{after}");
}

#[tokio::test]
async fn index_status_reports_the_rebuild_for_a_client_that_polls() {
    let paused = Paused::new().await;
    let text = call(&paused.srv, "index_status", json!({})).await;
    let status: Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"));
    let rebuild = &status["rebuild"];
    assert_eq!(rebuild["state"], "running", "{text}");
    assert_eq!(rebuild["done"], 1, "{text}");
    assert_eq!(rebuild["total"], 3, "{text}");
    assert!(
        rebuild["started_at"].as_u64().unwrap() > 1_600_000_000,
        "{text}"
    );
    assert!(
        rebuild["eta_seconds"].is_null() && rebuild["error"].is_null(),
        "{text}"
    );
    paused.finish();
    let after: Value =
        serde_json::from_str(&call(&paused.srv, "index_status", json!({})).await).unwrap();
    assert_eq!(after["rebuild"]["state"], "done");
}

#[tokio::test]
async fn when_it_finishes_the_status_goes_away_and_a_one_line_notice_comes_once() {
    let paused = Paused::new().await;
    paused.finish();
    let first = call(&paused.srv, "search_documents", json!({"query": "首都"})).await;
    let mut lines = first.lines();
    let notice = lines.next().unwrap();
    assert!(
        notice.starts_with("status: document index rebuilt (3 sections in "),
        "{first}"
    );
    assert!(
        first.contains("guide.md"),
        "results of the new format: {first}"
    );
    assert!(!first.contains("rebuilding the document index"), "{first}");
    let second = call(&paused.srv, "search_documents", json!({"query": "首都"})).await;
    assert!(!second.contains("status:"), "announced once: {second}");
    assert!(second.contains("guide.md"), "{second}");
}

#[tokio::test]
async fn a_failed_rebuild_is_reported_with_what_to_run_and_the_old_table_stays() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = seeded(dir.path());
    let hook: RowHook = Arc::new(|done| {
        if done == 1 {
            Err("disk full".to_string())
        } else {
            Ok(())
        }
    });
    let srv = McpServer::open_with(
        cfg.clone(),
        true,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: Vec::new(),
            ..RebuildOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        srv.rebuild
            .as_ref()
            .unwrap()
            .wait_while_running(Duration::from_secs(30))
    );
    let text = call(&srv, "search_documents", json!({"query": "zebra"})).await;
    assert!(
        text.starts_with("status: document index rebuild failed: ")
            && text.contains("disk full")
            && text.contains("; run scheherazade index\n"),
        "{text}"
    );
    let raw = Store::open_readonly(&cfg.db_path).unwrap();
    let declared: String = raw
        .connection()
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'fts_doc_sections'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!declared.contains("categories"), "{declared}");
    let code = call(&srv, "find_symbol", json!({"query": "alpha"})).await;
    assert!(code.contains("alpha"), "{code}");
}

#[tokio::test]
async fn an_ediff_review_is_refused_while_the_rebuild_holds_the_lock_and_leaves_no_file() {
    let paused = Paused::new().await;
    let before = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("sch-ediff-"))
        })
        .count();
    let text = call(
        &paused.srv,
        "emacs",
        json!({"op": "ediff_review", "file_path": "src/lib.rs", "proposed_content": "pub fn alpha() {}\n"}),
    )
    .await;
    assert!(
        text.starts_with("error: the index is being rebuilt"),
        "{text}"
    );
    let after = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .is_ok_and(|e| e.file_name().to_string_lossy().starts_with("sch-ediff-"))
        })
        .count();
    assert!(
        after <= before,
        "a refused review left a proposal file behind"
    );
    paused.finish();
}

fn indexed(db: &Path, name: &str) -> bool {
    let reader = Store::open_readonly(db).unwrap();
    !reader
        .get_symbols_by_exact_name(name, 5)
        .unwrap()
        .is_empty()
}

/// An attempt that fails once, then holds at row 1 of the second attempt: the rebuild is Running
/// again after having been Failed, which is when the watcher is already past its first wait.
fn failing_then_paused() -> (
    RebuildOptions,
    mpsc::Sender<()>,
    mpsc::Receiver<()>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let attempts = Arc::new(AtomicUsize::new(0));
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let (reached_tx, reached_rx) = mpsc::channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let reached_tx = Mutex::new(reached_tx);
    let counted = attempts.clone();
    let hook: RowHook = Arc::new(move |done| {
        if done != 1 {
            return Ok(());
        }
        if counted.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err("injected first failure".to_string());
        }
        let _ = reached_tx.lock().unwrap().send(());
        let _ = release_rx.lock().unwrap().recv();
        Ok(())
    });
    (
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: vec![Duration::from_secs(4)],
            ..RebuildOptions::default()
        },
        release_tx,
        reached_rx,
        attempts,
    )
}

#[test]
fn an_edit_saved_while_a_retry_of_the_rebuild_runs_is_indexed_after_it_not_lost() {
    let _turn = crate::watcher::WATCHER_TESTS
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let cfg = seeded(dir.path());
    let root = cfg.project_root.clone();
    let (options, release, reached, _attempts) = failing_then_paused();
    let store = Store::open_deferred(&cfg.db_path, options).unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    // The first attempt fails; the state is Failed for the back-off. The watcher, started now,
    // is free to run its catch-up and enter its main loop before the retry begins.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !matches!(rebuild.state(), sch_store::DocRebuildState::Failed { .. }) {
        assert!(Instant::now() < deadline, "the first attempt never failed");
        std::thread::sleep(Duration::from_millis(5));
    }
    let watcher = crate::watcher::spawn(
        &cfg,
        crate::watcher::WatchOptions {
            debounce: Duration::from_millis(100),
        },
    )
    .expect("watcher starts");
    // The retry is now Running and holds the lock at its row 1.
    reached.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(rebuild.state() != sch_store::DocRebuildState::Idle);
    let mut round = 0;
    let deadline = Instant::now() + Duration::from_secs(20);
    while crate::watcher::pending_edits(&root).1 == 0 {
        assert!(Instant::now() < deadline, "the watcher never saw the edit");
        round += 1;
        std::fs::write(
            root.join("src/lib.rs"),
            format!("pub fn alpha() -> i32 {{ 1 }}\npub fn gamma() -> i32 {{ 3 }}\n// {round}\n"),
        )
        .unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
    // Long past the debounce: a flush that was going to be attempted has been attempted.
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        crate::watcher::pending_edits(&root).1 > 0,
        "the edit must stay pending while the rebuild holds the lock"
    );
    assert!(!indexed(&cfg.db_path, "gamma"));
    release.send(()).unwrap();
    assert!(rebuild.wait_while_running(Duration::from_secs(30)));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !indexed(&cfg.db_path, "gamma") {
        assert!(Instant::now() < deadline, "the edit was lost");
        std::thread::sleep(Duration::from_millis(50));
    }
    drop(watcher);
}

#[tokio::test]
async fn explore_holds_its_hard_budget_with_the_rebuild_status_in_the_answer() {
    let paused = Paused::new().await;
    for budget in [300usize, 301, 320, 360, 420, 500, 700] {
        let out = call(
            &paused.srv,
            "explore",
            json!({"query": "quuxzebra", "budget_chars": budget}),
        )
        .await;
        assert!(
            out.len() <= budget,
            "budget {budget}: {} chars: {out}",
            out.len()
        );
        assert!(out.starts_with("status: "), "{out}");
        assert!(out.contains("no symbols match"), "{out}");
    }
    paused.finish();
}

#[tokio::test]
async fn explore_holds_its_hard_budget_when_the_finished_notice_and_the_fallback_share_it() {
    let mut with_fallback = 0;
    for budget in (300..=460usize).step_by(8) {
        let paused = Paused::new().await;
        paused.finish();
        let out = call(
            &paused.srv,
            "explore",
            json!({"query": "quuxzebra", "budget_chars": budget}),
        )
        .await;
        assert!(
            out.len() <= budget,
            "budget {budget}: {} chars: {out}",
            out.len()
        );
        assert!(out.starts_with("status: document index rebuilt ("), "{out}");
        with_fallback += usize::from(out.contains("docs fallback"));
        let again = call(
            &paused.srv,
            "explore",
            json!({"query": "quuxzebra", "budget_chars": budget}),
        )
        .await;
        assert!(!again.contains("status:"), "announced once: {again}");
    }
    assert!(with_fallback > 0, "some budget has room for both");
}

#[tokio::test]
async fn reading_one_section_works_during_the_rebuild_and_expand_carries_the_status() {
    let paused = Paused::new().await;
    let section = call(&paused.srv, "search_documents", json!({"section": "Zebra"})).await;
    assert!(section.contains("quuxzebra"), "{section}");
    assert!(!section.contains("status:"), "{section}");
    let expanded = call(
        &paused.srv,
        "search_documents",
        json!({"query": "zebra", "expand": 2}),
    )
    .await;
    assert!(expanded.starts_with(RUNNING_PREFIX), "{expanded}");
    assert!(expanded.contains("no document results"), "{expanded}");
    paused.finish();
}

#[tokio::test]
async fn a_panic_on_the_rebuild_thread_leaves_the_tools_answering_and_reports_the_failure() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = seeded(dir.path());
    let hook: RowHook = Arc::new(|done| {
        if done == 1 {
            panic!("injected panic on the rebuild thread");
        }
        Ok(())
    });
    let srv = McpServer::open_with(
        cfg.clone(),
        true,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: vec![Duration::from_millis(50); 3],
            ..RebuildOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        srv.rebuild
            .as_ref()
            .unwrap()
            .wait_while_running(Duration::from_secs(30))
    );
    let docs = call(&srv, "search_documents", json!({"query": "zebra"})).await;
    assert!(
        docs.starts_with("status: document index rebuild failed: ")
            && docs.contains("panicked")
            && docs.contains("; run scheherazade index\n"),
        "{docs}"
    );
    let code = call(&srv, "find_symbol", json!({"query": "alpha"})).await;
    assert!(code.contains("alpha"), "{code}");
    let status: Value = serde_json::from_str(&call(&srv, "index_status", json!({})).await).unwrap();
    assert_eq!(status["rebuild"]["state"], "failed");
    assert!(
        status["rebuild"]["error"]
            .as_str()
            .unwrap()
            .contains("panicked")
    );
}
