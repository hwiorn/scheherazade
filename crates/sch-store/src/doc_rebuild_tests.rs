//! The one-time document-FTS rebuild run beside the opener: `Store::open_deferred`.

use super::Store;
use super::doc_rebuild::{
    DocIndexUnavailable, DocRebuild, DocRebuildState, RebuildOptions, RowHook, Throttle,
};
use super::doc_test_support::put_doc;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const MULTILINGUAL: &str = "# 世界\n东京是日本的首都。\n# 日本語\n日本の首都は東京です。\n# 한국\n서울은 대한민국의 수도입니다\n# ไทย\nกรุงเทพมหานครเป็นเมืองหลวงของประเทศไทย\n# Code\n调用getUserName获取用户\n";

/// An index as 0.6.0 left it: sections stored, FTS table declared with the old tokenizer.
fn old_index(db: &Path) -> i64 {
    let mut s = Store::open(db).unwrap();
    put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
    s.conn
        .execute_batch(
            "DROP TABLE fts_doc_sections;
             CREATE VIRTUAL TABLE fts_doc_sections USING fts5(content, tokenize='unicode61');
             INSERT INTO fts_doc_sections(rowid, content)
                 SELECT id, heading_path || char(10) || text FROM doc_sections;",
        )
        .unwrap();
    s.doc_section_count().unwrap()
}

fn headings(s: &Store, query: &str) -> Vec<String> {
    let mut h: Vec<String> = s
        .search_doc_sections(query, 10)
        .unwrap()
        .into_iter()
        .map(|x| x.heading_path)
        .collect();
    h.sort();
    h
}

fn is_unavailable(err: &anyhow::Error) -> bool {
    err.downcast_ref::<DocIndexUnavailable>().is_some()
}

fn settle(rebuild: &DocRebuild) {
    assert!(
        rebuild.wait_while_running(Duration::from_secs(30)),
        "the rebuild did not finish: {:?}",
        rebuild.state()
    );
}

/// A row hook that stops the rebuild at row `at` until the returned sender is used, and tells the
/// test (through the receiver) when it got there.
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

fn options_with(hook: RowHook) -> RebuildOptions {
    RebuildOptions {
        row_hook: Some(hook),
        ..RebuildOptions::default()
    }
}

#[test]
fn a_deferred_open_returns_while_the_rebuild_is_paused_and_serves_no_search_from_the_old_table() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let sections = old_index(&db);
    let (hook, release, reached) = barrier_at(2);

    let started = Instant::now();
    let store = Store::open_deferred(&db, options_with(hook)).unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the opener waited for the rebuild"
    );
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let rebuild = store
        .doc_rebuild()
        .expect("a deferred store has a handle")
        .clone();
    match rebuild.state() {
        DocRebuildState::Running { sections: n, .. } => assert_eq!(n as i64, sections),
        other => panic!("expected Running, got {other:?}"),
    }
    let err = store.search_doc_sections("首都", 10).unwrap_err();
    assert!(is_unavailable(&err), "{err:#}");
    assert_eq!(store.doc_section_count().unwrap(), sections);

    release.send(()).unwrap();
    settle(&rebuild);
    assert_eq!(rebuild.state(), DocRebuildState::Idle);
    assert_eq!(headings(&store, "首都"), ["世界", "日本語"]);
}

#[test]
fn the_progress_of_a_running_rebuild_counts_the_rows_refilled() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let (hook, release, reached) = barrier_at(3);
    let store = Store::open_deferred(&db, options_with(hook)).unwrap();
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    match rebuild.state() {
        DocRebuildState::Running { done, .. } => assert_eq!(done, 3),
        other => panic!("expected Running, got {other:?}"),
    }
    release.send(()).unwrap();
    settle(&rebuild);
}

#[test]
fn a_second_deferred_open_while_one_runs_attaches_and_starts_no_second_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let starts = Arc::new(AtomicUsize::new(0));
    let (barrier, release, reached) = barrier_at(1);
    let counted = {
        let starts = starts.clone();
        let hook: RowHook = Arc::new(move |done| {
            if done == 0 {
                starts.fetch_add(1, Ordering::SeqCst);
            }
            barrier(done)
        });
        hook
    };
    let first = Store::open_deferred(&db, options_with(counted)).unwrap();
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let second = Store::open_deferred(&db, RebuildOptions::default()).unwrap();
    assert!(matches!(
        second.doc_rebuild().unwrap().state(),
        DocRebuildState::Running { .. }
    ));
    release.send(()).unwrap();
    settle(first.doc_rebuild().unwrap());
    assert_eq!(starts.load(Ordering::SeqCst), 1);
    assert_eq!(headings(&second, "首都"), ["世界", "日本語"]);
}

