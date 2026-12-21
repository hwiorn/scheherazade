//! Progress and ETA of the document-FTS rebuild, with the clock passed in: no test sleeps.

use super::doc_rebuild::{DocIndexUnavailable, Eta, ProgressTracker, rebuilt_line};
use std::time::{Duration, Instant};

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A tracker that has just begun a rebuild of `total` sections of one unit of work each.
fn started(t0: Instant, total: usize) -> ProgressTracker {
    let mut tracker = ProgressTracker::new(t0);
    tracker.begin(t0, total, total as u64);
    tracker
}

#[test]
fn nothing_is_estimated_before_two_seconds_and_two_percent() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 1000);
    tracker.record(t0 + secs(1), 100, 100);
    let early = tracker.view(t0 + secs(1));
    assert_eq!(early.eta(), &Eta::Estimating, "10% but only 1 s");
    assert!(
        early.status_line().contains("estimating..."),
        "{}",
        early.status_line()
    );

    tracker.record(t0 + secs(3), 10, 10);
    let few = tracker.view(t0 + secs(3));
    assert_eq!(few.eta(), &Eta::Estimating, "3 s but only 1%");

    let mut tracker = started(t0, 1000);
    tracker.record(t0 + secs(3), 20, 20);
    assert!(
        matches!(tracker.view(t0 + secs(3)).eta(), Eta::Remaining(_)),
        "2 s and 2% are enough"
    );
}

#[test]
fn a_steady_rate_gives_the_time_left_and_the_counts_in_the_status_line() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 1000);
    for s in 1..=4 {
        tracker.record(t0 + secs(s), (s * 100) as usize, s * 100);
    }
    let view = tracker.view(t0 + secs(4));
    assert_eq!(view.eta(), &Eta::Remaining(secs(6)));
    assert_eq!(
        view.status_line(),
        "status: rebuilding the document index (one time after an upgrade): 400 of 1,000 \
         sections (40%), 4 s elapsed, about 6 s left (estimate); document search is \
         unavailable until it finishes; code tools are unaffected"
    );
}

#[test]
fn a_burst_moves_the_estimate_less_than_the_burst_itself() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 100_000);
    for s in 1..=10 {
        tracker.record(t0 + secs(s), (s * 1000) as usize, s * 1000);
    }
    tracker.record(t0 + secs(11), 15_000, 15_000);
    let Eta::Remaining(left) = tracker.view(t0 + secs(11)).eta().clone() else {
        panic!("expected an estimate");
    };
    // 85,000 left at the smoothed 2,200/s is 38.6 s; the burst alone (5,000/s) would say 17 s and
    // ignoring it (1,000/s) 85 s.
    assert!(left >= secs(35) && left <= secs(42), "{left:?}");
}

#[test]
fn the_estimate_follows_the_work_not_the_row_count() {
    let t0 = Instant::now();
    // Two of 1000 sections hold 90% of the work: after them 2 rows are done, 90% of the weight.
    let mut tracker = ProgressTracker::new(t0);
    tracker.begin(t0, 1000, 10_000);
    tracker.record(t0 + secs(3), 2, 9000);
    let Eta::Remaining(left) = tracker.view(t0 + secs(3)).eta().clone() else {
        panic!("expected an estimate");
    };
    assert!(left <= secs(1), "the rest is 10% of the weight: {left:?}");
}

#[test]
fn a_rebuild_that_stops_moving_says_so_instead_of_a_stale_estimate() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 1000);
    for s in 1..=10 {
        tracker.record(t0 + secs(s), (s * 10) as usize, s * 10);
    }
    let view = tracker.view(t0 + secs(45));
    assert_eq!(view.eta(), &Eta::Stalled(secs(35)));
    let line = view.status_line();
    assert!(line.contains("no progress for 35 s"), "{line}");
    assert!(!line.contains("left"), "{line}");
    let at_edge = tracker.view(t0 + secs(40));
    assert!(
        matches!(at_edge.eta(), Eta::Remaining(_)),
        "30 s without progress is not yet a stall"
    );
}

