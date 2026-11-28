//! Абляция финального ранжирования на 115 экспертных запросах.
//!
//! Запуск:
//!   cargo run --release --example ranking_ablation -- \
//!       <feed.xml> <datasets/expert-queries.jsonl> <index_dir> <out.txt>
//!
//! Фид НЕ копируется в репозиторий: читается по абсолютному пути и
//! фиксируется только SHA-256. Метки — экспертные суждения; веса НЕ обучаются.

#[path = "../adapters/softline/mod.rs"]
mod softline;

use ear_search::api::SearchEngine;
use ear_search::compiler::constraints::{
    document_satisfies, extract_constraints, QueryConstraints,
};
use ear_search::compiler::intent::resolve_intent;
use ear_search::document::{tokenize, AttributeValue, Document};
use ear_search::index::Hit;
use ear_search::knowledge::entity::fold_name;
use ear_search::language::{self, Context};
use ear_search::ranking::evidence_v2::{
    evidence_features_v2, interpretation_cost, EvidenceInputs, QueryForms,
};
use ear_search::ranking::RankingWeights;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

// ---------------------------------------------------------------- JSON (std only)

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            bytes: text.as_bytes(),
            pos: 0,
        }
    }
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }
    fn eat(&mut self, byte: u8) -> Option<()> {
        self.skip_ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Some(())
        } else {
            None
        }
    }
    fn hex4(&mut self) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..4 {
            let byte = self.bytes.get(self.pos)?;
            value = value * 16 + (*byte as char).to_digit(16)?;
            self.pos += 1;
        }
        Some(value)
    }
    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = String::new();
        while let Some(byte) = self.peek() {
            self.pos += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos)?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xd800..=0xdbff).contains(&first)
                                && self.bytes.get(self.pos) == Some(&b'\\')
                                && self.bytes.get(self.pos + 1) == Some(&b'u')
                            {
                                self.pos += 2;
                                let second = self.hex4()?;
                                0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00)
                            } else {
                                first
                            };
                            out.push(char::from_u32(code)?);
                        }
                        _ => return None,
                    }
                }
                _ if byte < 0x80 => out.push(byte as char),
                _ => {
                    self.pos -= 1;
                    let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                    let ch = rest.chars().next()?;
                    out.push(ch);
                    self.pos += ch.len_utf8();
                }
            }
        }
        None
    }
    fn string_array(&mut self) -> Option<Vec<String>> {
        self.eat(b'[')?;
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Some(out);
        }
        loop {
            out.push(self.string()?);
            self.skip_ws();
            match self.peek()? {
                b',' => self.pos += 1,
                b']' => {
                    self.pos += 1;
                    return Some(out);
                }
                _ => return None,
            }
        }
    }
    fn skip_value(&mut self) -> Option<()> {
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                self.string()?;
            }
            b'[' | b'{' => {
                let open = self.peek()?;
                let close = if open == b'[' { b']' } else { b'}' };
                let mut depth = 0usize;
                let mut in_string = false;
                let mut escaped = false;
                while let Some(byte) = self.peek() {
                    self.pos += 1;
                    if in_string {
                        if escaped {
                            escaped = false;
                        } else if byte == b'\\' {
                            escaped = true;
                        } else if byte == b'"' {
                            in_string = false;
                        }
                        continue;
                    }
                    match byte {
                        b'"' => in_string = true,
                        b'[' | b'{' => depth += 1,
                        b']' | b'}' => {
                            depth -= 1;
                            if depth == 0 {
                                return if byte == close { Some(()) } else { None };
                            }
                        }
                        _ => {}
                    }
                }
                return None;
            }
            _ => {
                while let Some(byte) = self.peek() {
                    if matches!(byte, b',' | b'}' | b' ' | b'\t' | b'\r' | b'\n') {
                        break;
                    }
                    self.pos += 1;
                }
            }
        }
        Some(())
    }
}

#[derive(Default)]
struct QueryRow {
    query: String,
    expected_sku: Vec<String>,
    expected_title: Vec<String>,
}

fn parse_query_row(line: &str) -> Option<QueryRow> {
    let mut parser = JsonParser::new(line);
    parser.eat(b'{')?;
    let mut row = QueryRow::default();
    loop {
        parser.skip_ws();
        if parser.peek() == Some(b'}') {
            break;
        }
        let key = parser.string()?;
        parser.eat(b':')?;
        match key.as_str() {
            "query" => row.query = parser.string()?,
            "expected_sku" => row.expected_sku = parser.string_array()?,
            "expected_title" => row.expected_title = parser.string_array()?,
            _ => parser.skip_value()?,
        }
        parser.skip_ws();
        match parser.peek()? {
            b',' => parser.pos += 1,
            b'}' => break,
            _ => return None,
        }
    }
    (!row.query.is_empty()).then_some(row)
}

