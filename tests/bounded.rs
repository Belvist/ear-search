use ear_search::document::{AttributeValue, Document};
use ear_search::execution::daat::{search_bounded_with_stats, search_daat, DaatMode};
use ear_search::index::ranges::RangeIndex;
use ear_search::index::Index;
use std::collections::HashSet;

fn doc(id: u64, text: &str) -> Document {
    Document {
        id,
        title: text.to_string(),
        sku: format!("SKU-{id}"),
        description: String::new(),
        category: String::new(),
        attributes: vec![(
            "price".to_string(),
            AttributeValue::Number {
                value: (id % 100) as f64,
                unit: "RUB".to_string(),
            },
        )],
    }
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut v = self.0;
        v ^= v << 13;
        v ^= v >> 7;
        v ^= v << 17;
        self.0 = v;
        v
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

#[test]
fn bounded_daat_matches_exact_on_ten_thousand_scenarios() {
    let vocabulary = ["alpha", "beta", "gamma", "delta", "missing"];
    let mut rng = Rng(0xB0A7_2026_1127);
    let mut pruned_scenarios = 0usize;
    for iteration in 0..10_000 {
        let count = 1 + rng.below(120);
        let documents: Vec<Document> = (0..count)
            .map(|index| {
                let text = (0..rng.below(5))
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                doc(index as u64 + 1, &text)
            })
            .collect();
        let index = Index::build(&documents);
        let range_size = [8usize, 16, 32, 64][iteration % 4];
        let ranges = RangeIndex::build(&index, range_size);
        let terms: Vec<String> = (0..1 + rng.below(3))
            .map(|_| vocabulary[rng.below(vocabulary.len())].to_string())
            .collect();
        let k = rng.below(count + 3);
        let mode = if rng.below(2) == 0 {
            DaatMode::And
        } else {
            DaatMode::Or
        };
        let allowed: Vec<u32> = if rng.below(2) == 0 {
            (0..count as u32).filter(|_| rng.below(2) == 0).collect()
        } else {
            Vec::new()
        };
        let excluded: Vec<u32> = (0..count as u32).filter(|_| rng.below(8) == 0).collect();
        let allowed_ref = if allowed.is_empty() {
            None
        } else {
            Some(allowed.as_slice())
        };
        let excluded_ref = if excluded.is_empty() {
            None
        } else {
            Some(excluded.as_slice())
        };
        let weight = if iteration % 3 == 0 { 0.5 } else { 1.0 };
        let mut exact = search_daat(&index, &terms, k, mode, allowed_ref, excluded_ref);
        for hit in &mut exact {
            hit.score *= weight;
        }
        let (bounded, stats) = search_bounded_with_stats(
            &index,
            &ranges,
            &terms,
            k,
            mode,
            allowed_ref,
            excluded_ref,
            weight,
        );
        assert_eq!(
            bounded, exact,
            "iteration {iteration} mode={mode:?} terms={terms:?} k={k} weight={weight}"
        );
        if stats.ranges_skipped > 0 {
            pruned_scenarios += 1;
            assert!(stats.ranges_total > 0);
            assert!(stats.postings_skipped > 0);
        }
    }
    assert!(
        pruned_scenarios > 100,
        "pruning must actually be exercised, got {pruned_scenarios}"
    );
}

#[test]
fn bounded_daat_respects_interpretation_weight() {
    let mut documents: Vec<Document> = (0..64)
        .map(|index| doc(index as u64 + 1, "alpha beta"))
        .collect();
    let expensive = doc(1000, "alpha alpha alpha beta");
    documents.push(expensive);
    let index = Index::build(&documents);
    let ranges = RangeIndex::build(&index, 64);
    let terms = vec!["alpha".to_string()];
    let weight = 0.01f32;
    let mut exact = search_daat(&index, &terms, 1, DaatMode::Or, None, None);
    for hit in &mut exact {
        hit.score *= weight;
    }
    let (bounded, stats) =
        search_bounded_with_stats(&index, &ranges, &terms, 1, DaatMode::Or, None, None, weight);
    assert_eq!(
        bounded, exact,
        "weight must scale bound and threshold equally"
    );
    let _ = stats;
}

#[test]
fn range_metadata_is_sparse_and_bounded() {
    let documents: Vec<Document> = (0..1000).map(|i| doc(i as u64 + 1, "alpha")).collect();
    let index = Index::build(&documents);
    for size in [64usize, 128, 256, 512, 1024, 2048] {
        let ranges = RangeIndex::build(&index, size);
        assert_eq!(ranges.range_count(), 1000usize.div_ceil(size));
        assert!(ranges.metadata_entries() >= ranges.range_count());
        assert!(ranges.upper_bound(&["alpha".to_string()], 0) > 0.0);
        let mut seen = HashSet::new();
        for i in 0..1000u32 {
            seen.insert(ear_search::index::ranges::range_of(i, size));
        }
        assert_eq!(seen.len(), ranges.range_count());
    }
}
