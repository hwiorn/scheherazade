//! Background file watcher for the MCP server: debounced, scoped re-sync of the index and
//! the pending-edit state the freshness envelope reports.
//!
//! Ported from codegraph (MIT, read-only reference), re-implemented in Rust:
//! - adaptive debounce, trailing edge: `src/sync/watcher.ts:1033-1055` `scheduleSync`
//!   (a pending set of at most two files fires after a 300ms quiet window, anything bigger
//!   keeps the full debounce, so a burst collapses into one sync);
//! - scoped sync of the exact pending paths, full scan above a ceiling or after a directory
//!   removal or an ignore-file edit: `watcher.ts:60-68`, `649-730`, `1090-1100`;
//! - pending entries are removed only for events not newer than the sync start:
//!   `watcher.ts:1110-1125`;
//! - lock-contention and generic-failure retries with exponential backoff and a degrade
//!   after five failures: `watcher.ts:39-58`, `1135-1195`;
//! - Linux watches one inotify watch per non-ignored directory, bounded by a cap, while
//!   macOS uses one recursive stream: `watcher.ts:1-35`, `155-185`, `555-604`;
//! - the opt-out and the WSL `/mnt/<drive>` rule: `src/sync/watch-policy.ts:84-111`;
//! - the first query waits (time-boxed) for the connect-time catch-up:
//!   `src/mcp/tools.ts:1052-1070`, `2505-2545`, `src/mcp/engine.ts:845-880`.
//!
//! Deviation: codegraph filters events with a gitignore matcher it keeps in memory; here the
//! scoped sync walks with the same ignore rules as a full sync, so an ignored path costs one
//! cheap sync and is never indexed.

