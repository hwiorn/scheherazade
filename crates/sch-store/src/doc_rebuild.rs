//! The one-time rebuild of the document FTS table, run beside an opener instead of inside it.
//!
//! `Store::open` rebuilds a stale table before it returns, which on a large index is minutes of
//! write lock: an MCP client that waits for `initialize` gives up first, the transaction rolls back
//! and the next start repeats it. `Store::open_deferred` returns at once and runs the very same
//! single-transaction rebuild (`docs::refill_stale_fts`) on a thread of its own with its own
//! connection. Readers keep the pre-rebuild snapshot (WAL) but are refused document search while it
//! runs: the old table is in another format, so its answers would look complete and not be.
//!
//! The progress lives in one `DocRebuild` per database file and process, so the server and its file
//! watcher, which open the index separately, see the same state and start one rebuild. The rebuild
//! reports how far it is, and an estimate of the time left, through `ProgressTracker`; the clock is
//! passed in, so the arithmetic is tested without sleeping.

use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Called with the number of rows refilled so far before each row; `Err` fails the attempt.
#[doc(hidden)]
pub type RowHook = Arc<dyn Fn(usize) -> Result<(), String> + Send + Sync>;

/// Receives the status line of a rebuild that `Store::open` runs inline.
pub type ProgressSink = Arc<dyn Fn(&str) + Send + Sync>;

/// Waits between a failed attempt and the next one; after the last the rebuild stays failed until
/// the next open or `scheherazade index`.
const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];
/// Between two warn-level progress lines in the log.
const LOG_INTERVAL: Duration = Duration::from_secs(10);
/// A batch of progress is published after this many rows or this much time, whichever is first.
const BATCH_ROWS: usize = 200;
const BATCH_TIME: Duration = Duration::from_millis(250);
/// No estimate before this much time and share of the work: the first rows are not typical.
const MIN_ELAPSED: Duration = Duration::from_secs(2);
const MIN_SHARE: f64 = 0.02;
/// From this share of the work on, the time left is not worth a number.
const FINISHING_SHARE: f64 = 0.99;
/// Without progress for longer than this the estimate is replaced by the silence.
const STALL_AFTER: Duration = Duration::from_secs(30);
/// Weight of the newest batch in the smoothed rate: about the last five batches count.
const RATE_SMOOTHING: f64 = 0.3;

#[derive(Clone)]
pub struct RebuildOptions {
    #[doc(hidden)]
    pub row_hook: Option<RowHook>,
    pub retry_delays: Vec<Duration>,
    pub progress_interval: Duration,
}

impl Default for RebuildOptions {
    fn default() -> Self {
        Self {
            row_hook: None,
            retry_delays: RETRY_DELAYS.to_vec(),
            progress_interval: LOG_INTERVAL,
        }
    }
}

/// How long the rest is expected to take.
#[derive(Debug, Clone, PartialEq)]
pub enum Eta {
    /// Too early for a number.
    Estimating,
    /// Whole seconds, at least one.
    Remaining(Duration),
    Finishing,
    /// No progress for this long.
    Stalled(Duration),
    /// The write lock is held by another process: nothing to estimate yet, and nothing stalled.
    Waiting,
    /// Summing the text to be refilled, up front, before the first row.
    Measuring,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    Waiting,
    Measuring,
    Copying,
}

/// The progress of one rebuild, the clock passed in. The work done is weighed by the text each
/// section holds, because a long section costs much more than a short one (and Thai or Chinese
/// text more than the same length of English): counting rows would promise too early an end
/// when the long sections come last.
#[derive(Debug, Clone)]
pub struct ProgressTracker {
    started: Instant,
    total_sections: usize,
    total_weight: u64,
    done_sections: usize,
    done_weight: u64,
    last_sample: Instant,
    last_progress: Instant,
    /// Smoothed weight per second.
    rate: Option<f64>,
    stage: Stage,
}

impl ProgressTracker {
    pub fn new(started: Instant) -> Self {
        Self {
            started,
            total_sections: 0,
            total_weight: 0,
            done_sections: 0,
            done_weight: 0,
            last_sample: started,
            last_progress: started,
            rate: None,
            stage: Stage::Copying,
        }
    }

