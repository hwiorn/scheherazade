//! CPU time of the calling thread, so timings stay meaningful on a busy shared host where wall-clock
//! time mostly measures scheduler contention.

fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec and CLOCK_THREAD_CPUTIME_ID is supported on Linux.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    assert_eq!(rc, 0, "clock_gettime(CLOCK_THREAD_CPUTIME_ID) failed");
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

pub struct CpuTimer(u64);

impl CpuTimer {
    pub fn start() -> Self {
        Self(thread_cpu_ns())
    }

    pub fn elapsed_ms(&self) -> f64 {
        (thread_cpu_ns() - self.0) as f64 / 1e6
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn cpu_time_grows_while_computing_but_not_while_sleeping() {
        let t = CpuTimer::start();
        let spin = Instant::now();
        let mut x = 0u64;
        while spin.elapsed() < Duration::from_millis(40) {
            x = x.wrapping_add(1);
        }
        std::hint::black_box(x);
        let busy = t.elapsed_ms();
        assert!(busy >= 20.0, "busy loop measured only {busy} ms of CPU");

        let t = CpuTimer::start();
        std::thread::sleep(Duration::from_millis(60));
        let idle = t.elapsed_ms();
        assert!(idle < 15.0, "sleeping measured {idle} ms of CPU");
    }
}
