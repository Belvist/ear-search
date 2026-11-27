use ear_search::document::{AttributeValue, Document};
use ear_search::execution::daat::{search_daat, DaatMode, DaatStats};
use ear_search::index::Index;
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
                value: id as f64,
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
fn daat_matches_btreemap_reference_for_and_or_filters() {
    let vocabulary = ["сервер", "память", "модуль", "ddr5"];
    let mut rng = Rng(0x0000_DAA7_2026_1127);
    for _ in 0..120 {
        let documents: Vec<Document> = (0..1 + rng.below(40))
            .map(|index| {
                let text = (0..3)
                    .map(|_| vocabulary[rng.below(vocabulary.len())])
                    .collect::<Vec<_>>()
                    .join(" ");
                doc(index as u64 + 1, &text)
            })
            .collect();
        let index = Index::build(&documents);
        let terms: Vec<String> = (0..1 + rng.below(3))
            .map(|_| vocabulary[rng.below(vocabulary.len())].to_string())
            .collect();
        let allowed: Vec<u32> = (0..documents.len() as u32)
            .filter(|_| rng.below(2) == 0)
            .collect();
        let excluded: Vec<u32> = (0..documents.len() as u32)
            .filter(|_| rng.below(5) == 0)
            .collect();
        for mode in [DaatMode::And, DaatMode::Or] {
            let mut permitted: Vec<u32> = allowed.clone();
            permitted.retain(|doc| excluded.binary_search(doc).is_err());
            let mut unique_terms: Vec<&String> = Vec::new();
            for term in &terms {
                if !unique_terms.contains(&term) {
                    unique_terms.push(term);
                }
            }
            let mut base: Vec<u32> = Vec::new();
            for doc_index in 0..documents.len() as u32 {
                let matches = match mode {
                    DaatMode::And => unique_terms.iter().all(|term| {
                        index
                            .postings()
                            .get(term.as_str())
                            .is_some_and(|list| list.iter().any(|p| p.doc_index == doc_index))
                    }),
                    DaatMode::Or => unique_terms.iter().any(|term| {
                        index
                            .postings()
                            .get(term.as_str())
                            .is_some_and(|list| list.iter().any(|p| p.doc_index == doc_index))
                    }),
                };
                if matches && permitted.binary_search(&doc_index).is_ok() {
                    base.push(doc_index);
                }
            }
            // Независимый эталон: сканируем документы и складываем вклады
            // из posting lists, не используя DAAT и BTreeMap-путь.
            let mut expected = Vec::new();
            for doc_index in 0..documents.len() as u32 {
                if base.binary_search(&doc_index).is_err() {
                    continue;
                }
                let mut score = 0.0f32;
                for term in &unique_terms {
                    if let Some(list) = index.postings().get(term.as_str()) {
                        if let Some(posting) = list.iter().find(|p| p.doc_index == doc_index) {
                            score += posting.contribution;
                        }
                    }
                }
                expected.push(ear_search::index::Hit {
                    doc_id: documents[doc_index as usize].id,
                    score,
                });
            }
            expected.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.doc_id.cmp(&b.doc_id))
            });
            expected.truncate(5);
            let daat = search_daat(&index, &terms, 5, mode, Some(&base), None);
            assert_eq!(daat, expected, "mode={mode:?} terms={terms:?}");
        }
    }
}

#[test]
fn intersect_term_lists_matches_independent_intersection() {
    let documents: Vec<Document> = vec![
        doc(1, "память"),
        doc(2, "ddr5"),
        doc(3, "память ddr5"),
        doc(4, "память ddr5 модуль"),
        doc(5, "память модуль"),
    ];
    let index = Index::build(&documents);
    let terms = vec!["память".to_string(), "ddr5".to_string()];
    let actual = index.intersect_term_lists(&terms);
    let expected: Vec<u32> = (0..documents.len() as u32)
        .filter(|doc_index| {
            terms.iter().all(|term| {
                index
                    .postings()
                    .get(term.as_str())
                    .is_some_and(|list| list.iter().any(|p| p.doc_index == *doc_index))
            })
        })
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn and_with_missing_term_is_empty() {
    let index = Index::build(&[doc(1, "a"), doc(2, "a b")]);
    let terms = vec!["a".to_string(), "missing".to_string()];
    assert!(search_daat(&index, &terms, 10, DaatMode::And, None, None).is_empty());
    assert_eq!(
        search_daat(&index, &terms, 10, DaatMode::Or, None, None).len(),
        2
    );
}

#[test]
fn candidate_driven_path_respects_and_mode() {
    let documents: Vec<Document> = (0..12)
        .map(|index| {
            let text = if index == 0 { "a" } else { "a b" };
            doc(index as u64 + 1, text)
        })
        .collect();
    let index = Index::build(&documents);
    let terms = vec!["a".to_string(), "b".to_string()];
    let allowed: Vec<u32> = vec![0];
    let hits = search_daat(&index, &terms, 10, DaatMode::And, Some(&allowed), None);
    assert!(
        hits.is_empty(),
        "AND must not return doc with only a: {hits:?}"
    );
    let hits_or = search_daat(&index, &terms, 10, DaatMode::Or, Some(&allowed), None);
    assert_eq!(hits_or.len(), 1);
}

#[test]
fn daat_reports_counters() {
    let index = Index::build(&[doc(1, "сервер"), doc(2, "память")]);
    let terms = vec!["сервер".to_string()];
    let (_hits, stats): (_, DaatStats) = search_daat_with_stats_wrapper(&index, &terms);
    assert!(stats.postings_visited > 0);
    assert!(stats.scores_computed > 0);
}

fn search_daat_with_stats_wrapper(
    index: &Index,
    terms: &[String],
) -> (Vec<ear_search::index::Hit>, DaatStats) {
    ear_search::execution::daat::search_daat_with_stats(index, terms, 5, DaatMode::And, None, None)
}
