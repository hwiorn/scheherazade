//! `scheherazade mcp` through the real binary while the one-time rebuild of the document index
//! runs: it answers at once, reports the rebuild in a `status:` line, and a kill in the middle of
//! the rebuild leaves the old index whole for the next start.

use sch_store::Store;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_scheherazade");

struct Server {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    next_id: u64,
}

impl Server {
    fn start(root: &Path) -> Self {
        Self::start_with(root, true)
    }

    fn start_with(root: &Path, no_watch: bool) -> Self {
        let mut command = Command::new(BIN);
        command.arg("--project").arg(root).arg("mcp");
        if no_watch {
            command.env("SCHEHERAZADE_NO_WATCH", "1");
        } else {
            command.env_remove("SCHEHERAZADE_NO_WATCH");
        }
        let mut child = command
            .env("SCHEHERAZADE_SYNC_TTL_SECS", "0")
            .env("SCHEHERAZADE_TOOL_PROFILE", "full")
            .env_remove("RUST_LOG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            next_id: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value, within: Duration) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let raw = self
                .lines
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no answer to {method} within {within:?}"));
            let value: Value = serde_json::from_str(&raw).unwrap();
            if value["id"] == json!(id) {
                return value;
            }
        }
    }

    fn call(&mut self, name: &str, args: Value) -> String {
        let resp = self.request(
            "tools/call",
            json!({"name": name, "arguments": args}),
            Duration::from_secs(30),
        );
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no text in {resp}"))
            .to_string()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn index(root: &Path) {
    let out = Command::new(BIN)
        .arg("--project")
        .arg(root)
        .arg("index")
        .env("SCHEHERAZADE_NO_WATCH", "1")
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn db(root: &Path) -> std::path::PathBuf {
    root.join(".scheherazade/index.db")
}

const OLD_STAMP: &str = "2:12:compact";

#[test]
fn the_server_answers_and_reports_the_rebuild_while_another_process_holds_the_write_lock() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("guide.md"),
        "# 首都\n东京是日本的首都。\n\n# Zebra\nquuxzebra is a note about zebras.\n",
    )
    .unwrap();
    index(dir.path());
    let holder = Store::open(&db(dir.path())).unwrap();
    holder
        .connection()
        .execute_batch(&format!(
            "UPDATE sch_meta SET value = '{OLD_STAMP}' WHERE key = 'doc_fts_format';
             BEGIN IMMEDIATE;"
        ))
        .unwrap();

    let started = Instant::now();
    let mut server = Server::start(dir.path());
    let init = server.request("initialize", json!({}), Duration::from_secs(10));
    assert_eq!(init["result"]["serverInfo"]["name"], "scheherazade");
    let list = server.request("tools/list", json!({}), Duration::from_secs(10));
    assert!(list["result"]["tools"].as_array().unwrap().len() > 3);
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "a rebuild waiting for the lock held up the handshake: {:?}",
        started.elapsed()
    );

    let waiting = server.call("search_documents", json!({"query": "zebra"}));
    assert!(
        waiting.starts_with("status: rebuilding the document index (one time after an upgrade): "),
        "{waiting}"
    );
    assert!(!waiting.contains("guide.md"), "{waiting}");
    let code = server.call("find_symbol", json!({"query": "anything"}));
    assert!(!code.contains("document search"), "{code}");

    holder.connection().execute_batch("ROLLBACK").unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut notices = 0;
    let done = loop {
        let text = server.call("search_documents", json!({"query": "zebra"}));
        notices += usize::from(text.starts_with("status: document index rebuilt ("));
        if !text.contains("status: rebuilding") {
            break text;
        }
        assert!(
            Instant::now() < deadline,
            "the rebuild never finished: {text}"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(done.contains("guide.md"), "{done}");
    let again = server.call("search_documents", json!({"query": "zebra"}));
    assert!(!again.contains("status:"), "{again}");
    assert_eq!(notices, 1, "the finished notice comes once: {done}");
}

#[test]
fn the_servers_file_watcher_holds_its_sync_during_the_rebuild_and_catches_up_after() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("guide.md"), "# 首都\n东京是日本的首都。\n").unwrap();
    std::fs::write(root.join("a.rs"), "pub fn alpha() {}\n").unwrap();
    index(&root);
    let holder = Store::open(&db(&root)).unwrap();
    holder
        .connection()
        .execute_batch(&format!(
            "UPDATE sch_meta SET value = '{OLD_STAMP}' WHERE key = 'doc_fts_format';
             BEGIN IMMEDIATE;"
        ))
        .unwrap();
    let mut server = Server::start_with(&root, false);
    server.request("initialize", json!({}), Duration::from_secs(10));