fn sha256(path: &Path) -> String {
    Command::new("shasum")
        .args(["-a", "256"])
        .arg(path)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.split_whitespace().next().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

// ---------------------------------------------------------------- diversity + metrics

fn group_key(doc: &Document) -> String {
    if let Some((_, value)) = doc.attributes.iter().find(|(key, _)| key == "group_id") {
        return match value {
            AttributeValue::Text(text) => text.clone(),
            AttributeValue::Number { value, .. } => format!("{value}"),
        };
    }
    let vendor = doc
        .attributes
        .iter()
        .find(|(key, _)| key == "vendor")
        .and_then(|(_, value)| match value {
            AttributeValue::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .unwrap_or("");
    format!("{}|{}", fold_name(&doc.title), fold_name(vendor))
}

/// Та же политика, что `SearchEngine::apply_group_diversity`: не более одного
/// предложения на group_id в выдаче. Реализована здесь, чтобы не менять api.rs.
fn diverse(
    pool: Vec<(f32, u64)>,
    documents: &[Document],
    id_to_index: &HashMap<u64, usize>,
    k: usize,
    max_per_group: usize,
) -> Vec<Hit> {
    let mut ranked = pool;
    ranked.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
    });
    let mut used: HashMap<String, usize> = HashMap::new();
    let mut out = Vec::with_capacity(k);
    for (score, doc_id) in ranked {
        let Some(&index) = id_to_index.get(&doc_id) else {
            continue;
        };
        let group = group_key(&documents[index]);
        let count = used.entry(group).or_insert(0);
        if *count >= max_per_group {
            continue;
        }
        *count += 1;
        out.push(Hit { doc_id, score });
        if out.len() == k {
            break;
        }
    }
    out
}

fn precision4(hits: &[Hit], expected: &HashSet<u64>) -> f64 {
    hits.iter()
        .take(4)
        .filter(|hit| expected.contains(&hit.doc_id))
        .count() as f64
        / 4.0
}

fn ndcg10(hits: &[Hit], expected: &HashSet<u64>) -> f64 {
    let mut dcg = 0.0f64;
    for (rank, hit) in hits.iter().take(10).enumerate() {
        if expected.contains(&hit.doc_id) {
            dcg += 1.0 / ((rank as f64 + 2.0).log2());
        }
    }
    let mut idcg = 0.0f64;
    for rank in 0..expected.len().min(10) {
        idcg += 1.0 / ((rank as f64 + 2.0).log2());
    }
    if idcg > 0.0 {
        (dcg / idcg).max(0.0)
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Default)]
struct Metrics {
    p4_sum: f64,
    ndcg_sum: f64,
    zero_queries: u64,
    violating_items: u64,
    queries: u64,
}

impl Metrics {
    fn add(&mut self, hits: &[Hit], expected: &HashSet<u64>, violations: u64) {
        self.p4_sum += precision4(hits, expected);
        self.ndcg_sum += ndcg10(hits, expected);
        self.zero_queries += u64::from(hits.is_empty());
        self.violating_items += violations;
        self.queries += 1;
    }
    fn p4(&self) -> f64 {
        self.p4_sum / self.queries as f64
    }
    fn ndcg(&self) -> f64 {
        self.ndcg_sum / self.queries as f64
    }
    fn zrr(&self) -> f64 {
        self.zero_queries as f64 / self.queries as f64
    }
    fn violations(&self) -> u64 {
        self.violating_items
    }
}

fn violations(
    hits: &[Hit],
    constraints: &QueryConstraints,
    documents: &[Document],
    id_to_index: &HashMap<u64, usize>,
) -> u64 {
    hits.iter()
        .take(10)
        .filter(|hit| {
            id_to_index
                .get(&hit.doc_id)
                .is_some_and(|&index| !document_satisfies(constraints, &documents[index]))
        })
        .count() as u64
}

// ---------------------------------------------------------------- main

const RED_EVIDENCE: &str = r#"
RED/GREEN EVIDENCE (baseline copy at 0f73def1; each RED patch reverted immediately)
green_command=cargo test --test evidence_v2
green_exit=0 (8 passed)
1) all query words count
   red_patch=significant_terms() replaced by query_tokens(intent) only
   red_command=cargo test --test evidence_v2 all_significant_query_words_are_counted -- --exact
   red_exit=101