#[test]
fn the_last_percent_says_finishing_and_an_estimate_is_never_zero() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 1000);
    tracker.record(t0 + secs(5), 990, 990);
    let view = tracker.view(t0 + secs(5));
    assert_eq!(view.eta(), &Eta::Finishing);
    assert!(view.status_line().contains("finishing..."));

    let mut tracker = started(t0, 100_000);
    tracker.record(t0 + secs(10), 98_000, 98_000);
    let Eta::Remaining(left) = tracker.view(t0 + secs(10)).eta().clone() else {
        panic!("expected an estimate");
    };
    assert!(left >= secs(1), "never zero while it runs: {left:?}");
}

#[test]
fn the_time_left_is_rounded_to_a_human_unit_and_labelled_an_estimate() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 100_000);
    tracker.record(t0 + secs(4), 4000, 4000);
    let line = tracker.view(t0 + secs(4)).status_line();
    assert!(line.contains("about 2 min left (estimate)"), "{line}");
    let mut tracker = started(t0, 100_000);
    tracker.record(t0 + secs(3600), 2000, 2000);
    let line = tracker.view(t0 + secs(3600)).status_line();
    assert!(line.contains("about 49 h left (estimate)"), "{line}");
}

#[test]
fn a_failure_and_a_finish_have_their_own_one_line_texts() {
    assert_eq!(
        DocIndexUnavailable::Failed("disk full".to_string()).status_line(),
        "status: document index rebuild failed: disk full; run scheherazade index"
    );
    assert_eq!(
        rebuilt_line(57_976, Duration::from_millis(61_300)),
        "status: document index rebuilt (57,976 sections in 61.3 s)"
    );
}

#[test]
fn waiting_for_a_lock_or_measuring_the_work_is_not_reported_as_no_progress() {
    let t0 = Instant::now();
    let mut tracker = ProgressTracker::new(t0);
    tracker.waiting(t0);
    let waiting = tracker.view(t0 + secs(300));
    assert_eq!(
        waiting.eta(),
        &Eta::Waiting,
        "five minutes of waiting is not a stall"
    );
    assert!(
        waiting
            .status_line()
            .contains("waiting for another process"),
        "{}",
        waiting.status_line()
    );
    assert!(!waiting.status_line().contains("no progress"));

    tracker.measuring(t0 + secs(300));
    let measuring = tracker.view(t0 + secs(400));
    assert_eq!(measuring.eta(), &Eta::Measuring);
    assert!(measuring.status_line().contains("measuring the work"));

    tracker.begin(t0 + secs(400), 1000, 1000);
    assert_eq!(tracker.view(t0 + secs(401)).eta(), &Eta::Estimating);
    assert!(
        matches!(tracker.view(t0 + secs(450)).eta(), Eta::Stalled(_)),
        "a copy that stops moving is still a stall"
    );
}

#[test]
fn waiting_again_forgets_the_progress_of_the_attempt_before() {
    let t0 = Instant::now();
    let mut tracker = started(t0, 1000);
    tracker.record(t0 + secs(5), 600, 600);
    tracker.waiting(t0 + secs(6));
    let view = tracker.view(t0 + secs(7));
    assert_eq!(view.done_sections, 0);
    assert_eq!(view.percent(), 0);
    assert_eq!(
        view.elapsed,
        secs(7),
        "the elapsed time keeps counting from the first start"
    );
}

#[test]
fn an_estimate_of_any_size_is_rounded_without_overflow() {
    let t0 = Instant::now();
    let mut tracker = started(t0, usize::MAX / 2);
    tracker.record(t0 + secs(3), usize::MAX / 20, u64::MAX / 20);
    let line = tracker.view(t0 + secs(3)).status_line();
    assert!(line.contains("left (estimate)"), "{line}");
}
