//! Paired bootstrap over per-query metric values (percentile interval, 95%).

#[derive(Debug, Clone, Copy)]
pub struct Interval {
    pub mean: f64,
    pub lo: f64,
    pub hi: f64,
}

pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        0.0
    } else {
        xs.iter().sum::<f64>() / xs.len() as f64
    }
}

/// SplitMix64: a small deterministic generator, enough for resampling indices.
pub struct Rng(pub u64);

impl Rng {
    #[allow(clippy::should_implement_trait)]
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        // Lemire's multiply-shift range reduction; the bias is below 2^-32 for the sizes used here.
        (((self.next() >> 32) * n as u64) >> 32) as usize
    }
}

fn percentile_interval(mean: f64, mut samples: Vec<f64>) -> Interval {
    samples.sort_by(|a, b| a.total_cmp(b));
    let at = |p: f64| samples[((samples.len() - 1) as f64 * p).round() as usize];
    Interval {
        mean,
        lo: at(0.025),
        hi: at(0.975),
    }
}

/// Bootstrap CI of the mean of `xs`: resample queries with replacement `iters` times.
pub fn bootstrap_mean_ci(xs: &[f64], iters: usize, seed: u64) -> Interval {
    resampled(xs.len(), iters, seed, mean(xs), |idx| {
        idx.iter().map(|&i| xs[i]).sum::<f64>() / idx.len() as f64
    })
}

/// Paired bootstrap of mean(b) - mean(a): the same resampled queries are used for both systems.
pub fn paired_bootstrap_diff(a: &[f64], b: &[f64], iters: usize, seed: u64) -> Interval {
    assert_eq!(
        a.len(),
        b.len(),
        "paired samples must cover the same queries"
    );
    resampled(a.len(), iters, seed, mean(b) - mean(a), |idx| {
        idx.iter().map(|&i| b[i] - a[i]).sum::<f64>() / idx.len() as f64
    })
}

fn resampled(
    n: usize,
    iters: usize,
    seed: u64,
    point: f64,
    stat: impl Fn(&[usize]) -> f64,
) -> Interval {
    if n == 0 {
        return Interval {
            mean: 0.0,
            lo: 0.0,
            hi: 0.0,
        };
    }
    let mut rng = Rng(seed);
    let mut idx = vec![0usize; n];
    let samples = (0..iters)
        .map(|_| {
            for slot in idx.iter_mut() {
                *slot = rng.below(n);
            }
            stat(&idx)
        })
        .collect();
    percentile_interval(point, samples)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mean_of_values() {
        assert!((mean(&[1.0, 2.0, 6.0]) - 3.0).abs() < 1e-12);
        assert_eq!(mean(&[]), 0.0);
    }

    #[test]
    fn a_constant_paired_difference_gives_a_degenerate_interval() {
        let a = vec![0.2; 50];
        let b = vec![0.5; 50];
        let d = paired_bootstrap_diff(&a, &b, 1000, 7);
        assert!((d.mean - 0.3).abs() < 1e-12);
        assert!((d.lo - 0.3).abs() < 1e-12 && (d.hi - 0.3).abs() < 1e-12);
    }

    #[test]
    fn identical_systems_have_a_zero_difference_interval() {
        let a: Vec<f64> = (0..40).map(|i| (i % 7) as f64 / 7.0).collect();
        let d = paired_bootstrap_diff(&a, &a, 1000, 7);
        assert_eq!((d.mean, d.lo, d.hi), (0.0, 0.0, 0.0));
    }

    #[test]
    fn a_clear_improvement_excludes_zero_and_noise_includes_it() {
        let a: Vec<f64> = (0..200).map(|i| ((i * 37) % 10) as f64 / 10.0).collect();
        let better: Vec<f64> = a.iter().map(|x| x + 0.2).collect();
        let d = paired_bootstrap_diff(&a, &better, 2000, 3);
        assert!(d.lo > 0.0, "{d:?}");
        // Alternating +0.3/-0.3 differences average to zero: the interval must straddle it.
        let noisy: Vec<f64> = a
            .iter()
            .enumerate()
            .map(|(i, x)| if i % 2 == 0 { x + 0.3 } else { x - 0.3 })
            .collect();
        let n = paired_bootstrap_diff(&a, &noisy, 2000, 3);
        assert!(n.lo < 0.0 && n.hi > 0.0, "{n:?}");
    }

    #[test]
    fn the_interval_is_deterministic_for_a_seed_and_brackets_the_mean() {
        let a: Vec<f64> = (0..100).map(|i| ((i * 13) % 11) as f64 / 11.0).collect();
        let x = bootstrap_mean_ci(&a, 1000, 11);
        let y = bootstrap_mean_ci(&a, 1000, 11);
        assert_eq!((x.lo, x.hi), (y.lo, y.hi));
        assert!(x.lo <= x.mean && x.mean <= x.hi);
        assert!(x.hi - x.lo > 0.0);
    }

    #[test]
    fn the_ci_of_a_mean_matches_the_normal_approximation_roughly() {
        // 100 values, 50 ones and 50 zeros: sd = 0.5, se = 0.05, 95% half-width ~ 0.098.
        let a: Vec<f64> = (0..100).map(|i| (i % 2) as f64).collect();
        let c = bootstrap_mean_ci(&a, 4000, 5);
        assert!((c.mean - 0.5).abs() < 1e-12);
        assert!((c.hi - c.lo - 0.196).abs() < 0.03, "{c:?}");
    }
}