    /// An attempt starts, or starts again: it waits for the write lock, and what an earlier
    /// attempt had done is void. The elapsed time keeps counting from the first start.
    pub fn waiting(&mut self, now: Instant) {
        self.stage = Stage::Waiting;
        self.done_sections = 0;
        self.done_weight = 0;
        self.last_sample = now;
        self.last_progress = now;
        self.rate = None;
    }

    /// The lock is held: the work is being summed up.
    pub fn measuring(&mut self, now: Instant) {
        self.stage = Stage::Measuring;
        self.last_progress = now;
    }

    /// The work is now known (and starts over: an earlier attempt's progress is void).
    pub fn begin(&mut self, now: Instant, total_sections: usize, total_weight: u64) {
        self.total_sections = total_sections;
        self.total_weight = total_weight;
        self.done_sections = 0;
        self.done_weight = 0;
        self.last_sample = now;
        self.last_progress = now;
        self.rate = None;
        self.stage = Stage::Copying;
    }

    pub fn record(&mut self, now: Instant, done_sections: usize, done_weight: u64) {
        let dt = now
            .saturating_duration_since(self.last_sample)
            .as_secs_f64();
        if dt > 0.0 {
            let gained = done_weight.saturating_sub(self.done_weight) as f64;
            let instant = gained / dt;
            self.rate = Some(match self.rate {
                None => instant,
                Some(rate) => RATE_SMOOTHING * instant + (1.0 - RATE_SMOOTHING) * rate,
            });
            self.last_sample = now;
        }
        if done_weight > self.done_weight {
            self.last_progress = now;
        }
        self.done_sections = done_sections;
        self.done_weight = done_weight;
    }

    fn share(&self) -> f64 {
        if self.total_weight > 0 {
            self.done_weight as f64 / self.total_weight as f64
        } else if self.total_sections > 0 {
            self.done_sections as f64 / self.total_sections as f64
        } else {
            0.0
        }
    }

    pub fn view(&self, now: Instant) -> ProgressView {
        let elapsed = now.saturating_duration_since(self.started);
        let silent = now.saturating_duration_since(self.last_progress);
        let share = self.share();
        let eta = if self.stage == Stage::Waiting {
            Eta::Waiting
        } else if self.stage == Stage::Measuring {
            Eta::Measuring
        } else if silent > STALL_AFTER {
            Eta::Stalled(Duration::from_secs(silent.as_secs()))
        } else if share >= FINISHING_SHARE {
            Eta::Finishing
        } else if elapsed < MIN_ELAPSED || share < MIN_SHARE {
            Eta::Estimating
        } else {
            match self.rate {
                Some(rate) if rate > 0.0 => {
                    let left = self.total_weight.saturating_sub(self.done_weight) as f64 / rate;
                    Eta::Remaining(Duration::from_secs((left.round() as u64).max(1)))
                }
                _ => Eta::Estimating,
            }
        };
        ProgressView {
            total_sections: self.total_sections,
            done_sections: self.done_sections,
            elapsed,
            eta,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProgressView {
    pub total_sections: usize,
    pub done_sections: usize,
    pub elapsed: Duration,
    eta: Eta,
}

fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `41 s`, `2 min 5 s`, `1 h 3 min`.
fn clock(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=119 => format!("{s} s"),
        120..=3599 => format!("{} min {} s", s / 60, s % 60),
        _ => format!("{} h {} min", s / 3600, s % 3600 / 60),
    }
}

/// The time left, rounded to one unit.
fn about(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("about {s} s"),
        60..=3569 => format!("about {} min", (s + 30) / 60),
        _ if s < 36_000 => {
            let minutes = (s + 30) / 60;
            if minutes.is_multiple_of(60) {
                format!("about {} h", minutes / 60)
            } else {
                format!("about {} h {} min", minutes / 60, minutes % 60)
            }
        }
        _ => format!("about {} h", s.saturating_add(1800) / 3600),
    }
}

impl ProgressView {
    pub fn eta(&self) -> &Eta {
        &self.eta
    }