use anyhow::Result;
use notify::event::{CreateKind, ModifyKind, RemoveKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use sch_core::{Config, PendingEdit, detect_language};
use sch_store::{RebuildOptions, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, TrySendError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(2000);
const MIN_DEBOUNCE: Duration = Duration::from_millis(100);
const MAX_DEBOUNCE: Duration = Duration::from_secs(60);
/// A pending set this small fires after the quick quiet window.
const QUICK_SYNC_MAX_PENDING: usize = 2;
const QUICK_SYNC_QUIET: Duration = Duration::from_millis(300);
/// Treat near-simultaneous notifications from a single save as one edit.
const REPEAT_SAVE_GAP: Duration = Duration::from_millis(25);
/// Repeated saves of up to two paths should not need three quiet windows.
const REPEAT_SAVE_LIMIT: Duration = Duration::from_millis(170);
/// Give a peer finishing a short flush two chances before resuming the
/// regular exponential backoff. No extra attempts are added.
const BURST_LOCK_RETRY: Duration = Duration::from_millis(40);
/// Above this many pending paths a full scan is simpler and self-heals dropped events.
const SCOPED_SYNC_MAX_PENDING: usize = 500;
const EVENT_QUEUE_CAPACITY: usize = 1024;
const MAX_LOCK_RETRIES: u32 = 5;
const MAX_SYNC_FAILURE_RETRIES: u32 = 5;
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const DEFAULT_MAX_DIR_WATCHES: usize = 50_000;
const DEFAULT_CATCH_UP_GATE: Duration = Duration::from_millis(3000);
/// Quiet time after the last write before the write-ahead log is folded into the database.
const WAL_IDLE: Duration = Duration::from_millis(1000);
/// Longest a termination signal waits for the worker to finish the sync it is in the middle of.
const SIGNAL_DRAIN_LIMIT: Duration = Duration::from_secs(8);
/// Pending edits reported in one freshness envelope.
const MAX_REPORTED_PENDING: usize = 20;
const IN_PROGRESS: &str = "<indexing_in_progress>";

/// Debounce from `SCHEHERAZADE_WATCH_DEBOUNCE_MS`: default 2000ms, clamped to [100ms, 60s],
/// an unparsable value means the default.
pub fn debounce_from_env(raw: Option<&str>) -> Duration {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .map(|ms| Duration::from_millis(ms).clamp(MIN_DEBOUNCE, MAX_DEBOUNCE))
        .unwrap_or(DEFAULT_DEBOUNCE)
}

/// How long the pending set must stay quiet before a sync starts.
fn quiet_window(pending: usize, debounce: Duration) -> Duration {
    if pending <= QUICK_SYNC_MAX_PENDING {
        QUICK_SYNC_QUIET.min(debounce).max(MIN_DEBOUNCE)
    } else {
        debounce
    }
}

/// Delay before retrying after `retries` consecutive failures: debounce * 2^(n-1), capped.
fn retry_delay(debounce: Duration, retries: u32) -> Duration {
    let factor = 1u32 << retries.saturating_sub(1).min(16);
    debounce.saturating_mul(factor).min(MAX_RETRY_BACKOFF)
}

/// Why watching must stay off for this project, or `None`. Precedence follows codegraph's
/// `watchDisabledReason`: explicit opt-out, explicit force, then the WSL rule (recursive
/// watching of a Windows drive mounted into WSL is too slow to be reliable).
pub fn watch_disabled_reason(
    root: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    is_wsl: bool,
) -> Option<String> {
    if env("SCHEHERAZADE_NO_WATCH").as_deref() == Some("1") {
        return Some("SCHEHERAZADE_NO_WATCH=1 is set".to_string());
    }
    if env("SCHEHERAZADE_FORCE_WATCH").as_deref() == Some("1") {
        return None;
    }
    let text = root.to_string_lossy();
    let on_windows_drive = text.strip_prefix("/mnt/").is_some_and(|rest| {
        let mut chars = rest.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.next().is_none_or(|c| c == '/')
    });
    (is_wsl && on_windows_drive)
        .then(|| "project is on a WSL2 /mnt/ drive, where watching is too slow".to_string())
}

fn detect_wsl() -> bool {
    if cfg!(not(target_os = "linux")) {
        return false;
    }
    if std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some() {
        return true;
    }
    std::fs::read_to_string("/proc/version")
        .map(|v| {
            let v = v.to_ascii_lowercase();
            v.contains("microsoft") || v.contains("wsl")
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy)]
struct Seen {
    first: Instant,
    last: Instant,
}

/// What the next sync has to cover.
#[derive(Debug, PartialEq, Eq)]
pub enum FlushPlan {
    Scoped(Vec<String>),
    Full,
}

/// How a finished sync is accounted: the retry and degrade rules of codegraph's `flush`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Another process held the sync lock.
    Locked,
    /// The rebuild of the document index held the write lock and the sync did not run: nothing
    /// was indexed, so nothing is forgotten, and it is not a failure or lock contention either.
    Deferred,
    /// A save raced the scan. Retry after the quiet window, not in a startup loop.
    Changing,
    Failed,
}

/// Pending edits, the debounce clock and the retry budget. Pure: every time is an argument.
#[derive(Default)]
pub struct WatchState {
    pending: BTreeMap<String, Seen>,
    full_scan_requested: Option<Instant>,
    due_at: Option<Instant>,
    burst_started: Option<Instant>,
    syncing_since: Option<Instant>,
    lock_retries: u32,
    failure_retries: u32,
    degraded: Option<String>,
}

impl WatchState {
    /// A change event for a project-relative path. Re-arms the trailing-edge timer.
    pub fn record(&mut self, rel: &str, now: Instant, debounce: Duration) {
        if self.pending.len() >= SCOPED_SYNC_MAX_PENDING && !self.pending.contains_key(rel) {
            self.require_full_scan(now, debounce);
            return;
        }
        self.pending
            .entry(rel.to_string())
            .and_modify(|s| s.last = now)
            .or_insert(Seen {
                first: now,
                last: now,
            });
        self.schedule(now, debounce);
    }

    /// The events cannot describe the change (directory removal, ignore-file edit): the next
    /// sync must be a full scan.
    pub fn require_full_scan(&mut self, now: Instant, debounce: Duration) {
        self.full_scan_requested = Some(now);
        self.schedule(now, debounce);
    }

    fn schedule(&mut self, now: Instant, debounce: Duration) {
        // New events join the retry, but must not pull it ahead of its backoff.
        if self.due_at.is_some() && (self.lock_retries > 0 || self.failure_retries > 0) {
            return;
        }
        let quiet = if self.full_scan_requested.is_some() {
            debounce
        } else {
            quiet_window(self.pending.len(), debounce)
        };
        // A continuous stream of saves otherwise never reaches the trailing edge.
        let first = *self.burst_started.get_or_insert(now);
        let limit = if self.full_scan_requested.is_none()
            && self.pending.len() <= QUICK_SYNC_MAX_PENDING
            && now.saturating_duration_since(first) >= REPEAT_SAVE_GAP
        {
            REPEAT_SAVE_LIMIT
        } else {
            quiet * 3
        };
        self.due_at = Some((now + quiet).min(first + limit));
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.due_at
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.syncing_since.is_none() && self.due_at.is_some_and(|d| now >= d)
    }

    pub fn has_work(&self) -> bool {
        self.full_scan_requested.is_some() || !self.pending.is_empty()
    }

    /// Start a sync: the exact pending paths, or everything.
    pub fn begin_flush(&mut self, now: Instant) -> Option<FlushPlan> {
        self.burst_started = None;
        if self.syncing_since.is_some() || !self.has_work() {
            self.due_at = None;
            return None;
        }
        self.syncing_since = Some(now);
        self.due_at = None;
        if self.full_scan_requested.take().is_none() {
            Some(FlushPlan::Scoped(self.pending.keys().cloned().collect()))
        } else {
            Some(FlushPlan::Full)
        }
    }

    /// Account a finished sync. Returns the reason when the retry budget is spent and
    /// watching has to be given up.
    pub fn finish(
        &mut self,
        plan: &FlushPlan,
        outcome: Outcome,
        now: Instant,
        debounce: Duration,
    ) -> Option<String> {
        let started = self.syncing_since.take().unwrap_or(now);
        let mut degrade = None;
        match outcome {
            Outcome::Done => {
                self.lock_retries = 0;
                self.failure_retries = 0;
                // Edits newer than the sync start may or may not be in it: keep them.
                self.pending.retain(|_, s| s.last > started);
            }
            Outcome::Deferred | Outcome::Changing => {
                if outcome == Outcome::Changing {
                    self.lock_retries = 0;
                    self.failure_retries = 0;
                }
                if matches!(plan, FlushPlan::Full) {
                    self.full_scan_requested = Some(now);
                }
            }
            Outcome::Locked => {
                self.lock_retries += 1;
                if matches!(plan, FlushPlan::Full) {
                    self.full_scan_requested = Some(now);
                }
                if self.lock_retries > MAX_LOCK_RETRIES {
                    degrade = Some(
                        "the index lock stayed held by another process past the retry budget; \
                         auto-sync disabled"
                            .to_string(),
                    );
                }
            }
            Outcome::Failed => {
                self.lock_retries = 0;
                self.failure_retries += 1;
                if matches!(plan, FlushPlan::Full) {
                    self.full_scan_requested = Some(now);
                }
                if self.failure_retries > MAX_SYNC_FAILURE_RETRIES {
                    degrade = Some(format!(
                        "auto-sync failed {} times in a row; auto-sync disabled",
                        self.failure_retries
                    ));
                }
            }
        }
        if degrade.is_some() {
            self.degraded = degrade.clone();
            self.due_at = None;
        } else if self.has_work() {
            let retries = self.lock_retries.max(self.failure_retries);
            if retries > 0 {
                let window = if outcome == Outcome::Locked && matches!(plan, FlushPlan::Scoped(_)) {
                    if retries <= 2
                        && self.failure_retries == 0
                        && self.pending.len() <= QUICK_SYNC_MAX_PENDING
                        && self
                            .pending
                            .values()
                            .any(|p| p.last.saturating_duration_since(p.first) >= REPEAT_SAVE_GAP)
                    {
                        BURST_LOCK_RETRY
                    } else {
                        quiet_window(self.pending.len(), debounce)
                    }
                } else {
                    debounce
                };
                self.due_at = Some(now + retry_delay(window, retries));
            } else {
                self.schedule(now, debounce);
            }
        }
        degrade
    }

    /// A sync made outside the watcher (a request) finished: drop what it covered.
    pub fn absorb(&mut self, scope: Option<&[String]>, started: Instant) {
        self.pending.retain(|path, s| {
            let covered = scope.is_none_or(|paths| {
                paths.iter().any(|p| {
                    path == p
                        || path
                            .strip_prefix(p.as_str())
                            .is_some_and(|r| r.starts_with('/'))
                })
            });
            !(covered && s.last <= started)
        });
        if scope.is_none()
            && self.syncing_since.is_none()
            && self.full_scan_requested.is_some_and(|at| at <= started)
        {
            self.full_scan_requested = None;
        }
        if !self.has_work() {
            self.burst_started = None;
            self.due_at = None;
        }
    }

    pub fn snapshot(&self, now: Instant) -> Vec<PendingEdit> {
        let mut edits: Vec<(&String, &Seen)> = self.pending.iter().collect();
        edits.sort_by_key(|(_, s)| s.first);
        edits
            .into_iter()
            .map(|(path, s)| PendingEdit {
                path: path.clone(),
                age_ms: now.saturating_duration_since(s.last).as_millis() as u64,
                indexing: self.syncing_since.is_some_and(|started| started >= s.last),
            })
            .collect()
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn degraded(&self) -> Option<&str> {
        self.degraded.as_deref()
    }
}

/// What one filesystem event means for the index.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EventEffect {
    pub files: Vec<String>,
    pub full_scan: bool,
    pub new_dirs: Vec<PathBuf>,
    /// An index walk cannot restore missing per-directory inotify watches.
    coverage_uncertain: bool,
}

fn is_ignore_file(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    matches!(name, ".ignore" | ".gitignore" | ".scheherazadeignore") || rel == ".git/info/exclude"
}

fn parent_is_excluded(rel: &str) -> bool {
    rel.rsplit_once('/')
        .is_some_and(|(parent, _)| parent.split('/').any(crate::scan::is_noise_name))
}

/// Map a notify event to what must be re-synced. Only data, name and metadata changes count;
/// reads (`Access`) never do.
pub fn effect_of(root: &Path, event: &Event) -> EventEffect {
    if event.need_rescan() {
        return EventEffect {
            full_scan: true,
            coverage_uncertain: true,
            ..Default::default()
        };
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return EventEffect::default();
    }
    let mut effect = EventEffect::default();
    for path in &event.paths {
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel.to_string_lossy().replace('\\', "/");
        if rel.is_empty() {
            continue;
        }
        if is_ignore_file(&rel) && !parent_is_excluded(&rel) {
            effect.full_scan = true;
            effect.coverage_uncertain = true;
            continue;
        }
        if crate::scan::is_excluded_rel(&rel) {
            continue;
        }
        let removed = matches!(
            event.kind,
            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(RenameMode::From))
        );
        if removed && !path.exists() {
            let removed_dir = matches!(event.kind, EventKind::Remove(RemoveKind::Folder));
            let last = rel.rsplit('/').next().unwrap_or(&rel);
            let unknown_kind = matches!(
                event.kind,
                EventKind::Remove(RemoveKind::Any | RemoveKind::Other)
            );
            if removed_dir || (unknown_kind && !last.contains('.')) {
                // The children of a removed directory are unknown from the event.
                effect.full_scan = true;
            } else if detect_language(path).1 != "text" {
                effect.files.push(rel);
            }
            continue;
        }
        if path.is_dir() || matches!(event.kind, EventKind::Create(CreateKind::Folder)) {
            effect.new_dirs.push(path.clone());
            effect.files.push(rel);
        } else if detect_language(path).1 != "text" {
            effect.files.push(rel);
        }
    }
    effect
}

/// When the write-ahead log last grew, so it can be truncated once writes stop: a settled
/// index should not keep megabytes of log (they count toward the project's disk use).
#[derive(Default)]
struct IdleWal {
    last_write: Option<Instant>,
}

impl IdleWal {
    fn note_write(&mut self, now: Instant) {
        self.last_write = Some(now);
    }

    /// Time left until the log may be truncated; `None` when it is already clean.
    fn due_in(&self, now: Instant) -> Option<Duration> {
        self.last_write
            .map(|at| (at + WAL_IDLE).saturating_duration_since(now))
    }

    fn is_due(&self, now: Instant) -> bool {
        self.due_in(now) == Some(Duration::ZERO)
    }

    fn clean(&mut self) {
        self.last_write = None;
    }
}

/// Hand the memory the allocator keeps for freed blocks back to the OS. A sync leaves the heap
/// at its high-water mark (graph rebuild, parse buffers), and a settled server would otherwise
/// hold that for as long as it runs.
fn release_unused_memory() {
    // SAFETY: `mi_collect` only returns free memory to the OS; it is valid to call at any time
    // from any thread while mimalloc is the global allocator (see main.rs).
    unsafe { libmimalloc_sys::mi_collect(true) };
}

/// Truncate the log if writes have stopped; a held-back checkpoint is retried after the same
/// quiet time.
fn truncate_wal_when_idle(shared: &Shared, store: &Store, wal: &mut IdleWal, now: Instant) {
    if !wal.is_due(now) {
        return;
    }
    if lock(&shared.state).has_work() {
        wal.note_write(now);
        return;
    }
    match store.wal_truncate() {
        Ok(true) => {
            wal.clean();
            release_unused_memory();
        }
        Ok(false) => wal.note_write(now),
        Err(e) => {
            tracing::warn!("write-ahead log truncate failed: {e:#}");
            wal.clean();
        }
    }
}

/// State shared by the worker thread and the request threads.
struct Shared {
    root: PathBuf,
    queue: Arc<QueueFlags>,
    debounce: Duration,
    state: Mutex<WatchState>,
    catch_up: Mutex<CatchUp>,
    catch_up_done: Condvar,
}

#[derive(Default)]
struct CatchUp {
    /// The connect-time reconcile has settled, whether or not it succeeded.
    settled: bool,
    /// The index was reconciled after the watcher began listening, so it can be trusted
    /// without a walk on every request.
    trusted: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

static ACTIVE: Mutex<Option<Arc<Shared>>> = Mutex::new(None);

/// The watcher registry above is one slot per process: tests that start a real watcher take turns.
#[cfg(test)]
pub(crate) static WATCHER_TESTS: Mutex<()> = Mutex::new(());

fn active_for(root: &Path) -> Option<Arc<Shared>> {
    lock(&ACTIVE).as_ref().filter(|s| s.root == root).cloned()
}

/// Pending edits right now as `(path, age_ms)`, oldest first. Empty without a watcher.
/// Public API for freshness consumers; the envelope itself is filled by `pending_edits`.
#[allow(dead_code)]
pub fn pending_files() -> Vec<(String, u64)> {
    let Some(shared) = lock(&ACTIVE).clone() else {
        return Vec::new();
    };
    let now = Instant::now();
    lock(&shared.state)
        .snapshot(now)
        .into_iter()
        .map(|e| (e.path, e.age_ms))
        .collect()
}

/// The path count excludes a full rescan or a notification still in delivery.
/// Report those separately so a scoped sync cannot claim the whole tree is fresh.
pub fn pending_edits(root: &Path) -> (Vec<PendingEdit>, usize, bool) {
    let Some(shared) = active_for(root) else {
        return (Vec::new(), 0, false);
    };
    pending_snapshot(&shared, &lock(&shared.state))
}

fn pending_snapshot(shared: &Shared, state: &WatchState) -> (Vec<PendingEdit>, usize, bool) {
    let mut edits = state.snapshot(Instant::now());
    edits.truncate(MAX_REPORTED_PENDING);
    let pending = state.has_work() || shared.queue.deliveries.load(Ordering::Acquire) != 0;
    (edits, state.pending_len(), pending)
}

fn catch_up_gate_timeout() -> Duration {
    std::env::var("SCHEHERAZADE_CATCHUP_GATE_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_CATCH_UP_GATE)
}

/// `Some(envelope)` when a healthy watcher already keeps this project's index current, so a
/// request needs no tree walk; the envelope carries the edits seen but not yet indexed.
/// The first request waits, time-boxed, for the connect-time catch-up to settle.
pub fn trusted_freshness(root: &Path) -> Option<sch_core::FreshnessEnvelope> {
    let shared = active_for(root)?;
    let deadline = Instant::now() + catch_up_gate_timeout();
    let mut gate = lock(&shared.catch_up);
    while !gate.settled {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        gate = shared
            .catch_up_done
            .wait_timeout(gate, left)
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
    let trusted = gate.trusted;
    drop(gate);
    let state = lock(&shared.state);
    if !trusted || state.degraded().is_some() {
        return None;
    }
    let (edits, total, pending) = pending_snapshot(&shared, &state);
    Some(sch_core::FreshnessEnvelope {
        stale: pending || state.syncing_since.is_some(),
        pending_edits: edits,
        pending_count: total,
        ..Default::default()
    })
}

/// A sync run by a request finished: forget the pending edits it covered.
pub fn sync_completed(root: &Path, scope: Option<&[String]>, started: Instant) {
    if let Some(shared) = active_for(root) {
        lock(&shared.state).absorb(scope, started);
    }
}

/// Count a notification from before enqueue until the worker records it. Rejected,
/// coalesced and shutdown-discarded messages release their counts the same way.
struct Delivery(Arc<QueueFlags>);

impl Drop for Delivery {
    fn drop(&mut self) {
        self.0.deliveries.fetch_sub(1, Ordering::Release);
    }
}

enum Msg {
    Fs(Event, Delivery),
    Stop,
}

#[derive(Default)]
struct QueueFlags {
    deliveries: AtomicUsize,
    overflow: AtomicBool,
    stopping: AtomicBool,
}

#[derive(Clone)]
struct EventSender {
    tx: mpsc::SyncSender<Msg>,
    flags: Arc<QueueFlags>,
}

struct EventReceiver {
    rx: mpsc::Receiver<Msg>,
    flags: Arc<QueueFlags>,
}

fn event_channel(capacity: usize) -> (EventSender, EventReceiver) {
    let (tx, rx) = mpsc::sync_channel(capacity);
    let flags = Arc::new(QueueFlags::default());
    (
        EventSender {
            tx,
            flags: flags.clone(),
        },
        EventReceiver { rx, flags },
    )
}

impl EventSender {
    fn notify(&self, event: notify::Result<Event>) {
        let event = match event {
            Ok(e) if matches!(e.kind, EventKind::Access(_)) && !e.need_rescan() => return,
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("watch error ({e}); scheduling a full scan");
                rescan()
            }
        };
        self.flags.deliveries.fetch_add(1, Ordering::Release);
        let msg = Msg::Fs(event, Delivery(Arc::clone(&self.flags)));
        if let Err(TrySendError::Full(msg)) = self.tx.try_send(msg) {
            // Never block notify: coalesce dropped paths into one rescan. If the worker
            // raced us and drained the queue, the second try wakes it.
            if !self.flags.overflow.swap(true, Ordering::AcqRel) {
                let _ = self.tx.try_send(msg);
            }
        }
    }

    fn stop(&self) {
        self.flags.stopping.store(true, Ordering::Release);
        let _ = self.tx.try_send(Msg::Stop);
    }
}

fn rescan() -> Event {
    Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)
}

impl EventReceiver {
    fn recv_timeout(&self, wait: Duration) -> Result<Msg, RecvTimeoutError> {
        if self.flags.stopping.load(Ordering::Acquire) {
            return Ok(Msg::Stop);
        }
        let mut msg = self.rx.recv_timeout(wait);
        if self.flags.stopping.load(Ordering::Acquire) {
            return Ok(Msg::Stop);
        }
        if let Ok(Msg::Fs(event, _)) = &mut msg
            && self.flags.overflow.swap(false, Ordering::AcqRel)
        {
            *event = rescan();
        }
        msg
    }
}

/// Keeps the watcher alive; dropping it stops the worker thread.
pub struct WatchHandle {
    tx: EventSender,
    worker: Option<JoinHandle<()>>,
    root: PathBuf,
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.tx.stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let mut active = lock(&ACTIVE);
        if active.as_ref().is_some_and(|s| s.root == self.root) {
            *active = None;
        }
    }
}

pub struct WatchOptions {
    pub debounce: Duration,
}

impl WatchOptions {
    pub fn from_env() -> Self {
        Self {
            debounce: debounce_from_env(
                std::env::var("SCHEHERAZADE_WATCH_DEBOUNCE_MS")
                    .ok()
                    .as_deref(),
            ),
        }
    }
}

fn max_dir_watches() -> usize {
    std::env::var("SCHEHERAZADE_MAX_DIR_WATCHES")
        .ok()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_MAX_DIR_WATCHES)
}

