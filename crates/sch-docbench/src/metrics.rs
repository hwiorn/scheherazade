//! Ranking metrics for one query with binary relevance judgments.
//!
//! Definitions (all use the first `k` entries of the ranking; a relevant id counts once, at its
//! first position):
//! - reciprocal rank@k: 1 / rank of the first relevant id, 0 when none is in the top k (the MS MARCO
//!   MRR@10 definition; the mean over queries is MRR@k).
//! - nDCG@k with binary gain: DCG = sum over ranks i of rel_i / log2(i + 1); the ideal DCG places
//!   min(|R|, k) relevant ids first (trec_eval `ndcg_cut`, which MIRACL and BEIR report through
//!   pytrec_eval).
//! - recall@k: |relevant ids in the top k| / |R| (MIRACL reports Recall@100).

use std::collections::HashSet;

fn first_hits(ranked: &[String], rel: &HashSet<String>, k: usize) -> Vec<usize> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut hits = Vec::new();
    for (i, id) in ranked.iter().take(k).enumerate() {
        if rel.contains(id) && seen.insert(id.as_str()) {
            hits.push(i + 1);
        }
    }
    hits
}

pub fn reciprocal_rank_at(ranked: &[String], rel: &HashSet<String>, k: usize) -> f64 {
    first_hits(ranked, rel, k)
        .first()
        .map_or(0.0, |&r| 1.0 / r as f64)
}

pub fn ndcg_at(ranked: &[String], rel: &HashSet<String>, k: usize) -> f64 {
    let dcg: f64 = first_hits(ranked, rel, k)
        .iter()
        .map(|&r| 1.0 / ((r + 1) as f64).log2())
        .sum();
    let ideal: f64 = (1..=rel.len().min(k))
        .map(|r| 1.0 / ((r + 1) as f64).log2())
        .sum();
    if ideal == 0.0 { 0.0 } else { dcg / ideal }
}

pub fn recall_at(ranked: &[String], rel: &HashSet<String>, k: usize) -> f64 {
    if rel.is_empty() {
        return 0.0;
    }
    first_hits(ranked, rel, k).len() as f64 / rel.len() as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn rel(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }
    fn ranked(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }
    fn close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    #[test]
    fn mrr_is_reciprocal_rank_of_first_relevant_within_cutoff() {
        let r = rel(&["b", "d"]);
        close(
            reciprocal_rank_at(&ranked(&["a", "b", "c", "d"]), &r, 10),
            0.5,
        );
        close(reciprocal_rank_at(&ranked(&["b", "a"]), &r, 10), 1.0);
        close(reciprocal_rank_at(&ranked(&["a", "c"]), &r, 10), 0.0);
    }

    #[test]
    fn mrr_ignores_a_relevant_passage_below_the_cutoff() {
        let mut list: Vec<String> = (0..10).map(|i| format!("x{i}")).collect();
        list.push("b".into());
        close(reciprocal_rank_at(&list, &rel(&["b"]), 10), 0.0);
        close(reciprocal_rank_at(&list, &rel(&["b"]), 11), 1.0 / 11.0);
    }

    #[test]
    fn ndcg_matches_hand_computed_binary_gain() {
        // relevant at ranks 2 and 4, |R| = 2:
        // DCG = 1/log2(3) + 1/log2(5) = 1.0616063116, IDCG = 1/log2(2) + 1/log2(3) = 1.6309297536.
        let v = ndcg_at(&ranked(&["a", "b", "c", "d"]), &rel(&["b", "d"]), 10);
        assert!((v - 0.6509209298).abs() < 1e-9, "{v}");
    }

    #[test]
    fn ndcg_is_one_for_a_perfect_ranking_and_zero_when_nothing_is_found() {
        close(
            ndcg_at(&ranked(&["b", "d", "a"]), &rel(&["b", "d"]), 10),
            1.0,
        );
        close(ndcg_at(&ranked(&["a", "c"]), &rel(&["b", "d"]), 10), 0.0);
    }

    #[test]
    fn ndcg_ideal_is_capped_at_the_cutoff() {
        // 12 relevant passages, the top 10 all relevant: ideal also holds only 10 gains.
        let ids: Vec<String> = (0..12).map(|i| format!("r{i}")).collect();
        let r: HashSet<String> = ids.iter().cloned().collect();
        close(ndcg_at(&ids, &r, 10), 1.0);
    }

    #[test]
    fn ndcg_ignores_relevant_passages_below_the_cutoff() {
        // relevant at rank 1 and rank 11; |R| = 2 so IDCG = 1/log2(2) + 1/log2(3).
        let mut list = vec!["b".to_string()];
        list.extend((0..9).map(|i| format!("x{i}")));
        list.push("d".into());
        let v = ndcg_at(&list, &rel(&["b", "d"]), 10);
        close(v, 1.0 / (1.0 + 1.0 / 3f64.log2()));
    }

    #[test]
    fn recall_counts_the_share_of_relevant_passages_in_the_top_k() {
        let r = rel(&["a", "b", "c"]);
        let list = ranked(&["a", "x", "b", "y", "c"]);
        close(recall_at(&list, &r, 3), 2.0 / 3.0);
        close(recall_at(&list, &r, 5), 1.0);
        close(recall_at(&list, &r, 1), 1.0 / 3.0);
    }

    #[test]
    fn duplicate_ids_in_a_ranking_count_once() {
        let r = rel(&["a"]);
        close(recall_at(&ranked(&["a", "a", "a"]), &r, 10), 1.0);
        close(ndcg_at(&ranked(&["a", "a"]), &r, 10), 1.0);
    }
}