    pub fn percent(&self) -> usize {
        if self.total_sections == 0 {
            return 0;
        }
        let share = self.done_sections as u128 * 100 / self.total_sections as u128;
        usize::try_from(share).map_or(100, |n| n.min(100))
    }

    /// The line without its `status: ` label.
    pub fn text(&self) -> String {
        let eta = match &self.eta {
            Eta::Estimating => "estimating...".to_string(),
            Eta::Remaining(left) => format!("{} left (estimate)", about(*left)),
            Eta::Finishing => "finishing...".to_string(),
            Eta::Stalled(silent) => format!("no progress for {} s", silent.as_secs()),
            Eta::Waiting => "waiting for another process".to_string(),
            Eta::Measuring => "measuring the work".to_string(),
        };
        format!(
            "rebuilding the document index (one time after an upgrade): {} of {} sections \
             ({}%), {} elapsed, {eta}; document search is unavailable until it finishes; code \
             tools are unaffected",
            grouped(self.done_sections),
            grouped(self.total_sections),
            self.percent(),
            clock(self.elapsed),
        )
    }

    pub fn status_line(&self) -> String {
        format!("status: {}", self.text())
    }
}

fn failed_text(reason: &str) -> String {
    format!("document index rebuild failed: {reason}; run scheherazade index")
}

pub fn rebuilt_line(sections: usize, took: Duration) -> String {
    format!(
        "status: document index rebuilt ({} sections in {:.1} s)",
        grouped(sections),
        took.as_secs_f64()
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum DocRebuildState {
    Idle,
    Running {
        started: Instant,
        sections: usize,
        done: usize,
    },
    Failed {
        reason: String,
    },
}

/// The rebuild as `index_status` reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RebuildReport {
    /// `idle`, `running`, `done` (this process finished one) or `failed`.
    pub state: &'static str,
    pub done: usize,
    pub total: usize,
    /// Unix seconds.
    pub started_at: Option<u64>,
    pub eta_seconds: Option<u64>,
    pub error: Option<String>,
}

struct Inner {
    state: Mutex<DocRebuildState>,
    done: AtomicUsize,
    started_unix: AtomicU64,
    /// A worker thread exists (running, or waiting to retry): no second one is started.
    worker: AtomicBool,
    /// When the work was claimed and how many sections it covers, for the state between attempts.
    claimed: Mutex<(Instant, usize)>,
    tracker: Arc<Mutex<ProgressTracker>>,
    /// The line that says a rebuild of this process finished, until a response has carried it.
    finished: Mutex<Option<(usize, Duration, bool)>>,
    changed: Condvar,
}

/// A handle on the rebuild of one database file; clones share the state.
#[derive(Clone)]
pub struct DocRebuild(Arc<Inner>);

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DocRebuild {
    fn new() -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(DocRebuildState::Idle),
            done: AtomicUsize::new(0),
            started_unix: AtomicU64::new(0),
            worker: AtomicBool::new(false),
            claimed: Mutex::new((Instant::now(), 0)),
            tracker: Arc::new(Mutex::new(ProgressTracker::new(Instant::now()))),
            finished: Mutex::new(None),
            changed: Condvar::new(),
        }))
    }

    pub fn state(&self) -> DocRebuildState {
        match &*guard(&self.0.state) {
            DocRebuildState::Running {
                started, sections, ..
            } => DocRebuildState::Running {
                started: *started,
                sections: *sections,
                done: self.0.done.load(Ordering::Relaxed),
            },
            other => other.clone(),
        }
    }

    /// Whether the state is anything but `Running`, waiting at most `wait` for it to stop.
    #[doc(hidden)]
    pub fn wait_while_running(&self, wait: Duration) -> bool {
        let state = guard(&self.0.state);
        let (state, _) = self
            .0
            .changed
            .wait_timeout_while(state, wait, |s| {
                matches!(s, DocRebuildState::Running { .. })
            })
            .unwrap_or_else(PoisonError::into_inner);
        !matches!(*state, DocRebuildState::Running { .. })
    }

    /// How far a running rebuild is.
    pub fn progress(&self) -> Option<ProgressView> {
        self.is_running().then(|| {
            let mut view = guard(&self.0.tracker).view(Instant::now());
            // The tracker is fed in batches; the row count behind it is current.
            view.done_sections = view.done_sections.max(self.0.done.load(Ordering::Relaxed));
            view
        })
    }

    /// The line announcing a finished rebuild, once: the next caller gets `None`.
    pub fn take_finished_line(&self) -> Option<String> {
        let mut finished = guard(&self.0.finished);
        match finished.as_mut() {
            Some((sections, took, announced)) if !*announced => {
                *announced = true;
                Some(rebuilt_line(*sections, *took))
            }
            _ => None,
        }
    }

    /// The announcement `take_finished_line` would return, without consuming it.
    pub fn peek_finished_line(&self) -> Option<String> {
        match &*guard(&self.0.finished) {
            Some((sections, took, false)) => Some(rebuilt_line(*sections, *took)),
            _ => None,
        }
    }

    pub fn report(&self) -> RebuildReport {
        let state = self.state();
        let started_at = match self.0.started_unix.load(Ordering::Relaxed) {
            0 => None,
            n => Some(n),
        };
        let finished = guard(&self.0.finished).is_some();
        match state {
            DocRebuildState::Running { sections, done, .. } => RebuildReport {
                state: "running",
                done,
                total: sections,
                started_at,
                eta_seconds: match self.progress().map(|p| p.eta) {
                    Some(Eta::Remaining(left)) => Some(left.as_secs()),
                    _ => None,
                },
                error: None,
            },
            DocRebuildState::Failed { reason } => RebuildReport {
                state: "failed",
                done: self.0.done.load(Ordering::Relaxed),
                total: 0,
                started_at,
                eta_seconds: None,
                error: Some(reason),
            },
            DocRebuildState::Idle => RebuildReport {
                state: if finished { "done" } else { "idle" },
                done: 0,
                total: 0,
                started_at,
                eta_seconds: None,
                error: None,
            },
        }
    }

    /// Becomes `Running` unless it already is; `false` then, and the caller starts nothing.
    fn claim(&self, sections: usize) -> bool {
        let mut state = guard(&self.0.state);
        if matches!(*state, DocRebuildState::Running { .. }) || self.0.worker.load(Ordering::SeqCst)
        {
            return false;
        }
        self.0.worker.store(true, Ordering::SeqCst);
        let now = Instant::now();
        *guard(&self.0.claimed) = (now, sections);
        self.0.done.store(0, Ordering::Relaxed);
        self.0.started_unix.store(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            Ordering::Relaxed,
        );
        let mut tracker = ProgressTracker::new(now);
        tracker.waiting(now);
        *guard(&self.0.tracker) = tracker;
        *guard(&self.0.finished) = None;
        *state = DocRebuildState::Running {
            started: now,
            sections,
            done: 0,
        };
        true
    }

    fn settle(&self, next: DocRebuildState) {
        *guard(&self.0.state) = next;
        self.0.changed.notify_all();
    }

    /// The worker is done for good (finished, or out of retries).
    fn retire(&self, last: DocRebuildState) {
        self.0.worker.store(false, Ordering::SeqCst);
        self.settle(last);
    }

    /// Running again after the wait for a retry.
    fn resume(&self) {
        let (started, sections) = *guard(&self.0.claimed);
        self.0.done.store(0, Ordering::Relaxed);
        guard(&self.0.tracker).waiting(Instant::now());
        self.settle(DocRebuildState::Running {
            started,
            sections,
            done: 0,
        });
    }

    /// A failure left in the state is forgotten once the table is in the current format again
    /// (another process, `scheherazade index`, finished the job).
    pub(super) fn forget_failure(&self) {
        let mut state = guard(&self.0.state);
        if matches!(*state, DocRebuildState::Failed { .. }) {
            *state = DocRebuildState::Idle;
        }
    }

    pub(super) fn is_running(&self) -> bool {
        matches!(*guard(&self.0.state), DocRebuildState::Running { .. })
    }
}