/// Start watching the project. `None` (with the reason on stderr) when watching is switched
/// off or cannot start; requests then fall back to the per-request sync. Never panics.
pub fn spawn(config: &Config, options: WatchOptions) -> Option<WatchHandle> {
    let env = |k: &str| std::env::var(k).ok();
    if let Some(reason) = watch_disabled_reason(&config.project_root, &env, detect_wsl()) {
        tracing::info!("file watcher off: {reason}");
        return None;
    }
    match start(config, options) {
        Ok(handle) => Some(handle),
        Err(e) => {
            tracing::warn!("file watcher could not start ({e:#}); syncing per request instead");
            None
        }
    }
}

fn start(config: &Config, options: WatchOptions) -> Result<WatchHandle> {
    let root = config.project_root.clone();
    let (tx, rx) = event_channel(EVENT_QUEUE_CAPACITY);
    let event_tx = tx.clone();
    // SQLite writes happen during catch-up. Discard our own events before
    // counting deliveries, or the first query can report phantom pending edits.
    let state_dir = root.join(".scheherazade");
    let watcher: RecommendedWatcher =
        notify::recommended_watcher(move |res: notify::Result<Event>| {
            if let Ok(event) = &res
                && !event.need_rescan()
                && !event.paths.is_empty()
                && event.paths.iter().all(|path| path.starts_with(&state_dir))
            {
                return;
            }
            event_tx.notify(res);
        })?;

    let shared = Arc::new(Shared {
        root: root.clone(),
        queue: Arc::clone(&tx.flags),
        debounce: options.debounce,
        state: Mutex::new(WatchState::default()),
        catch_up: Mutex::new(CatchUp::default()),
        catch_up_done: Condvar::new(),
    });
    *lock(&ACTIVE) = Some(Arc::clone(&shared));

    let worker_config = config.clone();
    let worker_shared = Arc::clone(&shared);
    let worker_finished = Arc::new(AtomicBool::new(false));
    let finished = Arc::clone(&worker_finished);
    let worker = std::thread::Builder::new()
        .name("sch-watch".to_string())
        .spawn(move || {
            let guarded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_worker(&worker_config, &worker_shared, watcher, rx);
            }));
            if guarded.is_err() {
                tracing::warn!("file watcher thread panicked; syncing per request instead");
                lock(&worker_shared.state).degraded = Some("watcher thread panicked".to_string());
            }
            settle_catch_up(&worker_shared, false);
            worker_finished.store(true, Ordering::SeqCst);
        })?;
    drain_on_terminate(tx.clone(), finished);
    Ok(WatchHandle {
        tx,
        worker: Some(worker),
        root,
    })
}

