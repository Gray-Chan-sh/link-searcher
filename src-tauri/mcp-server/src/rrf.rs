use std::collections::HashMap;

use crate::api::SearchHit;

pub const RRF_K: f64 = 60.0;

#[derive(Debug, Clone)]
pub struct MergedHit {
    pub hit: SearchHit,
    pub rrf: f64,
    pub best_rank: usize,
    /// Which sub-queries matched (the query strings themselves).
    pub matched_queries: Vec<String>,
}

/// Reciprocal Rank Fusion over already-ranked lists.
///
/// Raw BM25 scores are not comparable across different queries; only ranks are.
pub fn merge(ranked: &[(String, Vec<SearchHit>)]) -> Vec<MergedHit> {
    let mut order: Vec<String> = Vec::new();
    let mut acc: HashMap<String, MergedHit> = HashMap::new();

    for (query, hits) in ranked {
        for (idx, hit) in hits.iter().enumerate() {
            let rank = idx + 1;
            let entry = acc.entry(hit.file_id.clone()).or_insert_with(|| {
                order.push(hit.file_id.clone());
                MergedHit {
                    hit: hit.clone(),
                    rrf: 0.0,
                    best_rank: rank,
                    matched_queries: Vec::new(),
                }
            });
            entry.rrf += 1.0 / (RRF_K + rank as f64);
            entry.best_rank = entry.best_rank.min(rank);
            if !entry.matched_queries.iter().any(|q| q == query) {
                entry.matched_queries.push(query.clone());
            }
        }
    }

    let mut merged: Vec<MergedHit> = order
        .into_iter()
        .filter_map(|id| acc.remove(&id))
        .collect();
    merged.sort_by(|a, b| {
        b.rrf
            .partial_cmp(&a.rrf)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.best_rank.cmp(&b.best_rank))
            .then_with(|| a.hit.path.cmp(&b.hit.path))
    });
    merged
}

#[cfg(test)]
mod tests {
    use super::merge;
    use crate::api::SearchHit;

    fn hit(id: &str) -> SearchHit {
        SearchHit {
            file_id: id.to_string(),
            file_name: id.to_string(),
            file_ext: "pdf".into(),
            path: id.to_string(),
            snippet: String::new(),
            score: 1.0,
            mtime: 0,
            file_size: 0,
            duplicate_count: 0,
            duplicate_paths: vec![],
        }
    }

    #[test]
    fn documents_in_multiple_queries_rank_higher() {
        let a = vec![hit("a"), hit("b")];
        let b = vec![hit("b"), hit("c")];
        let merged = merge(&[("q1".into(), a), ("q2".into(), b)]);
        assert_eq!(merged[0].hit.file_id, "b");
        assert_eq!(merged[0].matched_queries.len(), 2);
        assert_eq!(merged.len(), 3);
    }

    #[test]
    fn dedupe_keeps_single_entry() {
        let merged = merge(&[("q1".into(), vec![hit("a"), hit("a")])]);
        assert_eq!(merged.len(), 1);
    }
}
