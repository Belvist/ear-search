# Provenance of `datasets/verified-relations.jsonl`

Base commit: `0f73def1c743291af54c0aded66af4a4af1426a3`.
Feed: local `<local-feed>` (see `datasets/softline-manifest.md`), plain XML/YML,
`2026-11-25 14:12`, SHA-256 `27eaec9e...cb148` (see `datasets/softline-manifest.md`).
**The feed itself was never copied into the repository and is never committed.**
Only offer ids, public product URLs, titles and attribute values are recorded.

## Extraction method

All values were read directly from `<offer>` elements of the real feed with a
streaming reader (no external services, no manufacturer guesswork):

```bash
python3 - <<'PY'
import re
p = '<local-feed>'  # path from datasets/softline-manifest.md, never committed
ids = {'419489', '426532', '250639', '424541', '447005', '479545',
       '82167', '321853', '362172', '370916', '366614', '42950',
       '42951', '42956', '413762'}
cur = None
with open(p, encoding='utf-8') as f:
    for line in f:
        if '<offer ' in line:
            oid = re.search(r'id="([^"]+)"', line).group(1)
            cur = (oid, [line], oid in ids)
        elif cur is not None:
            cur[1].append(line)
            if '</offer>' in line:
                if cur[2]:
                    print(''.join(cur[1]))
                cur = None
PY
```

Control values: the feed reports `136 040` offers, `44 601` available,
`4 413` `group_id` values, matching `FeedStats` in the manifest.

## Verification rules

1. A relation is `verified: true` only when the cited `confirming_attributes`
   are present on **both** real offers in the feed, or when both offers are in
   the same explicit feed `group_id` with the differing attribute shown.
2. `compatibility_verified: true` is set only when the feed states mutual
   compatibility explicitly: CPU `Сокет` vs cooler `Совместимый сокет`, or UPS
   `Совместимая батарея` vs battery `vendorCode`/name. No inference from
   category, vendor or price.
3. `functional_alternative`/`upgraded_configuration`/`similar_item` never claim
   motherboard compatibility. Their notes say `NOT VERIFIED` where the feed
   lacks the platform. `compatibility_verified: false` for those rows.
4. Row 9 (`419489 -> 413762`) is deliberately `verified: false`, with a `note`.
   It demonstrates the negative path and is **excluded** from
   `demo_relations_to_verified`, so it never reaches a product card.
5. No prices, discounts or compatibility claims were invented. Zero feed prices
   on software rows are not copied into the dataset.

## Rows

| # | Source offer -> recommended offer | Kind | Evidence |
| --- | --- | --- | --- |
| 1 | `419489` Intel Core i5-13400 OEM -> `426532` ID-Cooling DK-19 PWM | verified_compatible_accessory | `Сокет=LGA 1700` vs `Совместимый сокет=LGA 1700` |
| 2 | `250639` AMD Ryzen 3 3200G OEM -> `424541` ID-Cooling SE-224-XTS ARGB | verified_compatible_accessory | `Сокет=Socket AM4` vs `Совместимый сокет=Socket AM4` |
| 3 | `447005` AMD EPYC 9334 OEM -> `479545` Ablecom ACL-S22130 | verified_compatible_accessory | `Сокет=Socket SP5` vs `Совместимый сокет=Socket SP5 (LGA 6096)` |
| 4 | `82167` APC Smart-UPS X 2200VA -> `321853` APC battery RBC117 | verified_compatible_accessory | `Совместимая батарея=RBC117` vs `vendorCode=APCRBC117` |
| 5 | `362172` Kingston ValueRAM 16 GB -> `370916` Foxline 16 GB | functional_alternative | identical DDR4-3200/16 GB/DIMM 288-pin/non-ECC/Unbuffered/1.2 В |
| 6 | `370916` Foxline 16 GB -> `366614` Foxline 32 GB | upgraded_configuration | same family, `16 ГБ` -> `32 ГБ` |
| 7 | `42950` UltraEdit commercial 24 -> `42951` commercial 49 | upgraded_configuration | `group_id=41003`, `24` -> `49` users |
| 8 | `42950` UltraEdit commercial 24 -> `42956` academic 24 | similar_item | `group_id=41003`, commercial -> academic |
| 9 | `419489` Intel Core i5-13400 -> `413762` Kingston DDR5-5600 | verified_compatible_accessory | **NOT VERIFIED**: no socket/board evidence for 5600 MHz; not exposed |

Eight rows are `verified: true` (requirement: at least five), four kinds are
represented, one row is an explicit NOT VERIFIED probe.

## Public APIs to wire into the product card