/// Why the document index cannot answer a search right now.
#[derive(Debug, Clone)]
pub enum DocIndexUnavailable {
    Rebuilding(ProgressView),
    Failed(String),
}

impl DocIndexUnavailable {
    /// The line without its `status: ` label.
    pub fn text(&self) -> String {
        match self {
            Self::Rebuilding(view) => view.text(),
            Self::Failed(reason) => failed_text(reason),
        }
    }

    pub fn status_line(&self) -> String {
        format!("status: {}", self.text())
    }

    /// For an answer with no room for the whole line.
    pub fn short_status_line(&self) -> String {
        match self {
            Self::Rebuilding(view) => format!(
                "status: rebuilding the document index ({}%); document search is unavailable",
                view.percent()
            ),
            Self::Failed(_) => {
                "status: document index rebuild failed; run scheherazade index".to_string()
            }
        }
    }
}

impl std::fmt::Display for DocIndexUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

impl std::error::Error for DocIndexUnavailable {}

static REGISTRY: Mutex<Option<HashMap<PathBuf, DocRebuild>>> = Mutex::new(None);

pub(super) fn handle_for(path: &Path) -> DocRebuild {
    let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    guard(&REGISTRY)
        .get_or_insert_with(HashMap::new)
        .entry(key)
        .or_insert_with(DocRebuild::new)
        .clone()
}