#[test]
fn a_failed_rebuild_reports_why_keeps_the_old_table_and_the_next_open_rebuilds_again() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let sections = old_index(&db);
    let fail_at_3: RowHook = Arc::new(|done| {
        if done == 3 {
            Err("injected failure".to_string())
        } else {
            Ok(())
        }
    });
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(fail_at_3),
            retry_delays: Vec::new(),
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    settle(&rebuild);
    match rebuild.state() {
        DocRebuildState::Failed { reason } => {
            assert!(reason.contains("injected failure"), "{reason}")
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    // The old table is untouched: every old row is still there, no half-filled new one.
    let raw = rusqlite::Connection::open(&db).unwrap();
    let rows: i64 = raw
        .query_row("SELECT COUNT(*) FROM fts_doc_sections", [], |r| r.get(0))
        .unwrap();
    let declared: String = raw
        .query_row(
            "SELECT sql FROM sqlite_master WHERE name = 'fts_doc_sections'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(rows, sections);
    assert!(
        !declared.contains("categories"),
        "the old declaration stays: {declared}"
    );
    drop(raw);
    let err = store.search_doc_sections("首都", 10).unwrap_err();
    assert!(is_unavailable(&err), "{err:#}");

    let again = Store::open_deferred(&db, RebuildOptions::default()).unwrap();
    settle(again.doc_rebuild().unwrap());
    assert_eq!(headings(&again, "首都"), ["世界", "日本語"]);
}

#[test]
fn a_failed_rebuild_retries_after_the_backoff_and_stops_after_the_last_delay() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let attempts = Arc::new(Mutex::new(Vec::<Instant>::new()));
    let hook: RowHook = {
        let attempts = attempts.clone();
        Arc::new(move |done| {
            if done == 0 {
                attempts.lock().unwrap().push(Instant::now());
            }
            Err("always failing".to_string())
        })
    };
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: vec![Duration::from_millis(400), Duration::from_millis(400)],
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    let deadline = Instant::now() + Duration::from_secs(20);
    while attempts.lock().unwrap().len() < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(1200));
    let seen = attempts.lock().unwrap().clone();
    assert_eq!(
        seen.len(),
        3,
        "one attempt and one per delay, then it stops"
    );
    for pair in seen.windows(2) {
        assert!(
            pair[1].duration_since(pair[0]) >= Duration::from_millis(380),
            "a retry came before its backoff"
        );
    }
    assert!(matches!(rebuild.state(), DocRebuildState::Failed { .. }));
}

#[test]
fn a_deferred_open_returns_at_once_while_another_process_holds_the_rebuild_lock() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let sections = old_index(&db);
    let (locked_tx, locked_rx) = mpsc::channel::<()>();
    let first = {
        let db = db.clone();
        std::thread::spawn(move || {
            let hook = super::docs::rebuild_hook::set;
            hook(
                1,
                super::docs::rebuild_hook::Action::Sleep(Duration::from_secs(4)),
            );
            locked_tx.send(()).unwrap();
            Store::open(&db).map(|_| ())
        })
    };
    locked_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(1000));
    let started = Instant::now();
    let store = Store::open_deferred(&db, RebuildOptions::default()).unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(2500),
        "the opener queued behind the other rebuild: {:?}",
        started.elapsed()
    );
    assert!(matches!(
        store.doc_rebuild().unwrap().state(),
        DocRebuildState::Running { .. }
    ));
    first.join().unwrap().unwrap();
    settle(store.doc_rebuild().unwrap());
    assert_eq!(store.doc_section_count().unwrap(), sections);
    assert_eq!(headings(&store, "首都"), ["世界", "日本語"]);
}