All relation logic lives in `src/recommend/source.rs`. The integrating owner
later wired it into `api.rs` and `/product`; the frozen UI was not changed:

```rust
pub const MIN_EXACT_MATCHES: usize = 4;
pub enum RelaxReason { OverBudget{..}, DifferentManufacturer{..},
                       DifferentMemoryType{..}, DifferentConfiguration{..} }
impl RelaxReason { pub fn code(&self) -> &'static str; pub fn describe(&self) -> String; }
pub struct RelaxationAttempt { pub constraint: String, pub requested: String, pub actual: String }
impl RelaxationAttempt { pub fn new(..) -> Self; pub fn classify(&self) -> Option<RelaxReason>; }
pub struct Alternative { pub doc_id: u64, pub reasons: Vec<RelaxReason> }
pub struct ExactMatchShortfall { pub minimum: usize, pub actual: usize }
pub fn exact_match_shortfall(actual: usize) -> Option<ExactMatchShortfall>;
pub struct AlternativesChannel { pub exact_matches: Vec<u64>,
    pub alternatives: Vec<Alternative>, pub total_matches: usize }
impl AlternativesChannel { pub fn new(exact: Vec<u64>, alt: Vec<Alternative>) -> Self;
                           pub fn shortfall(&self) -> Option<ExactMatchShortfall>; }

pub enum DemoRelationKind { FunctionalAlternative, SimilarItem,
    UpgradedConfiguration, VerifiedCompatibleAccessory }
impl DemoRelationKind { pub fn as_str(self) -> &'static str;
    pub fn parse(&str) -> Option<Self>; pub fn engine_kind(self) -> RelationKind; }
pub struct DemoRelation { /* ids, titles, kind, flags, URLs, date, attributes,
                             explanation, optional note */ }
pub fn load_demo_relations(&str) -> Result<Vec<DemoRelation>, DemoRelationError>;
pub fn validate_demo_relations(&[DemoRelation]) -> Result<(), DemoRelationError>;
pub fn embedded_demo_relations() -> Result<Vec<DemoRelation>, DemoRelationError>;
pub fn demo_relations_for(&[DemoRelation], &str) -> Vec<&DemoRelation>;
pub fn demo_relations_to_verified(&[DemoRelation], &[Document]) -> Vec<VerifiedRelation>;
```

Suggested wiring for a card with `offer_id`:

```rust
let relations = ear_search::recommend::source::embedded_demo_relations()?;
let rows = ear_search::recommend::source::demo_relations_for(&relations, &offer_id);
let verified = ear_search::recommend::source::demo_relations_to_verified(&relations, &catalogue);
let recs = ear_search::recommend::source::recommend_for(&anchor, &catalogue, &verified, 8);
```

`recommend_for` converts outgoing `RelationKind::Compatible` into
`RelationKind::CrossSell` (existing behaviour, unchanged); incoming compatible
relations are also read symmetrically. `VerifiedCompatibleAccessory` rows reach
the engine as `Compatible`, `UpgradedConfiguration` as `Upsell`, and both
analogue kinds as `Alternative`.

Alternatives channel: call `RelaxationAttempt::classify()` for each candidate
constraint; `None` means either "not relaxed" or "forbidden to relax" — use
`NON_RELAXABLE_CONSTRAINTS` to document that distinction. Feed the successful
attempts into `AlternativesChannel::new`; `shortfall()` fires when fewer than
four exact matches remain, so the UI can report the shortfall and show the
alternatives separately.

## Verification performed

- `cargo test --lib recommend::source::tests -- --nocapture` — 8 passed, 0 failed
  (GREEN), including the NOT VERIFIED exclusion and the engine hand-off.
- `cargo test --lib recommend::source::tests::...` with
  `let total_matches = exact.len();` temporarily substituted in an isolated
  verification copy — the shortfall test failed with `left: 3, right: 4` and
  exit code 101 (RED); the line was restored and the suite passed again.
  See `research/results/recommendations-demo.txt`.
- Final full run in that isolated copy at the base commit: `cargo test --lib`
  — 106 passed, 0 failed; `rustfmt --check` and `cargo clippy --lib -- -D warnings`
  — clean. The isolated copy was deleted afterwards.
- After the integrating owner fixed an unrelated compile error in
  `src/ranking/evidence_v2.rs`, the working tree also passed
  `cargo test --lib` (106 passed, 0 failed) and the scoped source tests.
- Final integrated tree: `cargo test` — 370 passed; `cargo clippy --all-targets
  -- -D warnings` and `cargo fmt --check` — clean. Only `verified:true` rows are
  emitted by `/product`; the NOT VERIFIED probe stays in the dataset but is
  never presented as a confirmed recommendation.