    // The watches are installed on the watcher's own thread: write again until it has seen one.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut round = 0;
    loop {
        round += 1;
        std::fs::write(
            root.join("b.rs"),
            format!("pub fn gamma_symbol() {{}}\n// {round}\n"),
        )
        .unwrap();
        let seen = server.call("find_symbol", json!({"query": "alpha"}));
        if seen.contains("<document index rebuilding>") && seen.contains("b.rs") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the edit was never reported as pending: {seen}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    {
        let reader = Store::open_readonly(&db(&root)).unwrap();
        assert!(
            reader
                .get_symbols_by_exact_name("gamma_symbol", 5)
                .unwrap()
                .is_empty(),
            "no sync ran while the rebuild held the lock"
        );
    }

    holder.connection().execute_batch("ROLLBACK").unwrap();
    // No tool call from here on: only the watcher can bring the edit into the index.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let reader = Store::open_readonly(&db(&root)).unwrap();
        if !reader
            .get_symbols_by_exact_name("gamma_symbol", 5)
            .unwrap()
            .is_empty()
        {
            break;
        }
        assert!(Instant::now() < deadline, "the watcher never caught up");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Sections of Thai text, the script whose rebuild is slowest, in enough numbers that the
/// rebuild is still running when the test looks.
fn write_thai_docs(root: &Path, files: usize, per_file: usize) -> usize {
    let line = "กรุงเทพมหานครเป็นเมืองหลวงของประเทศไทยและเป็นศูนย์กลางการปกครอง ".repeat(60);
    for f in 0..files {
        let mut text = String::new();
        for s in 0..per_file {
            text.push_str(&format!("# หัวข้อ {f} {s}\n{line}{f}-{s}\n\n"));
        }
        std::fs::write(root.join(format!("thai{f}.md")), text).unwrap();
    }
    files * per_file
}

#[test]
fn killing_the_server_in_the_middle_of_the_rebuild_leaves_the_old_index_whole() {
    let dir = tempfile::tempdir().unwrap();
    let sections = write_thai_docs(dir.path(), 4, 50);
    index(dir.path());
    {
        let store = Store::open(&db(dir.path())).unwrap();
        store.set_meta("doc_fts_format", OLD_STAMP).unwrap();
    }

    let mut server = Server::start(dir.path());
    server.request("initialize", json!({}), Duration::from_secs(10));
    let deadline = Instant::now() + Duration::from_secs(120);
    let seen = loop {
        let status: Value = serde_json::from_str(&server.call("index_status", json!({}))).unwrap();
        let rebuild = &status["rebuild"];
        assert_eq!(
            rebuild["state"], "running",
            "finished before the kill: {status}"
        );
        if rebuild["done"].as_u64().unwrap() >= 20 {
            break status;
        }
        assert!(Instant::now() < deadline, "no progress: {status}");
        std::thread::sleep(Duration::from_millis(20));
    };
    let total = seen["rebuild"]["total"].as_u64().unwrap() as usize;
    assert!(total >= sections, "{total} sections, wrote {sections}");
    let line = server.call("search_documents", json!({"query": "กรุงเทพ"}));
    assert!(line.contains(&format!(" of {total} sections (")), "{line}");
    server.child.kill().unwrap();
    server.child.wait().unwrap();

    let ro = Store::open_readonly(&db(dir.path())).unwrap();
    assert_eq!(
        ro.get_meta("doc_fts_format").unwrap().as_deref(),
        Some(OLD_STAMP)
    );
    assert_eq!(
        ro.doc_fts_row_count().unwrap(),
        ro.doc_section_count().unwrap(),
        "the old table is whole: nothing of the killed rebuild was kept"
    );
    drop(ro);

    let next = Command::new(BIN)
        .arg("--project")
        .arg(dir.path())
        .arg("index")
        .env("SCHEHERAZADE_NO_WATCH", "1")
        .env_remove("RUST_LOG")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&next.stderr);
    assert!(next.status.success(), "{log}");
    assert!(log.contains("rebuilding the document index"), "{log}");
    assert!(log.contains("document index rebuilt"), "{log}");
    let ro = Store::open_readonly(&db(dir.path())).unwrap();
    assert!(
        ro.get_meta("doc_fts_format")
            .unwrap()
            .unwrap()
            .starts_with("3-icu")
    );
}