/// A termination signal ends the process only after the worker has finished the sync it is in
/// the middle of (bounded by `SIGNAL_DRAIN_LIMIT`). Killed mid-sync, the index keeps
/// `graph_dirty` set and the next start rebuilds the whole graph before it can answer.
/// Without a tokio runtime (unit tests) the default signal behaviour stays.
#[cfg(unix)]
fn drain_on_terminate(sender: EventSender, finished: Arc<AtomicBool>) {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            tracing::warn!(
                "cannot listen for termination signals; a signal ends the sync abruptly"
            );
            return;
        };
        let code = tokio::select! {
            _ = term.recv() => 143,
            _ = int.recv() => 130,
        };
        sender.stop();
        let deadline = Instant::now() + SIGNAL_DRAIN_LIMIT;
        while !finished.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::process::exit(code);
    });
}

#[cfg(not(unix))]
fn drain_on_terminate(_stop: EventSender, _finished: Arc<AtomicBool>) {}

/// Watch `dir`: on Linux one non-recursive watch per directory the walk keeps (so ignored
/// trees such as `target/` cost no inotify watch), elsewhere one recursive stream.
fn watch_tree(
    watcher: &mut RecommendedWatcher,
    project_root: &Path,
    dir: &Path,
    count: &mut usize,
) -> Result<()> {
    if cfg!(not(target_os = "linux")) {
        watcher.watch(dir, RecursiveMode::Recursive)?;
        return Ok(());
    }
    let scope: Vec<String> = dir
        .strip_prefix(project_root)
        .ok()
        .map(|r| r.to_string_lossy().replace('\\', "/"))
        .filter(|r| !r.is_empty())
        .into_iter()
        .collect();
    let cap = max_dir_watches();
    let walker = crate::scan::build_walker(project_root, (!scope.is_empty()).then_some(&scope[..]));
    for entry in walker {
        let entry = entry?;
        if !entry.file_type().is_some_and(|t| t.is_dir()) {
            continue;
        }
        if *count >= cap {
            anyhow::bail!("directory watch cap {cap} reached");
        }
        watcher.watch(entry.path(), RecursiveMode::NonRecursive)?;
        *count += 1;
    }
    Ok(())
}

fn settle_catch_up(shared: &Shared, trusted: bool) {
    let mut gate = lock(&shared.catch_up);
    gate.settled = true;
    gate.trusted = trusted && lock(&shared.state).degraded().is_none();
    shared.catch_up_done.notify_all();
}

fn outcome_of(result: &Result<sch_core::FreshnessEnvelope>) -> Outcome {
    match result {
        Ok(f)
            if f.stale_files
                .iter()
                .any(|p| p == crate::indexer::DOC_REBUILDING) =>
        {
            Outcome::Deferred
        }
        Ok(f) if f.stale_files.iter().any(|p| p == IN_PROGRESS) => Outcome::Locked,
        // Newer pending notifications alone do not make the completed walk a failure.
        Ok(f)
            if f.extract_failed_count > 0
                || f.deletions_refused.is_some()
                || f.stale_files
                    .iter()
                    .any(|p| p == crate::indexer::INCOMPLETE_WALK) =>
        {
            Outcome::Failed
        }
        Ok(f)
            if f.stale_files
                .iter()
                .any(|p| p == crate::indexer::FILE_CHANGING) =>
        {
            Outcome::Changing
        }
        Ok(_) => Outcome::Done,
        Err(_) => Outcome::Failed,
    }
}

fn run_worker(
    config: &Config,
    shared: &Shared,
    mut watcher: RecommendedWatcher,
    rx: EventReceiver,
) {
    // Installing the watches walks the tree: done here so the MCP handshake never waits on it
    // (codegraph issue #199, `src/sync/watch-policy.ts:1-15`).
    let mut dir_watches = 0usize;
    let watch_started = Instant::now();
    if let Err(e) = watch_tree(
        &mut watcher,
        &config.project_root,
        &config.project_root,
        &mut dir_watches,
    ) {
        tracing::warn!(
            "file watcher cannot watch the project ({e:#}); syncing per request instead"
        );
        lock(&shared.state).degraded = Some(format!("cannot watch the project: {e:#}"));
        return;
    }
    tracing::info!(
        "watching {dir_watches} director(ies), installed in {} ms",
        watch_started.elapsed().as_millis()
    );

    let mut store = match Store::open_deferred(&config.db_path, RebuildOptions::default()) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(
                "file watcher cannot open the index ({e:#}); syncing per request instead"
            );
            lock(&shared.state).degraded = Some(format!("cannot open the index: {e:#}"));
            return;
        }
    };

    // The one-time rebuild of the document index holds the write lock, and a sync during it does
    // not run. Edits are still recorded as pending meanwhile; the catch-up reconciles them all.
    // A rebuild that starts again between the wait and the catch-up (a retry after a failure)
    // makes the catch-up answer `Deferred`, and then it waits again.
    let Some(caught_up) = run_when_not_deferred(
        &mut store,
        |store| hold_while_rebuilding(store, config, shared, &mut watcher, &mut dir_watches, &rx),
        |store| crate::indexer::catch_up(config, store),
    ) else {
        return;
    };
    match &caught_up {
        Ok(f) if outcome_of(&caught_up) == Outcome::Done => {
            tracing::info!("catch-up: parsed {} file(s)", f.synced_files);
        }
        Ok(_) => tracing::warn!("catch-up skipped: another process holds the index lock"),
        Err(e) => tracing::warn!("catch-up failed: {e:#}"),
    }
    settle_catch_up(shared, outcome_of(&caught_up) == Outcome::Done);
    refresh_communities_when_idle(config, shared, &mut store);
    let mut wal = IdleWal::default();
    wal.note_write(Instant::now());
    if let Err(e) = store.prune_hint_names_when_bloated() {
        tracing::warn!("hint name pruning failed: {e:#}");
    }

    loop {
        let now = Instant::now();
        let mut wait = lock(&shared.state)
            .next_due()
            .map_or(Duration::from_secs(1), |d| d.saturating_duration_since(now));
        if let Some(until_clean) = wal.due_in(now) {
            wait = wait.min(until_clean);
        }
        match rx.recv_timeout(wait) {
            Ok(Msg::Fs(event, _delivery)) => {
                handle_event(config, shared, &mut watcher, &mut dir_watches, &event)
            }
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => {
                if let Err(e) = store.wal_truncate() {
                    tracing::warn!("write-ahead log truncate failed: {e:#}");
                }
                return;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
        truncate_wal_when_idle(shared, &store, &mut wal, Instant::now());
        if store.rebuild_running()
            && !hold_while_rebuilding(&store, config, shared, &mut watcher, &mut dir_watches, &rx)
        {
            return;
        }
        if !lock(&shared.state).is_due(Instant::now()) {
            continue;
        }
        let Some(plan) = lock(&shared.state).begin_flush(Instant::now()) else {
            continue;
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match &plan {
            FlushPlan::Scoped(paths) => crate::indexer::sync_paths(config, &mut store, paths),
            FlushPlan::Full => crate::indexer::catch_up(config, &mut store),
        }))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("sync panicked")));
        let outcome = outcome_of(&result);
        match &result {
            Ok(f) if outcome == Outcome::Done => tracing::info!(
                "watch sync: {} path(s), parsed {} file(s)",
                match &plan {
                    FlushPlan::Scoped(p) => p.len(),
                    FlushPlan::Full => 0,
                },
                f.synced_files
            ),
            Ok(_) if outcome == Outcome::Deferred => {
                tracing::debug!("watch sync deferred: the document index is being rebuilt")
            }
            Ok(_) if outcome == Outcome::Changing => {
                tracing::debug!("file changed during extraction; keeping pending edits for retry")
            }
            Ok(_) if outcome == Outcome::Failed => {
                tracing::warn!("watch sync incomplete; retaining pending edits for retry")
            }
            Ok(_) => tracing::debug!("watch sync deferred: index lock held elsewhere"),
            Err(e) => tracing::warn!("watch sync failed: {e:#}"),
        }
        let finished = lock(&shared.state).finish(&plan, outcome, Instant::now(), shared.debounce);
        if outcome == Outcome::Deferred {
            continue;
        }
        if let Some(reason) = finished {
            tracing::warn!("{reason}; run `scheherazade index` to refresh");
            lock(&shared.catch_up).trusted = false;
            return;
        }
        refresh_communities_when_idle(config, shared, &mut store);
        wal.note_write(Instant::now());
    }
}

