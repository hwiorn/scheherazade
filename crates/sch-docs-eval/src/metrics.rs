//! Retrieval metrics and a deterministic paired bootstrap (ported from sch-embed `eval/metrics.rs`).

/// 1-based rank of the first id in `gold` within `list`.
pub fn rank_of(list: &[i64], gold: &[i64]) -> Option<usize> {
    list.iter().position(|id| gold.contains(id)).map(|p| p + 1)
}

pub fn recall_at_10(rank: Option<usize>) -> f64 {
    rank.is_some_and(|r| r <= 10) as u8 as f64
}

pub fn ndcg_at_10(rank: Option<usize>) -> f64 {
    match rank {
        Some(r) if r <= 10 => 1.0 / ((r as f64) + 1.0).log2(),
        _ => 0.0,
    }
}

pub fn mean(xs: &[f64]) -> f64 {
    if xs.is_empty() {
        0.0
    } else {
        xs.iter().sum::<f64>() / xs.len() as f64
    }
}

/// Mean of `b - a` over paired samples with a 95% bootstrap interval: `(mean, lo, hi)`.
pub fn bootstrap_mean_diff(a: &[f64], b: &[f64], iters: usize, seed: u64) -> (f64, f64, f64) {
    assert_eq!(a.len(), b.len());
    let diffs: Vec<f64> = a.iter().zip(b).map(|(x, y)| y - x).collect();
    if diffs.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mut state = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let mut means = Vec::with_capacity(iters);
    for _ in 0..iters {
        let mut sum = 0.0;
        for _ in 0..diffs.len() {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            sum += diffs[(state >> 33) as usize % diffs.len()];
        }
        means.push(sum / diffs.len() as f64);
    }
    means.sort_by(|x, y| x.total_cmp(y));
    let lo = means[((iters as f64) * 0.025) as usize];
    let hi = means[(((iters as f64) * 0.975) as usize).min(iters - 1)];
    (mean(&diffs), lo, hi)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_and_ndcg_follow_the_definitions() {
        assert_eq!(rank_of(&[4, 5, 6], &[6]), Some(3));
        assert_eq!(rank_of(&[4], &[9]), None);
        assert_eq!(recall_at_10(Some(10)), 1.0);
        assert_eq!(recall_at_10(Some(11)), 0.0);
        assert!((ndcg_at_10(Some(1)) - 1.0).abs() < 1e-12);
        assert!((ndcg_at_10(Some(3)) - 0.5).abs() < 1e-12);
        assert_eq!(ndcg_at_10(None), 0.0);
    }

    #[test]
    fn the_bootstrap_interval_brackets_a_clear_improvement_and_is_deterministic() {
        let a = vec![0.0; 40];
        let b = vec![1.0; 40];
        let (m, lo, hi) = bootstrap_mean_diff(&a, &b, 500, 7);
        assert_eq!((m, lo, hi), (1.0, 1.0, 1.0));
        let c: Vec<f64> = (0..40).map(|i| (i % 2) as f64).collect();
        assert_eq!(
            bootstrap_mean_diff(&a, &c, 500, 7),
            bootstrap_mean_diff(&a, &c, 500, 7)
        );
        let (m2, lo2, hi2) = bootstrap_mean_diff(&a, &c, 500, 7);
        assert!(lo2 < m2 && m2 < hi2);
    }
}