#[test]
fn an_up_to_date_index_opens_deferred_without_a_rebuild_and_a_new_one_is_stamped_inline() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let ran = Arc::new(AtomicUsize::new(0));
    let hook: RowHook = {
        let ran = ran.clone();
        Arc::new(move |_| {
            ran.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    };
    let store = Store::open_deferred(&db, options_with(hook.clone())).unwrap();
    assert_eq!(store.doc_rebuild().unwrap().state(), DocRebuildState::Idle);
    drop(store);
    {
        let mut s = Store::open(&db).unwrap();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
    }
    let store = Store::open_deferred(&db, options_with(hook)).unwrap();
    assert_eq!(store.doc_rebuild().unwrap().state(), DocRebuildState::Idle);
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(headings(&store, "首都"), ["世界", "日本語"]);
}

#[test]
fn bookkeeping_writes_are_skipped_while_the_rebuild_holds_the_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let (hook, release, reached) = barrier_at(2);
    let store = Store::open_deferred(&db, options_with(hook)).unwrap();
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    let started = Instant::now();
    store.record_savings("s", "find_symbol", 100, 10).unwrap();
    store.mark_seen("s", 1, "r", 0, 1).unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "a bookkeeping write waited for the rebuild lock: {:?}",
        started.elapsed()
    );
    release.send(()).unwrap();
    settle(store.doc_rebuild().unwrap());
    let rows: i64 = store
        .conn
        .query_row("SELECT COUNT(*) FROM telemetry_savings", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0, "the skipped write left no row");
}

#[test]
fn a_store_with_no_rebuild_handle_still_answers_from_the_table_it_finds() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let ro = Store::open_readonly(&db).unwrap();
    assert!(ro.doc_index_unavailable().is_none());
    ro.search_doc_sections("首都", 10)
        .expect("the read-only path of the query command is not part of a rebuild");
}

#[test]
fn progress_lines_come_at_most_once_per_interval() {
    let t0 = Instant::now();
    let mut throttle = Throttle::new(Duration::from_secs(10), t0);
    assert!(!throttle.due(t0 + Duration::from_secs(3)));
    assert!(throttle.due(t0 + Duration::from_secs(11)));
    assert!(!throttle.due(t0 + Duration::from_secs(15)));
    assert!(throttle.due(t0 + Duration::from_secs(22)));
}

/// Why the rebuild is not a shadow table swapped in with RENAME: SQLite does rename an FTS5
/// table, but rows the sync writes into the live table while the shadow is being filled are
/// missing from the shadow, so the swap would silently drop them.
#[test]
fn an_fts5_table_renames_but_a_swap_loses_what_was_written_during_the_shadow_build() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE VIRTUAL TABLE live USING fts5(content, tokenize='unicode61');
         INSERT INTO live(rowid, content) VALUES (1, 'alpha');
         CREATE VIRTUAL TABLE shadow USING fts5(content, tokenize='unicode61');
         INSERT INTO shadow(rowid, content) SELECT rowid, content FROM live;
         INSERT INTO live(rowid, content) VALUES (2, 'written during the build');
         BEGIN IMMEDIATE;
         DROP TABLE live;
         ALTER TABLE shadow RENAME TO live;
         COMMIT;",
    )
    .unwrap();
    let rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM live", [], |r| r.get(0))
        .unwrap();
    let hits: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM live WHERE live MATCH 'alpha'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1, "the renamed table answers queries");
    assert_eq!(
        rows, 1,
        "row 2, written during the build, is gone after the swap"
    );
}

#[test]
fn a_finished_rebuild_announces_itself_once_and_the_report_says_done() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let sections = old_index(&db);
    let (hook, release, reached) = barrier_at(3);
    let store = Store::open_deferred(&db, options_with(hook)).unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    reached.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(
        rebuild.take_finished_line(),
        None,
        "nothing to announce while it runs"
    );
    let running = rebuild.report();
    assert_eq!(running.state, "running");
    assert_eq!((running.done as i64, running.total as i64), (3, sections));
    assert!(running.started_at.is_some() && running.error.is_none());
    release.send(()).unwrap();
    settle(&rebuild);
    let line = rebuild
        .take_finished_line()
        .expect("announced after the finish");
    assert!(
        line.starts_with("status: document index rebuilt (") && line.contains(" sections in "),
        "{line}"
    );
    assert_eq!(rebuild.take_finished_line(), None, "announced once");
    assert_eq!(rebuild.report().state, "done");
}

#[test]
fn a_failed_report_carries_the_reason_and_the_status_line_says_what_to_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let hook: RowHook = Arc::new(|_| Err("disk full".to_string()));
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: Vec::new(),
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    settle(store.doc_rebuild().unwrap());
    let report = store.doc_rebuild().unwrap().report();
    assert_eq!(report.state, "failed");
    assert!(report.error.unwrap().contains("disk full"));
    let why = store
        .doc_index_unavailable()
        .expect("unavailable after a failure");
    let line = why.status_line();
    assert!(
        line.starts_with("status: document index rebuild failed: ")
            && line.ends_with("; run scheherazade index"),
        "{line}"
    );
}