static SINK: Mutex<Option<(Duration, ProgressSink)>> = Mutex::new(None);

/// Sends the status line of a rebuild that `Store::open` runs inline to `sink`, at most once per
/// `interval`, and a last line when it finishes (`scheherazade index` prints them to stderr).
pub fn set_progress_sink(interval: Duration, sink: ProgressSink) {
    *guard(&SINK) = Some((interval, sink));
}

/// Allows an action once per interval, counted from the start or the last time it was allowed.
pub struct Throttle {
    interval: Duration,
    last: Instant,
}

impl Throttle {
    pub fn new(interval: Duration, start: Instant) -> Self {
        Self {
            interval,
            last: start,
        }
    }

    pub fn due(&mut self, now: Instant) -> bool {
        if now.saturating_duration_since(self.last) < self.interval {
            return false;
        }
        self.last = now;
        true
    }
}

/// What the refill reports to and takes from its caller, row by row.
pub(super) struct Refill {
    shared: Arc<Mutex<ProgressTracker>>,
    handle: Option<DocRebuild>,
    hook: Option<RowHook>,
    log: Throttle,
    sink: Option<(Throttle, ProgressSink)>,
    last_batch: Instant,
    last_batch_rows: usize,
    sections: usize,
    /// Set when this refill committed the rebuild itself: how many sections, and how long.
    rebuilt: Option<(usize, Duration)>,
}

impl Refill {
    /// The refill of `Store::open`: progress lines only.
    pub(super) fn blocking() -> Self {
        Self::with(None, None, LOG_INTERVAL)
    }

    fn background(handle: DocRebuild, options: &RebuildOptions) -> Self {
        guard(&handle.0.tracker).waiting(Instant::now());
        Self::with(
            Some(handle),
            options.row_hook.clone(),
            options.progress_interval,
        )
    }

    fn with(handle: Option<DocRebuild>, hook: Option<RowHook>, log_interval: Duration) -> Self {
        let now = Instant::now();
        let shared = handle.as_ref().map_or_else(
            || Arc::new(Mutex::new(ProgressTracker::new(now))),
            |h| h.0.tracker.clone(),
        );
        let sink = if handle.is_none() {
            guard(&SINK)
                .clone()
                .map(|(interval, sink)| (Throttle::new(interval, now), sink))
        } else {
            None
        };
        Self {
            shared,
            handle,
            hook,
            log: Throttle::new(log_interval, now),
            sink,
            last_batch: now,
            last_batch_rows: 0,
            sections: 0,
            rebuilt: None,
        }
    }

    /// The lock is held and the work is being measured.
    pub(super) fn measuring(&mut self) {
        guard(&self.shared).measuring(Instant::now());
    }

    pub(super) fn started(&mut self, sections: usize, weight: u64) {
        let now = Instant::now();
        self.sections = sections;
        self.last_batch = now;
        self.last_batch_rows = 0;
        guard(&self.shared).begin(now, sections, weight);
        if let Some(handle) = &self.handle {
            handle.0.done.store(0, Ordering::Relaxed);
        }
    }

