//! Reciprocal-rank fusion (ported from sch-embed `rrf.rs`): score = sum 1/(k + rank).

use std::collections::HashMap;

pub const RRF_K: f64 = 60.0;

/// Fuse best-first id lists; ties break toward the smaller id for determinism.
pub fn rrf_fuse(lists: &[&[i64]], k: f64) -> Vec<i64> {
    let mut score: HashMap<i64, f64> = HashMap::new();
    for list in lists {
        let mut seen = std::collections::HashSet::new();
        for (rank, id) in list.iter().enumerate() {
            if seen.insert(*id) {
                *score.entry(*id).or_default() += 1.0 / (k + rank as f64 + 1.0);
            }
        }
    }
    let mut ranked: Vec<(i64, f64)> = score.into_iter().collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    ranked.into_iter().map(|(id, _)| id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_ranked_well_in_both_lists_wins() {
        let fused = rrf_fuse(&[&[1, 2, 3], &[3, 2, 9]], RRF_K);
        // 3: 1/63 + 1/61 = 0.032266 beats 2: 2/62 = 0.032258 and 1: 1/61.
        assert_eq!(fused[0], 3);
        assert_eq!(fused.len(), 4);
    }

    #[test]
    fn duplicates_within_a_list_count_once_and_ties_prefer_smaller_ids() {
        let fused = rrf_fuse(&[&[5, 5, 5], &[7]], RRF_K);
        assert_eq!(fused, vec![5, 7]);
        let tie = rrf_fuse(&[&[8], &[4]], RRF_K);
        assert_eq!(tie, vec![4, 8]);
    }
}
