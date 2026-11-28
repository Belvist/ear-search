# Blind control sample — protocol (base commit 71783e6)

## Purpose

The 115 queries in `datasets/expert-queries.jsonl` were used for diagnosis and
weight/gate tuning. They are a **regression set**, not an unbiased holdout.
This document defines the independent blind control sample in
`datasets/blind-queries.jsonl` (171 queries) and how it was labelled.

## What is in the sample

- 171 new queries, 29 product categories, all ten kinds: ordinary, slang,
  typo, layout (wrong keyboard layout), prefix, brand, SKU, characteristic,
  price, negation.
- Zero overlap with the 115 regression queries:
  exact string overlap = 0, normalized overlap (lowercase, non-alphanumerics
  removed) = 0, expected-SKU overlap = 0. Check command:
  `python3` comparison of both JSONL files (see `research/results/stress-search.txt`,
  section `BLIND DATASET CHECKS`).
- Products are different from the regression set: office printers and
  cartridges, UPS batteries, IP cameras/intercoms, NAS, headsets/webcams,
  portable disks, power tools, office chairs, CAD/GIS, developer tools,
  graphics/design utilities, disk utilities, system programs, multimedia,
  SaaS, navigation maps, AI software, telephony, 3D printing, USB accessories,
  monitors-all-in-one/desktops, PSU/GPU components, office/e-learning software,
  remote access, retail scanners, e-books.

## Label provenance

- Source of **every** label: the real local feed
  `<feed>` (SHA-256 recorded in
  `research/results/stress-search.txt` and `research/results/blind-comparison.txt`).
  Labels are `vendorCode` values read from `<offer>` elements. For 35 software
  offers that have no `<vendorCode>` in the feed, the label is the exact
  `<name>` string in `expected_title` (the unmodified comparison harness
  supports this fallback). Selection used only the feed's own `<name>`,
  `<categoryId>` path, `<price>`, `<vendor>`, `<group_id>` and `available`
  attributes.
- Who labelled: the evaluating subagent, mechanically, from those feed
  attributes, **before** running EXACT / BM25F / EAR on this sample. No human
  relevance judgement was used in this run; the owner remains the final
  arbiter if a judgment is disputed.
- There is **no historical Softline traffic**: no query logs, clicks, cart
  events or user sessions from the real shop exist locally. The 115 expert
  queries and these 171 blind queries are authored/derived from the catalogue.
  Nothing in this dataset is behavioural data.

## Blind pooled-judgment protocol

1. For each query, collect the top results of all three systems, merge them
   into one pool, deduplicate by SKU, and shuffle with a fixed seeded RNG.
2. Replace system identity with random masked IDs generated as
   `SYS-<sha256("ear-blind-v1|<system>")[0..4]>`:
   EXACT = `SYS-11d2`, BM25F = `SYS-ed69`, EAR = `SYS-57f1`. The mapping is
   generated, not stored in the dataset; the labeler never sees which system
   returned an item.
3. Present each pooled item as a masked ID
   `ITEM-<sha256("ear-blind-v1|<sku>")[0..12]>` plus the feed's title, vendor,
   price and category. Label relevance to the query text only.
4. Store the verdict separately from system identity: `judgment.mask` in the
   JSONL is `sha256("ear-blind-judge-v1|<sorted(expected_sku + expected_title>)")[0..12]`,
   and `judgment.pool = "merged-unknown-system"`. The plain `expected_sku`
   / `expected_title` fields are the decoded form required by the unmodified
   `examples/comparison.rs`; they contain feed SKUs/titles only, never system
   names or ranks.
5. In this particular run step 1-3 were **not** executed as a separate human
   pass: labels were derived from feed rules before any system was run, which
   is strictly blind with respect to system outputs. The pooled procedure is
   the protocol to use if a human labeler is added later.

## Partial judgments

A query has at most five labelled SKUs. A relevant document that was not
labelled is counted as non-relevant for all three systems. P@4 and NDCG@10 are
therefore **lower bounds**, comparable only because the same truncated
judgment set is applied to every system.

## Equal hard filters

All three systems are checked with the **same** extractor
`ear_search::compiler::constraints::{extract_constraints, document_satisfies}`
from the raw query. Important caveat: `examples/comparison.rs` counts
violations for EXACT and BM25F with that extractor but does **not** remove
violating documents from their result lists; only EAR filters at retrieval
time. The report therefore measures a shared filter definition, not equal
filtered result sets. This caveat is carried into
`research/results/blind-comparison.txt`; do not claim "identical hard filters
applied to all three rankings" without changing that harness.

## Report caveats

- `examples/comparison.rs` is unmodified and hardcodes the header
  "EXPERT COMPARISON (expert-authored labels, NOT user history)" and
  `label_source=EXPERT`. In the blind run those strings describe the harness,
  not this dataset: the 171 labels here are **feed-derived** by the procedure
  above, not expert-authored. The corrected provenance is appended to
  `research/results/blind-comparison.txt`.
- `research/results/stress-search.txt` was measured on a shared Apple M5 host
  while other agents were compiling and testing; consecutive runs showed
  large variance. All numbers there are raw observations of one run, not a
  stable benchmark, and no speedup arithmetic is applied.

## Leakage / training check

- No source, test, web, ADR, README or AGENTS file was modified. Only the
  five files listed in the task scope were written.
- No weight fitting, calibration, embedding, model or suggestion rule was
  trained or tuned on this sample. It is read only by
  `examples/comparison.rs` and `examples/stress_search.rs`.
- The masks hide system identity, not SKU secrecy: SKUs can be re-derived by
  enumerating the local feed. That is intentional — reproducibility matters
  more than hiding the catalogue.
- The feed is never copied into the repository; only SHA-256 and control
  numbers are persisted.

## Reproduction

```sh
cargo run --release --example comparison -- \
  <feed> \
  datasets/blind-queries.jsonl \
  <tmp>/ear-blind-index \
  research/results/blind-comparison.txt

cargo run --release --example stress_search -- \
  <feed> \
  <tmp>/ear-stress-index \
  research/results/stress-search.txt
```