    /// Before row `done` (`done_weight` is the weight of the rows before it).
    pub(super) fn row(&mut self, done: usize, done_weight: u64) -> rusqlite::Result<()> {
        if let Some(handle) = &self.handle {
            handle.0.done.store(done, Ordering::Relaxed);
        }
        if let Some(hook) = &self.hook {
            hook(done).map_err(|msg| rusqlite::Error::ToSqlConversionFailure(msg.into()))?;
        }
        let now = Instant::now();
        if done - self.last_batch_rows >= BATCH_ROWS
            || now.saturating_duration_since(self.last_batch) >= BATCH_TIME
        {
            self.last_batch = now;
            self.last_batch_rows = done;
            let view = {
                let mut tracker = guard(&self.shared);
                tracker.record(now, done, done_weight);
                tracker.view(now)
            };
            if self.log.due(now) {
                tracing::warn!("{}", view.status_line());
            }
            if let Some((throttle, sink)) = &mut self.sink
                && throttle.due(now)
            {
                sink(&view.status_line());
            }
        }
        Ok(())
    }

    /// The transaction committed.
    pub(super) fn finished(&mut self, sections: usize, took: Duration) {
        self.rebuilt = Some((sections, took));
        if let Some((_, sink)) = &self.sink {
            sink(&rebuilt_line(sections, took));
        }
    }
}

impl super::Store {
    /// Like `open`, but a document index that needs its one-time rebuild is opened at once and
    /// rebuilt on a thread of its own (see the module docs). `doc_rebuild` says how far it is.
    pub fn open_deferred(path: &Path, options: RebuildOptions) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = rusqlite::Connection::open(path).map_err(|e| {
            anyhow::Error::new(e).context(format!("failed to open sqlite db at {}", path.display()))
        })?;
        let store = Self {
            conn,
            rebuild: Some(handle_for(path)),
            line_cache: Default::default(),
            bookkeeping_changes: Default::default(),
            pending_savings: None,
        };
        store.configure_pragmas()?;
        store.migrate()?;
        store.start_deferred_rebuild(path, options)?;
        Ok(store)
    }

    pub fn doc_rebuild(&self) -> Option<&DocRebuild> {
        self.rebuild.as_ref()
    }

    /// `true` while this process's rebuild holds the write lock: a bookkeeping write would wait
    /// behind it for nothing.
    pub fn rebuild_running(&self) -> bool {
        self.rebuild.as_ref().is_some_and(DocRebuild::is_running)
    }

    /// `Some` when a document search cannot be answered right now, with the reason.
    pub fn doc_index_unavailable(&self) -> Option<DocIndexUnavailable> {
        // A store with no handle (the read-only paths) is not part of a rebuild: it answers from
        // whatever table it finds, as DS9 documents.
        let handle = self.rebuild.as_ref()?;
        if let Some(view) = handle.progress() {
            return Some(DocIndexUnavailable::Rebuilding(view));
        }
        let DocRebuildState::Failed { reason } = handle.state() else {
            return None;
        };
        // The same rule that starts a rebuild: a failure is forgotten only when nothing is left to
        // rebuild. A question the connection cannot answer keeps the failure.
        let stale = super::docs::doc_fts_is_stale(&self.conn).unwrap_or(true);
        if stale {
            Some(DocIndexUnavailable::Failed(reason))
        } else {
            handle.forget_failure();
            None
        }
    }

    fn start_deferred_rebuild(&self, path: &Path, options: RebuildOptions) -> anyhow::Result<()> {
        let Some(handle) = self.rebuild.clone() else {
            return Ok(());
        };
        if !super::docs::doc_fts_is_stale(&self.conn)? {
            return Ok(());
        }
        let sections = usize::try_from(self.doc_section_count()?).unwrap_or(0);
        if sections == 0 {
            // A table with nothing in it is only stamped: no reason to defer.
            return super::docs::refill_stale_fts(&self.conn, &mut Refill::blocking());
        }
        if !handle.claim(sections) {
            return Ok(());
        }
        let path = path.to_path_buf();
        let worker = handle.clone();
        let spawned = std::thread::Builder::new()
            .name("sch-doc-rebuild".into())
            .spawn(move || run_background(&path, &worker, &options));
        if let Err(e) = spawned {
            handle.retire(DocRebuildState::Failed {
                reason: clean_reason(&format!("cannot start the rebuild thread: {e}")),
            });
        }
        Ok(())
    }
}