/// Waits, recording the edits that arrive, while the rebuild of the document index holds the write
/// lock. `false` when the watcher was told to stop.
fn hold_while_rebuilding(
    store: &Store,
    config: &Config,
    shared: &Shared,
    watcher: &mut RecommendedWatcher,
    dir_watches: &mut usize,
    rx: &EventReceiver,
) -> bool {
    while store.rebuild_running() {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(Msg::Fs(event, _delivery)) => {
                handle_event(config, shared, watcher, dir_watches, &event)
            }
            Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
    true
}

/// Runs a sync after `hold` has waited out the rebuild, and again after waiting if the sync
/// reports it was deferred because a rebuild began in between. `None` when `hold` says stop.
fn run_when_not_deferred<C>(
    ctx: &mut C,
    mut hold: impl FnMut(&mut C) -> bool,
    mut run: impl FnMut(&mut C) -> Result<sch_core::FreshnessEnvelope>,
) -> Option<Result<sch_core::FreshnessEnvelope>> {
    loop {
        if !hold(ctx) {
            return None;
        }
        let result = run(ctx);
        if outcome_of(&result) != Outcome::Deferred {
            return Some(result);
        }
    }
}

/// Scoped syncs leave the communities behind; recompute them once the edits stop.
fn refresh_communities_when_idle(config: &Config, shared: &Shared, store: &mut Store) {
    if store.rebuild_running() || lock(&shared.state).has_work() {
        return;
    }
    match crate::indexer::refresh_communities(config, store) {
        Ok(true) => tracing::info!("communities recomputed"),
        Ok(false) => {}
        Err(e) => tracing::warn!("communities refresh failed: {e:#}"),
    }
}

fn handle_event(
    config: &Config,
    shared: &Shared,
    watcher: &mut RecommendedWatcher,
    dir_watches: &mut usize,
    event: &Event,
) {
    let effect = effect_of(&config.project_root, event);
    for dir in &effect.new_dirs {
        if dir.is_dir()
            && let Err(e) = watch_tree(watcher, &config.project_root, dir, dir_watches)
        {
            tracing::warn!(
                "cannot watch new directory {}: {e:#}; syncing per request instead",
                dir.display()
            );
            lock(&shared.state).degraded = Some(format!("cannot watch new directory: {e:#}"));
        }
    }
    let now = Instant::now();
    let mut state = lock(&shared.state);
    if cfg!(target_os = "linux") && effect.coverage_uncertain && state.degraded.is_none() {
        // New or newly unignored directories might not have an inotify registration.
        tracing::warn!("directory watch coverage uncertain; syncing per request instead");
        state.degraded = Some("directory watch coverage uncertain".to_string());
    }
    for rel in &effect.files {
        state.record(rel, now, shared.debounce);
    }
    if effect.full_scan {
        state.require_full_scan(now, shared.debounce);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, DataChange};

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn the_log_is_truncated_only_after_a_quiet_second_and_a_new_write_restarts_the_wait() {
        let t0 = Instant::now();
        let mut wal = IdleWal::default();
        assert_eq!(wal.due_in(t0), None, "a clean log has nothing to do");
        assert!(!wal.is_due(t0));

        wal.note_write(t0);
        assert_eq!(wal.due_in(t0 + ms(400)), Some(WAL_IDLE - ms(400)));
        assert!(!wal.is_due(t0 + ms(999)));
        assert!(wal.is_due(t0 + WAL_IDLE));

        wal.note_write(t0 + ms(900));
        assert!(
            !wal.is_due(t0 + WAL_IDLE),
            "the new write restarts the wait"
        );
        assert!(wal.is_due(t0 + ms(900) + WAL_IDLE));

        wal.clean();
        assert_eq!(wal.due_in(t0 + ms(5000)), None);
    }

    fn event(kind: EventKind, path: &Path) -> Event {
        Event::new(kind).add_path(path.to_path_buf())
    }

    #[test]
    fn debounce_env_is_clamped_and_defaults() {
        assert_eq!(debounce_from_env(None), ms(2000));
        assert_eq!(debounce_from_env(Some("")), ms(2000));
        assert_eq!(debounce_from_env(Some("abc")), ms(2000));
        assert_eq!(debounce_from_env(Some("5")), ms(100));
        assert_eq!(debounce_from_env(Some("500")), ms(500));
        assert_eq!(debounce_from_env(Some("999999")), Duration::from_secs(60));
    }

    #[test]
    fn small_pending_sets_use_the_quick_window_and_bursts_the_full_one() {
        assert_eq!(quiet_window(1, ms(2000)), ms(300));
        assert_eq!(quiet_window(2, ms(2000)), ms(300));
        assert_eq!(quiet_window(3, ms(2000)), ms(2000));
        // A user-lowered debounce stays authoritative, floored at 100ms.
        assert_eq!(quiet_window(1, ms(150)), ms(150));
        assert_eq!(quiet_window(1, ms(100)), ms(100));
    }

    #[test]
    fn retry_backoff_doubles_and_is_capped() {
        assert_eq!(retry_delay(ms(2000), 1), ms(2000));
        assert_eq!(retry_delay(ms(2000), 2), ms(4000));
        assert_eq!(retry_delay(ms(2000), 3), ms(8000));
        assert_eq!(retry_delay(ms(2000), 30), Duration::from_secs(30));
    }

    #[test]
    fn a_burst_of_events_collapses_into_one_sync_after_the_quiet_window() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        // Ten saves 50ms apart: each one pushes the deadline out.
        for i in 0..10u64 {
            s.record(&format!("src/f{i}.rs"), t0 + ms(i * 50), ms(2000));
            assert!(
                !s.is_due(t0 + ms(i * 50 + 49)),
                "fired inside the burst at event {i}"
            );
        }
        let last = t0 + ms(450);
        assert!(!s.is_due(last + ms(1999)));
        assert!(s.is_due(last + ms(2000)));
        let Some(FlushPlan::Scoped(paths)) = s.begin_flush(last + ms(2000)) else {
            panic!("expected a scoped plan");
        };
        assert_eq!(
            paths.len(),
            10,
            "every event of the burst is in the one sync"
        );
        assert!(
            s.begin_flush(last + ms(2001)).is_none(),
            "no second sync for the same burst"
        );
    }

    #[test]
    fn continuous_small_saves_have_a_bounded_cadence() {
        // allium:ContinuousSaveFreshness
        for (gap, files) in [(35, 1), (35, 2), (75, 1), (75, 2)] {
            let start = Instant::now();
            let mut s = WatchState::default();
            let mut flushes = 0;
            for t in 0..2000 {
                let now = start + ms(t);
                if t % gap == 0 {
                    let path = if t / gap % files == 0 { "a.rs" } else { "b.rs" };
                    s.record(path, now, ms(2000));
                }
                if s.is_due(now) {
                    let age = now.duration_since(s.burst_started.unwrap());
                    assert!((ms(150)..=ms(200)).contains(&age), "gap={gap} age={age:?}");
                    let plan = s.begin_flush(now).unwrap();
                    assert!(matches!(&plan, FlushPlan::Scoped(p) if p.len() == files as usize));
                    s.finish(&plan, Outcome::Done, now, ms(2000));
                    assert!(!s.has_work() && !s.is_due(now));
                    flushes += 1;
                }
            }
            assert!((7..=13).contains(&flushes), "gap={gap} flushes={flushes}");
        }
    }

    #[test]
    fn continuous_cap_excludes_lone_saves_duplicates_and_larger_batches() {
        // allium:ContinuousSaveFreshness
        let start = Instant::now();
        let mut s = WatchState::default();
        for _ in 0..20 {
            s.record("a.rs", start, ms(2000));
        }
        assert_eq!(s.next_due(), Some(start + ms(300)));
        s.record("b.rs", start + ms(75), ms(2000));
        s.record("c.rs", start + ms(150), ms(2000));
        assert_eq!(s.next_due(), Some(start + ms(2150)));
        s.require_full_scan(start + ms(160), ms(2000));
        assert_eq!(s.next_due(), Some(start + ms(2160)));
    }

    #[test]
    fn scoped_edit_marks_undelivered_and_full_rescan_work_as_pending() {
        // allium:ContinuousSaveFreshness
        let _turn = lock(&WATCHER_TESTS);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cfg = sch_core::Config::for_project(&root);
        let mut store = sch_store::Store::open(&cfg.db_path).unwrap();
        std::fs::write(root.join("edit.rs"), "pub fn edit() {}\n").unwrap();
        crate::indexer::sync_index_force(&cfg, &mut store).unwrap();
        let (tx, rx) = event_channel(2);
        let shared = Arc::new(Shared {
            root: root.clone(),
            queue: Arc::clone(&tx.flags),
            debounce: ms(100),
            state: Mutex::new(WatchState::default()),
            catch_up: Mutex::new(CatchUp::default()),
            catch_up_done: Condvar::new(),
        });
        settle_catch_up(&shared, true);
        *lock(&ACTIVE) = Some(shared.clone());
        let _watch = WatchHandle {
            tx: tx.clone(),
            worker: None,
            root: root.clone(),
        };
        let new_body = "pub fn edited() {}\n";
        std::fs::write(root.join("edit.rs"), new_body).unwrap();
        tx.notify(Ok(
            Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("other.rs"))
        ));
        let delivery = rx.recv_timeout(ms(10)).unwrap();
        let edited = "edit.rs".to_string();
        let post = crate::indexer::sync_edited_file(&cfg, &mut store, &edited).unwrap();
        assert!(
            post.stale,
            "an event is waiting, even though the edited revision is current"
        );
        assert_eq!(post.pending_count, 0, "do not invent paths");
        assert_eq!(
            store.get_file_rev(&edited).unwrap().unwrap(),
            sch_core::compute_rev(new_body.as_bytes())
        );
        drop(delivery);
        lock(&shared.state).require_full_scan(Instant::now(), ms(100));
        assert!(
            crate::indexer::sync_edited_file(&cfg, &mut store, &edited)
                .unwrap()
                .stale
        );
        assert!(
            !crate::indexer::sync_index_force(&cfg, &mut store)
                .unwrap()
                .stale
        );
    }

    #[test]
    fn continuous_delivery_is_stale_until_handled_even_after_overflow() {
        // allium:ContinuousSaveFreshness
        let _turn = lock(&WATCHER_TESTS);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (tx, rx) = event_channel(1);
        let shared = Arc::new(Shared {
            root: root.clone(),
            queue: Arc::clone(&tx.flags),
            debounce: ms(100),
            state: Mutex::new(WatchState::default()),
            catch_up: Mutex::new(CatchUp::default()),
            catch_up_done: Condvar::new(),
        });
        settle_catch_up(&shared, true);
        *lock(&ACTIVE) = Some(shared.clone());
        let _watch = WatchHandle {
            tx: tx.clone(),
            worker: None,
            root: root.clone(),
        };
        let stale = || trusted_freshness(&root).unwrap().stale;
        let edit =
            || Ok(Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.join("a.rs")));
        assert!(!stale());
        tx.notify(Ok(Event::new(EventKind::Access(AccessKind::Any))));
        assert!(!stale(), "access events must not arm the queue");
        tx.notify(edit());
        assert!(stale(), "waiting for the worker");
        let first = rx.recv_timeout(ms(10)).unwrap();
        assert!(stale(), "dequeued but not handled yet");
        tx.notify(edit());
        drop(first);
        assert!(stale(), "a newer notification is still queued");
        for _ in 0..100 {
            tx.notify(edit());
        }
        let overflow = rx.recv_timeout(ms(10)).unwrap();
        assert!(matches!(&overflow, Msg::Fs(e, _) if e.need_rescan()));
        assert!(stale(), "rescan is not recorded yet");
        drop(overflow);
        assert!(!stale(), "a coalesced delivery must not leak a stale flag");
    }

    #[test]
    fn continuous_saves_do_not_starve_scoped_or_full_sync() {
        // allium:WatcherPressure
        let start = Instant::now();
        let mut small = WatchState::default();
        let mut full = WatchState::default();
        for n in 0..=60 {
            let now = start + ms(n * 100);
            small.record("a.rs", now, ms(2000));
            full.require_full_scan(now, ms(2000));
            if n == 9 {
                assert!(small.is_due(now));
            }
        }
        assert!(full.is_due(start + ms(6000)));
        assert_eq!(full.begin_flush(start + ms(6000)), Some(FlushPlan::Full));
        full.finish(&FlushPlan::Full, Outcome::Done, start + ms(6010), ms(2000));
        full.record("a.rs", start + ms(6020), ms(2000));
        assert_eq!(full.next_due(), Some(start + ms(6320)));
    }

    #[test]
    fn ordinary_racing_saves_retry_without_disabling_watching() {
        // allium:WatcherPressure
        let mut state = WatchState::default();
        let mut t = Instant::now();
        state.record("edit.rs", t, ms(2000));
        for _ in 0..10 {
            t += ms(300);
            let plan = state.begin_flush(t).unwrap();
            let outcome = outcome_of(&marker("<file_write_in_progress>"));
            assert!(state.finish(&plan, outcome, t, ms(2000)).is_none());
            assert_eq!(state.next_due(), Some(t + ms(300)));
        }
        assert!(state.has_work());
        assert!(state.degraded().is_none());
    }

    #[test]
    fn continuous_small_saves_recheck_a_peer_lock_before_a_full_quiet_period() {
        // allium:ContinuousSaveFreshness
        let mut s = WatchState::default();
        let start = Instant::now();
        s.record("a.rs", start, ms(2000));
        s.record("a.rs", start + ms(75), ms(2000));
        let plan = s.begin_flush(start + ms(170)).unwrap();
        s.finish(&plan, Outcome::Locked, start + ms(180), ms(2000));
        let first = s.next_due().unwrap();
        assert!((start + ms(205)..=start + ms(240)).contains(&first));
        s.record("a.rs", start + ms(195), ms(2000));
        assert_eq!(
            s.next_due(),
            Some(first),
            "do not spend the backoff on a new event"
        );
        let retry = s.begin_flush(first).unwrap();
        s.finish(&retry, Outcome::Locked, first, ms(2000));
        let second = s.next_due().unwrap();
        assert_eq!(second - first, (first - (start + ms(180))) * 2);
        let retry = s.begin_flush(second).unwrap();
        s.finish(&retry, Outcome::Locked, second, ms(2000));
        assert!(
            s.next_due().unwrap() >= second + ms(1000),
            "long running peers still back off"
        );
    }

    #[test]
    fn another_save_does_not_cancel_index_lock_backoff() {
        // allium:WatcherPressure
        let start = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", start, ms(2000));
        let plan = s.begin_flush(start + ms(300)).unwrap();
        s.finish(&plan, Outcome::Locked, start + ms(310), ms(2000));
        assert_eq!(s.next_due(), Some(start + ms(610)));
        let retry = s.begin_flush(start + ms(610)).unwrap();
        s.finish(&retry, Outcome::Locked, start + ms(620), ms(2000));
        s.record("a.rs", start + ms(650), ms(2000));
        assert_eq!(s.next_due(), Some(start + ms(1220)));
    }

    #[test]
    fn a_lone_save_syncs_after_the_quick_window() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", t0, ms(2000));
        assert!(!s.is_due(t0 + ms(299)));
        assert!(s.is_due(t0 + ms(300)));
    }

    #[test]
    fn a_third_pending_file_extends_the_window_to_the_full_debounce() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", t0, ms(2000));
        s.record("b.rs", t0 + ms(10), ms(2000));
        s.record("c.rs", t0 + ms(20), ms(2000));
        assert!(!s.is_due(t0 + ms(400)));
        assert!(s.is_due(t0 + ms(2020)));
    }

    #[test]
    fn pending_edits_report_age_since_the_last_event_and_order_oldest_first() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("old.rs", t0, ms(2000));
        s.record("new.rs", t0 + ms(500), ms(2000));
        s.record("old.rs", t0 + ms(900), ms(2000));
        let snap = s.snapshot(t0 + ms(1000));
        assert_eq!(snap[0].path, "old.rs");
        assert_eq!(snap[0].age_ms, 100);
        assert_eq!(snap[1].path, "new.rs");
        assert_eq!(snap[1].age_ms, 500);
        assert!(snap.iter().all(|e| !e.indexing));
    }

    #[test]
    fn events_newer_than_the_sync_start_stay_pending_after_it_finishes() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", t0, ms(2000));
        let plan = s.begin_flush(t0 + ms(300)).unwrap();
        s.record("b.rs", t0 + ms(350), ms(2000));
        assert!(
            s.snapshot(t0 + ms(360))
                .iter()
                .find(|e| e.path == "a.rs")
                .unwrap()
                .indexing
        );
        assert!(
            !s.snapshot(t0 + ms(360))
                .iter()
                .find(|e| e.path == "b.rs")
                .unwrap()
                .indexing
        );
        s.finish(&plan, Outcome::Done, t0 + ms(400), ms(2000));
        let left: Vec<String> = s
            .snapshot(t0 + ms(400))
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(left, vec!["b.rs".to_string()]);
        assert!(s.next_due().is_some(), "the follow-up sync is scheduled");
    }

    #[test]
    fn a_failed_sync_keeps_every_pending_edit() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", t0, ms(2000));
        let plan = s.begin_flush(t0 + ms(300)).unwrap();
        s.finish(&plan, Outcome::Failed, t0 + ms(400), ms(2000));
        assert_eq!(s.pending_len(), 1);
        assert!(
            s.next_due().unwrap() >= t0 + ms(400) + ms(2000),
            "backs off"
        );
    }

    #[test]
    fn lock_contention_past_the_budget_degrades_watching() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", t0, ms(100));
        let mut reason = None;
        for i in 0..=MAX_LOCK_RETRIES {
            let plan = s
                .begin_flush(t0)
                .unwrap_or_else(|| panic!("no plan at attempt {i}"));
            reason = s.finish(&plan, Outcome::Locked, t0, ms(100));
            if reason.is_none() {
                s.due_at = Some(t0);
            }
        }
        assert!(reason.is_some_and(|r| r.contains("lock")));
        assert!(s.degraded().is_some());
    }

    #[test]
    fn pressure_coalesces_an_overflow_and_prioritizes_shutdown() {
        let (tx, rx) = event_channel(1);
        let edit = || Ok(Event::new(EventKind::Modify(ModifyKind::Any)));
        tx.notify(edit());
        tx.notify(edit());
        assert!(matches!(rx.recv_timeout(ms(10)), Ok(Msg::Fs(e, _)) if e.need_rescan()));
        assert!(matches!(
            rx.recv_timeout(ms(1)),
            Err(RecvTimeoutError::Timeout)
        ));
        tx.notify(edit());
        tx.stop();
        assert!(matches!(rx.recv_timeout(ms(10)), Ok(Msg::Stop)));
    }

    #[test]
    fn pressure_bounds_pending_paths_and_keeps_a_full_scan() {
        let now = Instant::now();
        let mut state = WatchState::default();
        for i in 0..(SCOPED_SYNC_MAX_PENDING * 5) {
            state.record(&format!("burst/{i}.rs"), now, ms(100));
        }
        assert!(state.pending_len() <= SCOPED_SYNC_MAX_PENDING);
        assert_eq!(state.begin_flush(now + ms(200)), Some(FlushPlan::Full));
    }

    #[test]
    fn pressure_keeps_rescan_requests_newer_than_a_request_sync() {
        let now = Instant::now();
        let mut state = WatchState::default();
        state.require_full_scan(now + ms(1), ms(100));
        state.absorb(None, now);
        assert_eq!(state.begin_flush(now + ms(200)), Some(FlushPlan::Full));
    }

    #[test]
    fn pressure_honors_a_backend_rescan_even_without_paths() {
        let event = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(effect_of(Path::new("/repo"), &event).full_scan);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pressure_reports_watch_tree_walk_errors() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("removed");
        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        let mut count = 0;
        assert!(watch_tree(&mut watcher, &missing, &missing, &mut count).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pressure_withdraws_trust_if_a_new_directory_cannot_be_watched() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let config = Config::for_project(&root);
        let dir = root.join("new");
        std::fs::create_dir(&dir).unwrap();
        let shared = Shared {
            root,
            queue: Arc::default(),
            debounce: ms(100),
            state: Mutex::new(WatchState::default()),
            catch_up: Mutex::new(CatchUp::default()),
            catch_up_done: Condvar::new(),
        };
        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        let event = Event::new(EventKind::Create(CreateKind::Folder)).add_path(dir);
        let mut count = usize::MAX;
        handle_event(&config, &shared, &mut watcher, &mut count, &event);
        settle_catch_up(&shared, true);
        assert!(!lock(&shared.catch_up).trusted);
        assert!(lock(&shared.state).has_work());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pressure_does_not_trust_an_incomplete_watch_tree() {
        let temp = tempfile::tempdir().unwrap();
        let mut watcher = notify::recommended_watcher(|_| {}).unwrap();
        let mut count = usize::MAX;
        let result = watch_tree(&mut watcher, temp.path(), temp.path(), &mut count);
        assert!(
            result.is_err(),
            "the worker must fall back to per-request sync"
        );
    }

    #[test]
    fn more_than_the_ceiling_or_a_directory_removal_forces_a_full_scan() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        for i in 0..=SCOPED_SYNC_MAX_PENDING {
            s.record(&format!("f{i}.rs"), t0, ms(100));
        }
        assert_eq!(s.begin_flush(t0 + ms(200)), Some(FlushPlan::Full));

        let mut d = WatchState::default();
        d.record("a.rs", t0, ms(100));
        d.require_full_scan(t0, ms(100));
        assert_eq!(d.begin_flush(t0 + ms(400)), Some(FlushPlan::Full));
    }

    #[test]
    fn a_request_sync_absorbs_only_what_it_covered() {
        let t0 = Instant::now();
        let mut s = WatchState::default();
        s.record("a.rs", t0, ms(100));
        s.record("late.rs", t0 + ms(500), ms(100));
        s.absorb(None, t0 + ms(100));
        let left: Vec<String> = s
            .snapshot(t0 + ms(600))
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(left, vec!["late.rs".to_string()]);
        let mut scoped = WatchState::default();
        scoped.record("src/a.rs", t0, ms(100));
        scoped.record("src/b.rs", t0, ms(100));
        scoped.absorb(Some(&["src/a.rs".to_string()]), t0 + ms(10));
        assert_eq!(scoped.pending_len(), 1);
    }

    #[test]
    fn opt_out_force_and_wsl_rules() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        };
        let root = Path::new("/home/u/p");
        assert!(
            watch_disabled_reason(root, &env(&[("SCHEHERAZADE_NO_WATCH", "1")]), false).is_some()
        );
        assert!(watch_disabled_reason(root, &env(&[]), false).is_none());
        let drive = Path::new("/mnt/c/work/p");
        assert!(watch_disabled_reason(drive, &env(&[]), true).is_some());
        assert!(watch_disabled_reason(drive, &env(&[]), false).is_none());
        assert!(
            watch_disabled_reason(drive, &env(&[("SCHEHERAZADE_FORCE_WATCH", "1")]), true)
                .is_none()
        );
        assert!(watch_disabled_reason(Path::new("/mnt/wsl/p"), &env(&[]), true).is_none());
        // The opt-out beats the force switch.
        assert!(
            watch_disabled_reason(
                root,
                &env(&[
                    ("SCHEHERAZADE_NO_WATCH", "1"),
                    ("SCHEHERAZADE_FORCE_WATCH", "1")
                ]),
                false
            )
            .is_some()
        );
    }

    #[test]
    fn events_map_to_scoped_paths_and_ignore_reads_and_noise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "fn a() {}").unwrap();
        std::fs::write(root.join("notes.log"), "x").unwrap();

        let modified = event(
            EventKind::Modify(ModifyKind::Data(DataChange::Content)),
            &root.join("src/a.rs"),
        );
        assert_eq!(
            effect_of(root, &modified).files,
            vec!["src/a.rs".to_string()]
        );

        let read = event(EventKind::Access(AccessKind::Any), &root.join("src/a.rs"));
        assert_eq!(effect_of(root, &read), EventEffect::default());

        let noise = event(
            EventKind::Create(CreateKind::File),
            &root.join("node_modules/x/y.js"),
        );
        assert_eq!(effect_of(root, &noise), EventEffect::default());
        let unknown = event(EventKind::Modify(ModifyKind::Any), &root.join("notes.log"));
        assert_eq!(effect_of(root, &unknown), EventEffect::default());
        let secret = event(
            EventKind::Create(CreateKind::File),
            &root.join("src/id_rsa"),
        );
        assert_eq!(effect_of(root, &secret), EventEffect::default());
    }

    #[test]
    fn deleted_files_directory_removals_and_ignore_edits() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let gone = event(
            EventKind::Remove(RemoveKind::File),
            &root.join("src/gone.rs"),
        );
        assert_eq!(
            effect_of(root, &gone).files,
            vec!["src/gone.rs".to_string()]
        );

        let dir_gone = event(EventKind::Remove(RemoveKind::Folder), &root.join("src/pkg"));
        assert!(effect_of(root, &dir_gone).full_scan);

        let ignore_edit = event(
            EventKind::Modify(ModifyKind::Any),
            &root.join("sub/.gitignore"),
        );
        assert!(effect_of(root, &ignore_edit).full_scan);
        let dependency_ignore = event(
            EventKind::Modify(ModifyKind::Any),
            &root.join("node_modules/p/.gitignore"),
        );
        assert!(!effect_of(root, &dependency_ignore).full_scan);

        std::fs::create_dir_all(root.join("moved_in")).unwrap();
        let created = event(
            EventKind::Create(CreateKind::Folder),
            &root.join("moved_in"),
        );
        let e = effect_of(root, &created);
        assert_eq!(e.files, vec!["moved_in".to_string()]);
        assert_eq!(e.new_dirs, vec![root.join("moved_in")]);
    }

    fn wait_until(what: &str, mut ok: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if ok() {
                return;
            }
            std::thread::sleep(ms(50));
        }
        panic!("timed out waiting for {what}");
    }

    fn marker(name: &str) -> Result<sch_core::FreshnessEnvelope> {
        Ok(sch_core::FreshnessEnvelope {
            stale: true,
            stale_files: vec![name.to_string()],
            ..Default::default()
        })
    }

    #[test]
    fn incomplete_scans_retry_but_newer_notifications_do_not_count_as_failures() {
        // allium:WatcherPressure
        let mut view = sch_core::FreshnessEnvelope {
            stale: true,
            pending_count: 1,
            ..Default::default()
        };
        assert_eq!(outcome_of(&Ok(view.clone())), Outcome::Done);
        view.extract_failed_count = 1;
        assert_eq!(outcome_of(&Ok(view.clone())), Outcome::Failed);
        view.extract_failed_count = 0;
        view.deletions_refused = Some("8 of 12".into());
        assert_eq!(outcome_of(&Ok(view)), Outcome::Failed);
        assert_eq!(outcome_of(&marker("<incomplete_walk>")), Outcome::Failed);
    }

    #[test]
    fn racing_saves_cannot_mark_the_watcher_clean() {
        assert_eq!(
            outcome_of(&marker("<file_write_in_progress>")),
            Outcome::Changing
        );
    }

    #[test]
    fn a_sync_held_back_by_the_rebuild_is_neither_done_nor_a_lock_wait() {
        assert_eq!(
            outcome_of(&marker(crate::indexer::DOC_REBUILDING)),
            Outcome::Deferred
        );
        assert_eq!(outcome_of(&marker(IN_PROGRESS)), Outcome::Locked);
        assert_eq!(
            outcome_of(&Ok(sch_core::FreshnessEnvelope::default())),
            Outcome::Done
        );
    }

    #[test]
    fn a_deferred_sync_keeps_every_pending_edit_and_spends_no_retry() {
        let t0 = Instant::now();
        let mut st = WatchState::default();
        st.record("a.rs", t0, ms(100));
        st.record("b.rs", t0, ms(100));
        let plan = st.begin_flush(t0 + ms(500)).unwrap();
        let spent = st.finish(&plan, Outcome::Deferred, t0 + ms(600), ms(100));
        assert_eq!(spent, None);
        assert_eq!(
            st.pending_len(),
            2,
            "nothing was indexed, nothing is forgotten"
        );
        assert!(st.has_work() && st.degraded().is_none());
        // Many deferrals in a row (a long rebuild) never degrade the watcher.
        for i in 0..20u64 {
            let plan = st.begin_flush(t0 + ms(1000 + i)).unwrap();
            assert_eq!(
                st.finish(&plan, Outcome::Deferred, t0 + ms(1000 + i), ms(100)),
                None
            );
        }
        assert_eq!(st.pending_len(), 2);
        let plan = st.begin_flush(t0 + ms(5000)).unwrap();
        st.finish(&plan, Outcome::Done, t0 + ms(5001), ms(100));
        assert_eq!(st.pending_len(), 0, "a sync that ran does clear them");
    }

    #[test]
    fn a_deferred_full_scan_is_asked_for_again() {
        let t0 = Instant::now();
        let mut st = WatchState::default();
        st.require_full_scan(t0, ms(100));
        let plan = st.begin_flush(t0 + ms(500)).unwrap();
        assert!(matches!(plan, FlushPlan::Full));
        st.finish(&plan, Outcome::Deferred, t0 + ms(600), ms(100));
        assert!(
            matches!(st.begin_flush(t0 + ms(700)), Some(FlushPlan::Full)),
            "the scan that did not run is still owed"
        );
    }

    #[test]
    fn a_catch_up_deferred_by_a_rebuild_that_began_after_the_wait_waits_again_and_runs() {
        let mut holds = 0;
        let mut runs = 0;
        let result = run_when_not_deferred(
            &mut (),
            |_| {
                holds += 1;
                true
            },
            |_| {
                runs += 1;
                if runs == 1 {
                    marker(crate::indexer::DOC_REBUILDING)
                } else {
                    Ok(sch_core::FreshnessEnvelope::default())
                }
            },
        )
        .expect("not told to stop");
        assert_eq!((holds, runs), (2, 2), "waited again after the deferral");
        assert_eq!(outcome_of(&result), Outcome::Done);
    }

    #[test]
    fn a_stop_while_waiting_out_the_rebuild_ends_the_catch_up_without_running_it() {
        let mut runs = 0;
        let result = run_when_not_deferred(
            &mut (),
            |_| false,
            |_| {
                runs += 1;
                Ok(sch_core::FreshnessEnvelope::default())
            },
        );
        assert!(result.is_none());
        assert_eq!(runs, 0);
    }

    #[test]
    fn coverage_backend_errors_are_rescans_for_both_receiver_loops() {
        let (tx, rx) = event_channel(1);
        tx.notify(Err(notify::Error::generic("dropped directory events")));
        assert!(matches!(rx.recv_timeout(ms(10)), Ok(Msg::Fs(e, _)) if e.need_rescan()));
    }

    #[test]
    fn coverage_all_local_ignore_rules_schedule_a_rescan() {
        let root = Path::new("/repo");
        for name in [".ignore", ".gitignore", ".scheherazadeignore"] {
            let event = Event::new(EventKind::Modify(ModifyKind::Any))
                .add_path(root.join("src").join(name));
            assert!(effect_of(root, &event).full_scan, "{name}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn coverage_unignoring_a_directory_does_not_hide_later_child_edits() {
        let _turn = lock(&WATCHER_TESTS);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let rules = root.join(".gitignore");
        let child = root.join("generated/code.rs");
        std::fs::create_dir(root.join("generated")).unwrap();
        std::fs::write(&rules, "generated/\n").unwrap();
        std::fs::write(&child, "pub fn newly_visible() {}\n").unwrap();
        let cfg = Config::for_project(&root);
        let mut store = Store::open(&cfg.db_path).unwrap();
        let _watch = spawn(&cfg, WatchOptions { debounce: ms(100) }).unwrap();
        assert!(trusted_freshness(&root).is_some());
        let indexed = |store: &Store, name: &str| {
            !store.get_symbols_by_exact_name(name, 1).unwrap().is_empty()
        };
        assert!(!indexed(&store, "newly_visible"));

        std::fs::write(&rules, "").unwrap();
        wait_until("unignored subtree", || indexed(&store, "newly_visible"));
        std::fs::write(&child, "pub fn second_edit() {}\n").unwrap();
        assert!(
            trusted_freshness(&root).is_none(),
            "this directory has no inotify watch"
        );
        // Expire the ordinary request TTL without a wall-clock sleep.
        store.set_meta("last_sync_ts", "0").unwrap();
        wait_until("request sync after the second edit", || {
            crate::indexer::sync_index(&cfg, &mut store).unwrap();
            indexed(&store, "second_edit")
        });
    }

    #[test]
    fn a_saved_file_reaches_the_index_through_the_real_watcher() {
        let _turn = lock(&WATCHER_TESTS);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.rs"), "pub fn before_edit() {}\n").unwrap();
        let cfg = Config::for_project(&root);
        let handle = spawn(&cfg, WatchOptions { debounce: ms(100) }).expect("watcher starts");

        let reader = Store::open(&cfg.db_path).unwrap();
        wait_until("catch-up", || {
            reader
                .get_symbols_by_exact_name("before_edit", 5)
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        });
        // The first query is gated on the catch-up and then needs no walk.
        let fresh = trusted_freshness(&root).expect("a healthy watcher is trusted");
        assert!(!fresh.stale);

        std::fs::write(root.join("a.rs"), "pub fn after_edit() {}\n").unwrap();
        wait_until("the saved file in the index", || {
            reader
                .get_symbols_by_exact_name("after_edit", 5)
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        });
        wait_until("pending to drain", || pending_files().is_empty());
        drop(handle);
        assert!(trusted_freshness(&root).is_none(), "no watcher, no trust");
    }
}
