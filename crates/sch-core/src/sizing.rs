//! Indexing worker sizing from the real CPU and memory budget of the process.
//!
//! The decision is pure: every kernel file is read through an injectable filesystem root so
//! the cgroup v2 / v1 and `/proc/meminfo` branches are unit-testable with fake files.
//! The approach follows codegraph's pool sizing (`src/resolution/resolver-pool.ts`
//! `resolvePoolSize`, `src/resolution/memory-budget.ts` `cgroupMemoryAvailable`): the CPU term
//! and the memory term are computed independently and the smaller one wins, reclaimable page
//! cache (`inactive_file`) is credited back to the cgroup headroom, and an explicit env value
//! overrides the computation.

use std::fs;
use std::path::Path;

/// Memory one parse worker is assumed to hold (file bytes, syntax tree, extracted records).
/// codegraph floors its per-worker estimate at the same 256 MiB (`resolver-pool.ts:219`).
const WORKER_BYTES: u64 = 256 * 1024 * 1024;
/// Share of the available memory the workers may use; the rest stays for the main thread and
/// the SQLite connection (`resolver-pool.ts:220`, 30% reserved).
const MEMORY_SHARE_PERCENT: u64 = 70;
/// Largest explicit thread count accepted from the environment (`resolver-pool.ts:205`).
const MAX_EXPLICIT_THREADS: usize = 16;
/// Default ceiling for indexing workers: the machine is shared, and measured peak RSS grows with
/// the thread count (4 threads ~313 MB vs 16 threads ~530 MB on a 3,000-file repo).
pub const DEFAULT_MAX_THREADS: usize = 4;
/// cgroup v1 reports "no limit" as a value near `PAGE_COUNTER_MAX`
/// (`memory-budget.ts:71`).
const V1_UNLIMITED_FLOOR: u64 = 1 << 60;

/// What the process may really use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Resources {
    /// CPUs the process can run on: the cgroup quota when set, never above the cpuset count.
    pub cpus: usize,
    /// Memory that can still be allocated: `MemAvailable`, lowered to the cgroup headroom.
    pub mem_available: Option<u64>,
}

/// `cpu.max` (cgroup v2): `"<quota> <period>"` or `"max <period>"`.
pub fn parse_cpu_max(raw: &str) -> Option<f64> {
    let mut parts = raw.split_whitespace();
    let quota: u64 = parts.next()?.parse().ok()?;
    let period: u64 = parts.next()?.parse().ok()?;
    (period > 0 && quota > 0).then_some(quota as f64 / period as f64)
}

/// `cpu.cfs_quota_us` / `cpu.cfs_period_us` (cgroup v1); a quota of `-1` means unlimited.
pub fn parse_cpu_quota_v1(quota: &str, period: &str) -> Option<f64> {
    let quota: i64 = quota.trim().parse().ok()?;
    let period: i64 = period.trim().parse().ok()?;
    (quota > 0 && period > 0).then_some(quota as f64 / period as f64)
}

/// A cgroup byte value; `max` and garbage are "no value".
pub fn parse_cgroup_bytes(raw: &str) -> Option<u64> {
    raw.trim().parse().ok()
}

/// `MemAvailable` of `/proc/meminfo`, in bytes.
pub fn parse_mem_available(meminfo: &str) -> Option<u64> {
    let line = meminfo.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

/// `inactive_file` of a cgroup `memory.stat`: page cache the kernel reclaims on demand.
pub fn parse_inactive_file(stat: &str) -> u64 {
    stat.lines()
        .find_map(|l| l.strip_prefix("inactive_file "))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0)
}

fn read(root: &Path, rel: &str) -> Option<String> {
    fs::read_to_string(root.join(rel.trim_start_matches('/'))).ok()
}

/// CPU limit of the cgroup (v2 first, then v1), or `None` when uncontained.
pub fn cgroup_cpu_limit(root: &Path) -> Option<f64> {
    if let Some(raw) = read(root, "sys/fs/cgroup/cpu.max") {
        return parse_cpu_max(&raw);
    }
    let quota = read(root, "sys/fs/cgroup/cpu/cpu.cfs_quota_us")?;
    let period = read(root, "sys/fs/cgroup/cpu/cpu.cfs_period_us")?;
    parse_cpu_quota_v1(&quota, &period)
}