#[test]
fn an_inline_rebuild_reports_its_end_to_the_progress_sink() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    {
        let lines = lines.clone();
        super::doc_rebuild::set_progress_sink(
            Duration::ZERO,
            Arc::new(move |line| lines.lock().unwrap().push(line.to_string())),
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let sections = old_index(&db);
    drop(Store::open(&db).unwrap());
    let seen = lines.lock().unwrap().clone();
    let want = format!("status: document index rebuilt ({sections} sections in ");
    assert!(seen.iter().any(|l| l.starts_with(&want)), "{seen:?}");
}

#[test]
fn a_rebuild_waiting_to_retry_is_failed_to_readers_and_is_not_started_twice() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let attempts = Arc::new(AtomicUsize::new(0));
    let hook: RowHook = {
        let attempts = attempts.clone();
        Arc::new(move |done| {
            if done == 0 {
                attempts.fetch_add(1, Ordering::SeqCst);
            }
            Err("always failing".to_string())
        })
    };
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: vec![Duration::from_millis(1500)],
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !matches!(rebuild.state(), DocRebuildState::Failed { .. }) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    match rebuild.state() {
        DocRebuildState::Failed { reason } => {
            assert!(reason.contains("trying again in"), "{reason}")
        }
        other => panic!("expected Failed while waiting, got {other:?}"),
    }
    assert!(!store.rebuild_running(), "no lock is held while it waits");
    let again = Store::open_deferred(&db, RebuildOptions::default()).unwrap();
    assert!(!matches!(
        again.doc_rebuild().unwrap().state(),
        DocRebuildState::Idle
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while attempts.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        2,
        "one worker: the attempt and one retry"
    );
    match rebuild.state() {
        DocRebuildState::Failed { reason } => assert!(!reason.contains("trying again"), "{reason}"),
        other => panic!("expected the final Failed, got {other:?}"),
    }
}

#[test]
fn a_failure_is_forgotten_once_another_process_has_made_the_table_current() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let hook: RowHook = Arc::new(|_| Err("disk full".to_string()));
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: Vec::new(),
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    settle(&rebuild);
    assert!(
        store.doc_index_unavailable().is_some(),
        "failed while the table is old"
    );
    // `scheherazade index`, in another process, rebuilds it.
    drop(Store::open(&db).unwrap());
    assert!(store.doc_index_unavailable().is_none());
    assert_eq!(rebuild.state(), DocRebuildState::Idle);
    assert_eq!(headings(&store, "首都"), ["世界", "日本語"]);
}

fn poll_until(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_retry_that_waits_for_the_lock_says_so_and_does_not_show_the_attempt_before() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let attempts = Arc::new(AtomicUsize::new(0));
    let hook: RowHook = {
        let attempts = attempts.clone();
        Arc::new(move |done| {
            if done == 3 && attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return Err("first attempt fails at row 3".to_string());
            }
            Ok(())
        })
    };
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: vec![Duration::from_secs(3)],
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    poll_until("the first attempt to fail", || {
        matches!(rebuild.state(), DocRebuildState::Failed { .. })
    });
    // Another process takes the write lock before the retry starts.
    let other = rusqlite::Connection::open(&db).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    poll_until("the retry to start", || rebuild.is_running());
    let view = rebuild.progress().expect("running");
    assert_eq!(
        view.eta(),
        &super::doc_rebuild::Eta::Waiting,
        "{}",
        view.status_line()
    );
    assert_eq!(
        view.done_sections, 0,
        "not the 3 rows of the failed attempt"
    );
    assert_eq!(rebuild.report().done, 0);
    assert!(view.status_line().contains("waiting for another process"));
    other.execute_batch("ROLLBACK").unwrap();
    settle(&rebuild);
    assert_eq!(rebuild.report().state, "done");
}

