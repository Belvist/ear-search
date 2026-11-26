use ear_search::api::SearchEngine;
use ear_search::compression::{decode_uvarint, encode_delta_sorted, encode_uvarint, DecodeError};
use ear_search::document::Document;
use ear_search::index::reference::brute_force_search;
use ear_search::index::{Index, IndexError};
use ear_search::language::Context;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "ear-search-foundation-{name}-{}-{sequence}.idx",
        std::process::id()
    ))
}

fn document(id: u64, title: &str, sku: &str, description: &str, category: &str) -> Document {
    Document {
        id,
        title: title.to_string(),
        sku: sku.to_string(),
        description: description.to_string(),
        category: category.to_string(),
        attributes: Vec::new(),
    }
}

fn sample_documents() -> Vec<Document> {
    vec![
        document(
            1,
            "Сервер DDR5 64 GB",
            "SRV-64",
            "серверное оборудование для 1с",
            "Серверы",
        ),
        document(
            2,
            "RAM DDR5 64гб",
            "RAM-64",
            "модуль памяти kingston",
            "Память",
        ),
        document(
            3,
            "Windows Pro",
            "WIN-PRO",
            "цена 300000 рублей без подписки",
            "Программное обеспечение",
        ),
    ]
}

#[test]
fn index_round_trip_preserves_search_results() {
    let documents = sample_documents();
    let index = Index::build(&documents);
    let bytes = index.to_bytes();
    let restored = Index::from_bytes(&bytes).expect("own snapshot must load");

    let terms = vec!["сервер".to_string(), "64".to_string()];
    assert_eq!(restored.search(&terms), index.search(&terms));
    assert_eq!(restored.doc_ids(), index.doc_ids());
    assert_eq!(restored.fingerprint(), index.fingerprint());
    assert!(restored.fingerprint().is_some());
    assert_eq!(restored.postings(), index.postings());
    for doc_index in 0..index.doc_count() {
        assert_eq!(restored.doc_len(doc_index), index.doc_len(doc_index));
    }
    assert_eq!(Index::build(&documents).to_bytes(), bytes);
}

#[test]
fn zero_fingerprint_round_trips_as_present() {
    let bytes = header(0, 0, 0);
    let index = Index::from_bytes(&bytes).unwrap();
    assert_eq!(index.fingerprint(), Some(0));
    assert_eq!(index.to_bytes(), bytes);
}

#[test]
fn prefix_search_uses_index_not_catalog_scan() {
    let index = Index::build(&sample_documents());
    let prefixes = index.terms_with_prefix("сер");
    assert!(prefixes.contains(&"сервер"));
    assert!(prefixes.contains(&"серверное"));
    assert!(prefixes.iter().all(|term| term.starts_with("сер")));
}

fn header(doc_count: u64, term_count: u64, fingerprint: u64) -> Vec<u8> {
    let mut bytes = b"EARIDX02".to_vec();
    bytes.extend_from_slice(&doc_count.to_le_bytes());
    bytes.extend_from_slice(&term_count.to_le_bytes());
    bytes.extend_from_slice(&fingerprint.to_le_bytes());
    bytes
}

fn overflowing_varint() -> Vec<u8> {
    let mut bytes = vec![0x80; 9];
    bytes.push(0x7f);
    bytes
}

#[test]
fn corrupt_snapshots_are_rejected() {
    let bytes = Index::build(&sample_documents()).to_bytes();
    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert_eq!(
        Index::from_bytes(&bad_magic).unwrap_err(),
        IndexError::BadMagic
    );

    let truncated = &bytes[..bytes.len() - 1];
    assert!(Index::from_bytes(truncated).is_err());

    let mut trailing = bytes;
    trailing.push(0);
    assert_eq!(
        Index::from_bytes(&trailing).unwrap_err(),
        IndexError::TrailingBytes
    );
}

#[test]
fn malformed_varints_and_counts_are_rejected_without_large_allocations() {
    let mut overflow = header(1, 0, 0);
    overflow.extend_from_slice(&overflowing_varint());
    assert_eq!(
        Index::from_bytes(&overflow).unwrap_err(),
        IndexError::NonMonotonic(DecodeError::Overflow)
    );

    assert_eq!(
        Index::from_bytes(&header(1_000_000_000, 0, 0)).unwrap_err(),
        IndexError::LimitExceeded
    );
    assert_eq!(
        Index::from_bytes(&header(u64::MAX, 0, 0)).unwrap_err(),
        IndexError::LimitExceeded
    );
    assert_eq!(
        Index::from_bytes(&header(0, u64::MAX, 0)).unwrap_err(),
        IndexError::LimitExceeded
    );

    let mut non_monotonic = header(2, 1, 0);
    encode_uvarint(10, &mut non_monotonic);
    encode_uvarint(20, &mut non_monotonic);
    encode_uvarint(1, &mut non_monotonic);
    encode_uvarint(1, &mut non_monotonic);
    encode_uvarint(1, &mut non_monotonic); // term len
    non_monotonic.push(b'x');
    encode_uvarint(2, &mut non_monotonic); // posting count
    encode_delta_sorted(&[0, 0], &mut non_monotonic);
    encode_uvarint(0, &mut non_monotonic);
    assert_eq!(
        Index::from_bytes(&non_monotonic).unwrap_err(),
        IndexError::NonMonotonic(DecodeError::NonMonotonic)
    );

    let mut invalid_utf8 = header(0, 1, 0);
    encode_uvarint(1, &mut invalid_utf8);
    invalid_utf8.push(0xff);
    encode_uvarint(0, &mut invalid_utf8);
    assert_eq!(
        Index::from_bytes(&invalid_utf8).unwrap_err(),
        IndexError::InvalidUtf8
    );

    let mut duplicate = header(0, 2, 0);
    for _ in 0..2 {
        encode_uvarint(1, &mut duplicate);
        duplicate.push(b'x');
        encode_uvarint(0, &mut duplicate);
    }
    assert_eq!(
        Index::from_bytes(&duplicate).unwrap_err(),
        IndexError::DuplicateTerm
    );
}