/// A reason as one short line: control characters (a newline, an escape) become spaces, runs of
/// spaces one space, and the text is cut at 300 characters.
fn clean_reason(raw: &str) -> String {
    const MAX_CHARS: usize = 300;
    const CUT: &str = "...";
    let mut out = String::new();
    let mut space = true;
    for c in raw.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if c == ' ' && space {
            continue;
        }
        space = c == ' ';
        out.push(c);
    }
    out.truncate(out.trim_end().len());
    if out.chars().count() > MAX_CHARS {
        let keep = out
            .char_indices()
            .nth(MAX_CHARS - CUT.len())
            .map_or(out.len(), |(i, _)| i);
        out.truncate(keep);
        out.push_str(CUT);
    }
    out
}

fn run_background(path: &Path, handle: &DocRebuild, options: &RebuildOptions) {
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut delays = options.retry_delays.iter();
        loop {
            match attempt(path, handle, options) {
                Ok(rebuilt) => return Ok(rebuilt),
                Err(e) => match delays.next() {
                    Some(delay) => {
                        let reason = clean_reason(&format!("{e:#}"));
                        tracing::warn!(
                            "document index rebuild failed ({reason}); trying again in {} s",
                            delay.as_secs()
                        );
                        // Failed to readers while it waits: no lock is held then, so the sync
                        // and the bookkeeping writes may go on.
                        handle.settle(DocRebuildState::Failed {
                            reason: format!("{reason}; trying again in {} s", delay.as_secs()),
                        });
                        std::thread::sleep(*delay);
                        handle.resume();
                    }
                    None => return Err(clean_reason(&format!("{e:#}"))),
                },
            }
        }
    }))
    .unwrap_or_else(|_| Err("the rebuild thread panicked".to_string()));
    match outcome {
        Ok(rebuilt) => {
            // Only a rebuild this process did is announced: another process may have done it.
            *guard(&handle.0.finished) = rebuilt.map(|(sections, took)| (sections, took, false));
            handle.retire(DocRebuildState::Idle);
        }
        Err(reason) => {
            tracing::warn!("document index rebuild failed: {reason}");
            handle.retire(DocRebuildState::Failed { reason });
        }
    }
}

/// One attempt, on a connection of its own; `Some` when it did the rebuild.
fn attempt(
    path: &Path,
    handle: &DocRebuild,
    options: &RebuildOptions,
) -> anyhow::Result<Option<(usize, Duration)>> {
    let conn = rusqlite::Connection::open(path)?;
    // The pragmas of the main connection that matter to a long refill: its page cache and its
    // temporary tables.
    conn.execute_batch(
        "PRAGMA busy_timeout = 1000;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -32000;",
    )?;
    let mut refill = Refill::background(handle.clone(), options);
    super::docs::refill_stale_fts(&conn, &mut refill)?;
    Ok(refill.rebuilt)
}

#[cfg(test)]
mod tests {
    use super::{about, clean_reason};
    use std::time::Duration;

    #[test]
    fn a_time_left_of_any_size_is_rounded_without_overflow() {
        assert_eq!(
            about(Duration::from_secs(u64::MAX)).split(' ').next(),
            Some("about")
        );
        assert_eq!(about(Duration::from_secs(59)), "about 59 s");
        assert_eq!(about(Duration::from_secs(120)), "about 2 min");
    }

    #[test]
    fn a_reason_loses_its_control_characters_and_is_cut_at_300_characters() {
        assert_eq!(clean_reason("a\n\n b\u{1b}[0m\tc  "), "a b [0m c");
        let long = "é".repeat(500);
        let cut = clean_reason(&long);
        assert_eq!(cut.chars().count(), 300);
        assert!(cut.ends_with("..."));
        assert_eq!(clean_reason(&"x".repeat(300)).chars().count(), 300);
    }
}