#[test]
fn a_failure_reason_is_one_clean_line_of_at_most_300_characters() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let reason = format!("bad\nsecond line \u{1b}[31mred\u{7} {}", "x".repeat(1000));
    let hook: RowHook = Arc::new(move |_| Err(reason.clone()));
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: Vec::new(),
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    settle(store.doc_rebuild().unwrap());
    let report = store.doc_rebuild().unwrap().report();
    let error = report.error.expect("a failure reason");
    assert!(
        error.chars().count() <= 300,
        "{} chars",
        error.chars().count()
    );
    assert!(error.starts_with("bad second line"), "{error}");
    let line = store.doc_index_unavailable().unwrap().status_line();
    assert_eq!(line.lines().count(), 1, "{line:?}");
    assert!(!line.chars().any(char::is_control), "{line:?}");
    assert!(line.ends_with("; run scheherazade index"), "{line}");
}

#[test]
fn a_final_failure_stays_reported_while_the_trust_rules_still_call_the_table_stale() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    {
        let mut s = Store::open(&db).unwrap();
        put_doc(&mut s, "docs/multi.md", MULTILINGUAL);
        // The current format, but rows last known good only under policy 12, while the recorded
        // policy is 11: not trusted, so the table is stale although its format is current.
        s.set_meta(
            "doc_fts_format",
            &format!("{}:12:compact", super::docs::doc_fts_format()),
        )
        .unwrap();
        s.set_meta("extraction_policy_version", "11:compact")
            .unwrap();
    }
    let hook: RowHook = Arc::new(|_| Err("injected".to_string()));
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: Vec::new(),
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    settle(store.doc_rebuild().unwrap());
    assert!(
        matches!(
            store.doc_index_unavailable(),
            Some(DocIndexUnavailable::Failed(_))
        ),
        "the failure must not be forgotten while the table is still stale"
    );
    assert!(matches!(
        store.doc_rebuild().unwrap().state(),
        DocRebuildState::Failed { .. }
    ));
}

#[test]
fn a_process_that_finds_the_work_done_by_another_announces_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    old_index(&db);
    let (locked_tx, locked_rx) = mpsc::channel::<()>();
    let first = {
        let db = db.clone();
        std::thread::spawn(move || {
            super::docs::rebuild_hook::set(
                1,
                super::docs::rebuild_hook::Action::Sleep(Duration::from_secs(3)),
            );
            locked_tx.send(()).unwrap();
            Store::open(&db).map(|_| ())
        })
    };
    locked_rx.recv().unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let store = Store::open_deferred(&db, RebuildOptions::default()).unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    assert!(rebuild.is_running());
    first.join().unwrap().unwrap();
    settle(&rebuild);
    assert_eq!(
        rebuild.take_finished_line(),
        None,
        "this process did not rebuild anything"
    );
    assert_eq!(rebuild.report().state, "idle");
    assert_eq!(headings(&store, "首都"), ["世界", "日本語"]);
}

#[test]
fn a_panic_on_the_rebuild_thread_fails_the_rebuild_and_poisons_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("idx.db");
    let sections = old_index(&db);
    let attempts = Arc::new(AtomicUsize::new(0));
    let hook: RowHook = {
        let attempts = attempts.clone();
        Arc::new(move |done| {
            if done == 2 {
                attempts.fetch_add(1, Ordering::SeqCst);
                panic!("injected panic on the rebuild thread");
            }
            Ok(())
        })
    };
    let store = Store::open_deferred(
        &db,
        RebuildOptions {
            row_hook: Some(hook),
            retry_delays: vec![Duration::from_millis(50); 5],
            ..RebuildOptions::default()
        },
    )
    .unwrap();
    let rebuild = store.doc_rebuild().unwrap().clone();
    settle(&rebuild);
    std::thread::sleep(Duration::from_millis(400));
    match rebuild.state() {
        DocRebuildState::Failed { reason } => assert!(reason.contains("panicked"), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "a panic is not retried in a loop"
    );
    // Nothing a reader touches is poisoned.
    assert_eq!(rebuild.report().state, "failed");
    assert!(rebuild.progress().is_none());
    assert_eq!(rebuild.take_finished_line(), None);
    assert!(store.doc_index_unavailable().is_some());
    assert_eq!(store.doc_section_count().unwrap(), sections);
    assert_eq!(
        store.doc_fts_row_count().unwrap(),
        sections,
        "the old table is whole"
    );
    // And the next open can start over.
    let again = Store::open_deferred(&db, RebuildOptions::default()).unwrap();
    settle(again.doc_rebuild().unwrap());
    assert_eq!(headings(&again, "首都"), ["世界", "日本語"]);
}