/// Headroom under the cgroup memory limit (v2 first, then v1), or `None` when uncontained.
/// Reclaimable page cache is credited back, as `docker stats` does.
pub fn cgroup_memory_available(root: &Path) -> Option<u64> {
    let headroom = |limit: u64, usage: Option<String>, stat: Option<String>| {
        let usage = usage.and_then(|u| parse_cgroup_bytes(&u)).unwrap_or(0);
        let reclaimable = stat.map(|s| parse_inactive_file(&s)).unwrap_or(0);
        limit.saturating_sub(usage.saturating_sub(reclaimable))
    };
    if let Some(limit) = read(root, "sys/fs/cgroup/memory.max").and_then(|l| parse_cgroup_bytes(&l))
    {
        return Some(headroom(
            limit,
            read(root, "sys/fs/cgroup/memory.current"),
            read(root, "sys/fs/cgroup/memory.stat"),
        ));
    }
    let limit = read(root, "sys/fs/cgroup/memory/memory.limit_in_bytes")
        .and_then(|l| parse_cgroup_bytes(&l))
        .filter(|l| *l < V1_UNLIMITED_FLOOR)?;
    Some(headroom(
        limit,
        read(root, "sys/fs/cgroup/memory/memory.usage_in_bytes"),
        read(root, "sys/fs/cgroup/memory/memory.stat"),
    ))
}

/// The process budget read under `root` (`/` in production). `parallelism` is
/// `std::thread::available_parallelism()` and already honours the cpuset.
pub fn resources_from(root: &Path, parallelism: usize) -> Resources {
    let parallelism = parallelism.max(1);
    let cpus = cgroup_cpu_limit(root)
        .map(|limit| (limit.ceil() as usize).max(1).min(parallelism))
        .unwrap_or(parallelism);
    let host = read(root, "proc/meminfo").and_then(|m| parse_mem_available(&m));
    let mem_available = match (host, cgroup_memory_available(root)) {
        (Some(h), Some(c)) => Some(h.min(c)),
        (h, c) => h.or(c),
    };
    Resources {
        cpus,
        mem_available,
    }
}

/// The budget of the running process.
pub fn current_resources() -> Resources {
    let parallelism = std::thread::available_parallelism().map_or(1, |n| n.get());
    resources_from(Path::new("/"), parallelism)
}

/// Parse count for `SCHEHERAZADE_INDEX_THREADS`: a positive integer, capped; `0` means one.
fn explicit_threads(raw: &str) -> Option<usize> {
    let n: usize = raw.trim().parse().ok()?;
    Some(n.clamp(1, MAX_EXPLICIT_THREADS))
}