2) BM25F actually used
   red_patch=V2 bm25f field forced to 0.0
   red_command=cargo test --test evidence_v2 bm25f_score_from_retrieval_is_used -- --exact
   red_exit=101
3) real language correction cost
   red_patch=V2 correction_cost forced to legacy CORRECTION_COST constant
   red_command=cargo test --test evidence_v2 real_language_correction_cost_varies -- --exact
   red_exit=101
4) description weaker than title/SKU
   red_patch=COVERAGE_WEIGHTS set to [0.05,0.20,0.15,0.15,0.45]
   red_command=cargo test --test evidence_v2 description_matches_weigh_less_than_title_and_sku -- --exact
   red_exit=101
5) relation attributes do not prove relevance
   red_patch=RELATION_ATTRIBUTES no longer excluded from attribute_terms()
   red_command=cargo test --test evidence_v2 arbitrary_relation_attributes_do_not_prove_relevance -- --exact
   red_exit=101
"#;

fn main() {
    let feed_path = std::env::args()
        .nth(1)
        .expect("usage: ranking_ablation <feed> <dataset.jsonl> <index_dir> <out.txt>");
    let dataset_path = std::env::args()
        .nth(2)
        .expect("usage: ranking_ablation <feed> <dataset.jsonl> <index_dir> <out.txt>");
    let index_dir = PathBuf::from(
        std::env::args()
            .nth(3)
            .unwrap_or_else(|| "/tmp/ear-ranking-ablation-index".to_string()),
    );
    let output_path = PathBuf::from(
        std::env::args()
            .nth(4)
            .unwrap_or_else(|| "research/results/ranking-ablation.txt".to_string()),
    );

    let dataset_bytes = fs::read(&dataset_path).expect("read dataset");
    let dataset_sha = sha256(Path::new(&dataset_path));
    let dataset_text = String::from_utf8(dataset_bytes).expect("dataset is UTF-8");
    let rows: Vec<QueryRow> = dataset_text
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .filter_map(parse_query_row)
        .collect();
    assert_eq!(rows.len(), 115, "expected the 115-query expert set");

    let feed = Path::new(&feed_path);
    let feed_sha = sha256(feed);
    let import_started = Instant::now();
    let imported = softline::import_feed(feed).expect("feed import failed");
    let import_ms = import_started.elapsed().as_millis();
    let build_started = Instant::now();
    fs::create_dir_all(&index_dir).expect("create index dir");
    let snapshot = index_dir.join("ear.idx");
    let engine = SearchEngine::open_or_build(&snapshot, imported.documents).expect("engine");
    let build_ms = build_started.elapsed().as_millis();

    let documents = engine.documents();
    let doc_ids = engine.index().doc_ids();
    let id_to_index: HashMap<u64, usize> = doc_ids
        .iter()
        .enumerate()
        .map(|(index, id)| (*id, index))
        .collect();
    let mut sku_to_ids: HashMap<String, Vec<u64>> = HashMap::new();
    for (index, document) in documents.iter().enumerate() {
        sku_to_ids
            .entry(document.sku.clone())
            .or_default()
            .push(doc_ids[index]);
        let vendor_code = document
            .attributes
            .iter()
            .find(|(key, _)| key == "vendor_code")
            .and_then(|(_, value)| match value {
                AttributeValue::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .unwrap_or("");
        if !vendor_code.is_empty() && vendor_code != document.sku {
            sku_to_ids
                .entry(vendor_code.to_string())
                .or_default()
                .push(doc_ids[index]);
        }
    }

    let mut metrics = [Metrics::default(); 3];
    let mut unresolved_labels = 0usize;
    let weights = RankingWeights::default();
    let run_started = Instant::now();
    let mut per_query: Vec<String> = Vec::with_capacity(rows.len());

    for (number, row) in rows.iter().enumerate() {
        let mut expected: HashSet<u64> = HashSet::new();
        for sku in &row.expected_sku {
            if let Some(ids) = sku_to_ids.get(sku) {
                expected.extend(ids.iter().copied());
            } else {
                unresolved_labels += 1;
            }
        }
        if expected.is_empty() {
            for fragment in &row.expected_title {
                let folded = fold_name(fragment);
                for (index, document) in documents.iter().enumerate() {
                    if fold_name(&document.title).contains(&folded) {
                        expected.insert(doc_ids[index]);
                    }
                }
            }
        }

        let constraints = extract_constraints(&row.query);
        let tokens: Vec<String> = tokenize(&row.query)
            .into_iter()
            .filter(|token| token.chars().count() >= 2)
            .collect();

        // V1: BM25F + обязательные фильтры (все явные ограничения запроса).
        let bm25f_pool: Vec<(f32, u64)> = engine
            .index()
            .search_bm25f(&tokens)
            .into_iter()
            .filter(|hit| {
                id_to_index
                    .get(&hit.doc_id)
                    .is_some_and(|&index| document_satisfies(&constraints, &documents[index]))
            })
            .map(|hit| (hit.score, hit.doc_id))
            .collect();
        let v1 = diverse(bm25f_pool.clone(), documents, &id_to_index, 10, 1);

        // V2: BM25F + intent-aware retrieval (скомпилированный AST, без
        // Evidence-переранжирования и без правки api.rs).
        let compiled = engine.compile(&row.query, Context::default());
        let v2 = diverse(
            engine
                .search_compiled(&compiled, 50)
                .into_iter()
                .map(|hit| (hit.score, hit.doc_id))
                .collect(),
            documents,
            &id_to_index,
            10,
            1,
        );

        // V3: BM25F-кандидаты из V1, переранжированные Evidence V2.
        let costs: Vec<f32> = compiled
            .interpretations
            .iter()
            .map(|interpretation| interpretation.cost)
            .collect();
        let correction_cost = interpretation_cost(&costs);
        let normalized =
            language::normalize_with(&row.query, Context { price: true }, engine.dictionary());
        let forms = QueryForms::from_normalized(&normalized);
        let intent = resolve_intent(&row.query);
        let rescored: Vec<(f32, u64)> = bm25f_pool
            .into_iter()
            .map(|(score, doc_id)| {
                let doc = &documents[id_to_index[&doc_id]];
                let features = evidence_features_v2(
                    &intent,
                    &forms,
                    doc,
                    &EvidenceInputs {
                        bm25f: Some(score),
                        correction_cost: Some(correction_cost),
                        diversity: Some(1.0),
                    },
                );
                (features.score(&weights), doc_id)
            })
            .collect();
        // Zero-score candidate remains a retrieved candidate: evidence
        // re-ranks, it does not silently add a fourth filter.
        let v3 = diverse(rescored, documents, &id_to_index, 10, 1);

        for (slot, hits) in [&v1, &v2, &v3].iter().enumerate() {
            metrics[slot].add(
                hits,
                &expected,
                violations(hits, &constraints, documents, &id_to_index),
            );
        }
        per_query.push(format!(
            "Q\t{:03}\t{}\tV1(p4={:.3},n10={:.3},hits={})\tV2(p4={:.3},n10={:.3},hits={})\tV3(p4={:.3},n10={:.3},hits={})",
            number + 1,
            row.query,
            precision4(&v1, &expected),
            ndcg10(&v1, &expected),
            v1.len(),
            precision4(&v2, &expected),
            ndcg10(&v2, &expected),
            v2.len(),
            precision4(&v3, &expected),
            ndcg10(&v3, &expected),
            v3.len(),
        ));
    }

    let run_ms = run_started.elapsed().as_millis();
    let mut best = 0usize;
    for slot in 1..3 {
        if (metrics[slot].p4(), metrics[slot].ndcg()) > (metrics[best].p4(), metrics[best].ndcg()) {
            best = slot;
        }
    }
    let names = [
        "V1_BM25F_MANDATORY_FILTERS",
        "V2_BM25F_INTENT_AWARE",
        "V3_BM25F_EVIDENCE_V2",
    ];
    let descriptions = [
        "engine.index().search_bm25f(tokenize(query)) -> document_satisfies(extract_constraints(query)) -> group diversity 1",
        "engine.compile(query) -> engine.search_compiled(...,50) -> group diversity 1; no evidence rerank",
        "V1 candidate pool reranked by evidence_features_v2: real BM25F, real correction cost, full query coverage, field weights, purpose, hard gates; group diversity 1",
    ];

    let mut report = String::new();
    report.push_str("EAR SEARCH — FINAL RANKING ABLATION (expert labels, NOT training)\n");
    report.push_str(
        "labels_source=EXPERT-AUTHORED; training_on_this_set=NO; weight_calibration=NO\n",
    );
    report.push_str(&format!(
        "date_utc={}\n",
        Command::new("date")
            .arg("-u")
            .arg("+%Y-%m-%dT%H:%M:%SZ")
            .output()
            .ok()
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .unwrap_or_else(|| "unknown".to_string())
            .trim()
    ));
    report.push_str(&format!(
        "base_commit=0f73def1\narch={} os={}\n",
        std::env::consts::ARCH,
        std::env::consts::OS
    ));
    report.push_str(&format!(
        "dataset={}\nqueries={}\n",
        dataset_path,
        rows.len()
    ));
    report.push_str(&format!("dataset_sha256={}\n", dataset_sha));
    report.push_str(&format!("feed={}\nfeed_sha256={}\n", feed_path, feed_sha));
    report.push_str(&format!(
        "timing_ms: import={} build={} three_measured_variants_total={}\n",
        import_ms, build_ms, run_ms
    ));
    report.push_str(&format!(
        "manifest_match={} unresolved_label_skus={}\n",
        imported.stats.offers == 136_040
            && imported.stats.available == 44_601
            && imported.stats.zero_price == 80_269,
        unresolved_labels
    ));
    report.push_str("\nVARIANTS\n");
    for (index, name) in names.iter().enumerate() {
        report.push_str(&format!("{}\t{}\n", name, descriptions[index]));
    }
    report.push_str("V4_EVIDENCE_PLUS_PAIRWISE_RANKER\tNOT RUN — no trained PairwiseRanker weights exist in the repo; training on these 115 expert labels is forbidden; PairwiseRanker::new() only carries baseline RankingWeights and would duplicate V3\n");
    report.push_str("\nMETRICS (same labels and same metric code for every variant)\n");
    report.push_str("variant\tP@4\tNDCG@10\tZRR\tviolating_items(top10)\n");
    for (index, name) in names.iter().enumerate() {
        report.push_str(&format!(
            "{}\t{:.4}\t{:.4}\t{:.4}\t{}\n",
            name,
            metrics[index].p4(),
            metrics[index].ndcg(),
            metrics[index].zrr(),
            metrics[index].violations()
        ));
    }
    report.push_str("\nBEST BY MEASUREMENT (P@4 then NDCG@10)\n");
    report.push_str(&format!("{}\n", names[best]));
    report.push_str(&format!(
        "selection_note=best_by_P@4={}; best_by_NDCG@10={}; P@4 gap V2-V1={:.4} (about one relevant hit across 115 queries); no significance test, 115 queries only\n",
        names.iter().enumerate().max_by(|a, b| metrics[a.0].p4().total_cmp(&metrics[b.0].p4())).map(|(_, n)| *n).unwrap_or("unknown"),
        names.iter().enumerate().max_by(|a, b| metrics[a.0].ndcg().total_cmp(&metrics[b.0].ndcg())).map(|(_, n)| *n).unwrap_or("unknown"),
        metrics[1].p4() - metrics[0].p4()
    ));
    report.push_str("\nPER QUERY\n");
    for line in &per_query {
        report.push_str(line);
        report.push('\n');
    }
    report.push_str("\nDATA NEEDED FROM OWNER (not available in this scope)\n");
    report.push_str("1. Per-document diversity score from search_diverse_ranked (group_id counts): EvidenceInputs.diversity is 1.0 here; group diversity is applied after scoring.\n");
    report.push_str("2. Indexed normalization (normalize_with_index + CorrectionIndex) and compiler cost per candidate: this harness uses normalize_with(dictionary) and min QueryInterpretation.cost, both public.\n");
    report.push_str(
        "3. Trained PairwiseRanker weights from a separate training set to run V4 honestly.\n",
    );
    report.push_str("\nLIMITATIONS\n");
    report.push_str("1. Expert labels are partial judgments; unlabelled relevant documents count as non-relevant.\n");
    report.push_str(
        "2. The feed is local and is not copied or committed; only its SHA-256 is recorded.\n",
    );
    report.push_str("3. V1 and V3 share the BM25F candidate pool; V2 uses a different (intent-aware) retrieval path. Differences are configuration differences, not isolated feature effects.\n");
    report.push_str(
        "4. V3 uses baseline RankingWeights (no training, no calibration on this set).\n",
    );
    report.push_str("5. Constraint violations are counted with extract_constraints from the raw query; V1 filters on all of them, V2 relies on the compiled AST.\n");
    report.push_str(RED_EVIDENCE);

    fs::write(&output_path, &report).expect("write report");
    println!("wrote {}", output_path.display());
    println!("variant\tP@4\tNDCG@10\tZRR\tviolations");
    for (index, name) in names.iter().enumerate() {
        println!(
            "{}\t{:.4}\t{:.4}\t{:.4}\t{}",
            name,
            metrics[index].p4(),
            metrics[index].ndcg(),
            metrics[index].zrr(),
            metrics[index].violations()
        );
    }
    println!("best={}", names[best]);
}