#[test]
fn build_honours_format_limits() {
    let at_limit = document(1, &"x".repeat(4096), "", "", "");
    let index = Index::build(&[at_limit]);
    assert!(Index::from_bytes(&index.to_bytes()).is_ok());

    let above_limit = document(1, &"x".repeat(4097), "", "", "");
    assert!(
        std::panic::catch_unwind(|| Index::build(&[above_limit])).is_err(),
        "build must not create a snapshot the decoder rejects"
    );
}

#[test]
fn varint_round_trip_at_boundaries() {
    for value in [0u64, 127, 128, 16_384, u64::MAX] {
        let mut bytes = Vec::new();
        encode_uvarint(value, &mut bytes);
        let mut cursor = 0;
        assert_eq!(decode_uvarint(&bytes, &mut cursor), Ok(value));
        assert_eq!(cursor, bytes.len());
    }
}

#[test]
fn normalized_queries_find_documents() {
    let path = scratch("engine");
    let documents = sample_documents();
    let engine = SearchEngine::open_or_build(&path, documents.clone()).unwrap();

    let cases: &[(&str, Context, u64)] = &[
        ("сервер", Context::default(), 1),
        ("сервре", Context::default(), 1),
        ("cthdth", Context::default(), 1),
        ("оперативка", Context::default(), 2),
        ("винда", Context::default(), 3),
        ("300к", Context { price: true }, 3),
    ];
    for (query, context, expected) in cases {
        let hits = engine.search(query, *context);
        assert_eq!(
            hits.first().map(|hit| hit.doc_id),
            Some(*expected),
            "query {query}"
        );
    }

    // Единицы записаны в документах по-разному: поиск обязан использовать
    // и каноническую форму `64 GB`, и сохранённую исходную форму `64гб`.
    let hits = engine.search("64гб", Context::default());
    let ids: Vec<u64> = hits.iter().map(|hit| hit.doc_id).collect();
    assert!(
        ids.contains(&1),
        "canonical unit form must match doc 1: {ids:?}"
    );
    assert!(
        ids.contains(&2),
        "original unit form must match doc 2: {ids:?}"
    );
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn original_spelling_of_units_is_searchable() {
    let path = scratch("units");
    let documents = vec![document(5, "Модуль 64гб", "", "", "")];
    let engine = SearchEngine::open_or_build(&path, documents).unwrap();
    assert_eq!(engine.search("64гб", Context::default())[0].doc_id, 5);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn stale_snapshot_is_rebuilt_from_documents() {
    let path = scratch("stale");
    let first = vec![document(10, "Сервер", "", "", "")];
    let _ = SearchEngine::open_or_build(&path, first).unwrap();

    let second = vec![document(20, "Windows Pro", "", "", "")];
    let engine = SearchEngine::open_or_build(&path, second).unwrap();
    assert_eq!(engine.index().doc_ids(), &[20]);
    assert_eq!(engine.search("windows", Context::default())[0].doc_id, 20);
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn stale_snapshot_with_identical_ids_is_rebuilt() {
    let path = scratch("stale-content");
    let first = vec![document(1, "Сервер", "", "", "")];
    let _ = SearchEngine::open_or_build(&path, first).unwrap();

    let second = vec![document(1, "Windows Pro", "", "", "")];
    let engine = SearchEngine::open_or_build(&path, second).unwrap();
    assert!(
        engine.search("сервер", Context::default()).is_empty(),
        "old content must not remain searchable"
    );
    assert_eq!(engine.search("windows", Context::default())[0].doc_id, 1);
    std::fs::remove_file(&path).unwrap();
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

/// Property: оптимизированный индекс совпадает с эталонным полным перебором
/// на случайно сгенерированных документах и запросах.
#[test]
fn index_matches_brute_force_on_random_documents() {
    let vocabulary = [
        "сервер",
        "ram",
        "windows",
        "ddr5",
        "gb",
        "64",
        "300000",
        "1с",
        "цена",
        "kingston",
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);

    for _ in 0..200 {
        let document_count = 1 + rng.below(12);
        let documents: Vec<Document> = (0..document_count)
            .map(|index| {
                let mut fields = Vec::new();
                for _ in 0..rng.below(8) {
                    let word = vocabulary[rng.below(vocabulary.len())];
                    fields.push(word.to_string());
                }
                document(
                    100 + index as u64,
                    &fields.join(" "),
                    "sku-1",
                    &format!(
                        "{} {}",
                        fields.join(" "),
                        vocabulary[rng.below(vocabulary.len())]
                    ),
                    vocabulary[rng.below(vocabulary.len())],
                )
            })
            .collect();

        let terms: Vec<String> = (0..1 + rng.below(4))
            .map(|_| vocabulary[rng.below(vocabulary.len())].to_string())
            .collect();

        let index = Index::build(&documents);
        let expected = brute_force_search(&documents, &terms);
        assert_eq!(index.search(&terms), expected, "terms: {terms:?}");

        let restored = Index::from_bytes(&index.to_bytes()).unwrap();
        assert_eq!(
            restored.search(&terms),
            expected,
            "restored terms: {terms:?}"
        );
    }
}