/// Number of indexing workers. An explicit valid override wins outright. Otherwise the smallest
/// of half the CPUs (the machine is shared with the editor and other agents), `DEFAULT_MAX_THREADS`
/// and what the available memory carries; always at least one.
pub fn index_threads(res: &Resources, explicit: Option<&str>) -> usize {
    if let Some(n) = explicit.and_then(explicit_threads) {
        return n;
    }
    let cpu_cap = (res.cpus / 2).clamp(1, DEFAULT_MAX_THREADS);
    let mem_cap = res.mem_available.map_or(usize::MAX, |m| {
        (m / 100 * MEMORY_SHARE_PERCENT / WORKER_BYTES) as usize
    });
    cpu_cap.min(mem_cap).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        dir
    }

    #[test]
    fn cpu_max_v2_gives_the_quota_in_cpus() {
        assert_eq!(parse_cpu_max("200000 100000\n"), Some(2.0));
        assert_eq!(parse_cpu_max("50000 100000"), Some(0.5));
        assert_eq!(parse_cpu_max("max 100000"), None);
        assert_eq!(parse_cpu_max("garbage"), None);
    }

    #[test]
    fn cpu_quota_v1_treats_minus_one_as_unlimited() {
        assert_eq!(parse_cpu_quota_v1("150000\n", "100000\n"), Some(1.5));
        assert_eq!(parse_cpu_quota_v1("-1", "100000"), None);
    }

    #[test]
    fn meminfo_reports_mem_available_in_bytes() {
        let meminfo =
            "MemTotal:       16000000 kB\nMemFree:  100 kB\nMemAvailable:    8000000 kB\n";
        assert_eq!(parse_mem_available(meminfo), Some(8_000_000 * 1024));
        assert_eq!(parse_mem_available("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn cgroup_v2_cpu_quota_lowers_the_cpu_count() {
        let root = fake(&[("sys/fs/cgroup/cpu.max", "200000 100000\n")]);
        assert_eq!(resources_from(root.path(), 16).cpus, 2);
    }

    #[test]
    fn cgroup_v2_quota_never_exceeds_the_cpuset() {
        let root = fake(&[("sys/fs/cgroup/cpu.max", "800000 100000\n")]);
        assert_eq!(resources_from(root.path(), 4).cpus, 4);
    }

    #[test]
    fn fractional_quota_rounds_up_to_one_cpu() {
        let root = fake(&[("sys/fs/cgroup/cpu.max", "50000 100000\n")]);
        assert_eq!(resources_from(root.path(), 8).cpus, 1);
    }

    #[test]
    fn cgroup_v1_files_are_used_when_v2_is_absent() {
        let root = fake(&[
            ("sys/fs/cgroup/cpu/cpu.cfs_quota_us", "300000\n"),
            ("sys/fs/cgroup/cpu/cpu.cfs_period_us", "100000\n"),
        ]);
        assert_eq!(resources_from(root.path(), 16).cpus, 3);
    }

    #[test]
    fn missing_cgroup_files_fall_back_to_parallelism() {
        let root = fake(&[]);
        let res = resources_from(root.path(), 6);
        assert_eq!(
            res,
            Resources {
                cpus: 6,
                mem_available: None
            }
        );
    }

    #[test]
    fn cgroup_v2_memory_headroom_credits_reclaimable_cache() {
        let root = fake(&[
            ("sys/fs/cgroup/memory.max", "6000000000\n"),
            ("sys/fs/cgroup/memory.current", "5900000000\n"),
            (
                "sys/fs/cgroup/memory.stat",
                "anon 1\ninactive_file 5000000000\n",
            ),
        ]);
        // 5.9GB used, of which 5GB is reclaimable cache: 6.0 - 0.9 = 5.1GB headroom.
        assert_eq!(cgroup_memory_available(root.path()), Some(5_100_000_000));
    }

    #[test]
    fn cgroup_memory_max_keyword_means_uncontained() {
        let root = fake(&[("sys/fs/cgroup/memory.max", "max\n")]);
        assert_eq!(cgroup_memory_available(root.path()), None);
    }

    #[test]
    fn cgroup_v1_unlimited_sentinel_means_uncontained() {
        let root = fake(&[(
            "sys/fs/cgroup/memory/memory.limit_in_bytes",
            "9223372036854771712\n",
        )]);
        assert_eq!(cgroup_memory_available(root.path()), None);
    }

    #[test]
    fn available_memory_is_the_smaller_of_host_and_cgroup() {
        let root = fake(&[
            ("proc/meminfo", "MemAvailable: 8000000 kB\n"),
            ("sys/fs/cgroup/memory.max", "1073741824\n"),
        ]);
        assert_eq!(
            resources_from(root.path(), 4).mem_available,
            Some(1_073_741_824)
        );
    }

    fn gib(n: u64) -> Option<u64> {
        Some(n * 1024 * 1024 * 1024)
    }

    #[test]
    fn default_uses_at_most_half_the_cpus() {
        let res = Resources {
            cpus: 8,
            mem_available: gib(64),
        };
        assert_eq!(index_threads(&res, None), 4);
        let one = Resources {
            cpus: 1,
            mem_available: gib(64),
        };
        assert_eq!(index_threads(&one, None), 1);
    }

    #[test]
    fn default_never_exceeds_four_workers_even_on_a_big_host() {
        let res = Resources {
            cpus: 64,
            mem_available: gib(256),
        };
        assert_eq!(index_threads(&res, None), DEFAULT_MAX_THREADS);
        assert_eq!(DEFAULT_MAX_THREADS, 4);
        assert_eq!(
            index_threads(&res, Some("8")),
            8,
            "an explicit override still wins"
        );
    }

    #[test]
    fn memory_caps_the_thread_count() {
        // 1 GiB * 70% / 256 MiB = 2 workers although 16 cpus would allow 8.
        let res = Resources {
            cpus: 16,
            mem_available: gib(1),
        };
        assert_eq!(index_threads(&res, None), 2);
    }

    #[test]
    fn starved_memory_still_leaves_one_worker() {
        let res = Resources {
            cpus: 16,
            mem_available: Some(10 * 1024 * 1024),
        };
        assert_eq!(index_threads(&res, None), 1);
    }

    #[test]
    fn explicit_override_beats_the_computed_size() {
        let res = Resources {
            cpus: 8,
            mem_available: gib(1),
        };
        assert_eq!(index_threads(&res, Some("6")), 6);
        assert_eq!(index_threads(&res, Some("0")), 1);
        assert_eq!(index_threads(&res, Some("999")), MAX_EXPLICIT_THREADS);
    }

    #[test]
    fn unparsable_override_is_ignored() {
        let res = Resources {
            cpus: 8,
            mem_available: gib(64),
        };
        assert_eq!(index_threads(&res, Some("many")), 4);
    }
}
