# ADR-0007 — Performance Recovery блока 4

Дата: 2026-11-27. Статус: оптимизация проведена, гейт не пройден.

## Профиль (измерено, не оценка)

Agent A снял реальный CPU-профиль macOS `sample` на 100k документах и
1 млн запросов в одном потоке. Сырые файлы:
`research/results/profile-sample.txt`, `profile-run.log`,
`profile-summary.txt`, `profile-alloc.txt`.

Ключевое наблюдение: **~40% sampled time** приходилось на `HashMap::insert`,
`RandomState::hash_one`, `Sip13Rounds::write` и рост `RawTable` внутри
`ExecutionContext::posting` и операций evaluator с HashSet. `Index::scores_for_terms`
(индекс/ранжирование) — 4,42%; компилятор/lattice — 3,18%; WAND/Top-K — 0,93%.
То есть узкое место было не в inverse index, а в промежуточных HashSet.

## Что изменено

1. `CandidateSet` — отсортированный `Vec<u32>` вместо HashSet; пересечения и
   объединения через merge/binary search, без хеширования.
2. `PhysicalPlan::Exclude` — ленивое отрицание: хранятся исключаемые ID,
   а не `AllDocs` на миллион документов; `ast_to_plan(Not)` и `ExcludeBrand`
   используют его.
3. `AttributeIndex::in_range` — бинарные границы по отсортированным значениям
   вместо линейного перебора.
4. `KnowledgeIndex::entity_by_id` — прямой доступ по ID вместо линейного
   `iter().find()`.
5. Evidence Ranking: `exact_sku` — токенное сравнение, `relation_evidence` —
   только для связей из запроса, веса передаются через
   `search_evidence_with_weights`.
6. Независимый эталон `execution::reference` проверяет AST по исходным
   документам, не через `evaluate_plan`; RED для union/dedup и lazy exclude
   (`red-union-dedup.log`, `red-lazy-exclude.log`).

## Результат на том же сценарии

Старый сценарий сохранён по умолчанию (9 повторов, без разогрева):
`EAR_BENCH_REPEATS=30 EAR_BENCH_WARMUP=1` включает расширенный.

| N | p95 до | p95 после (final) | p99 до | p99 после (final) |
| --- | --- | --- | --- | --- |
| 10k | 4,11 мс | 0,83 мс | 8,85 мс | 1,85 мс |
| 100k | 69,2 мс | 41,5 мс | 103 мс | 69,3 мс |
| 1M | 1037 мс | 345 мс | 1899 мс | 728 мс |

Сырые файлы: `research/results/block4-before-fastpath-*.txt` (до),
`research/results/block4-*.txt` (final, канонический сценарий) и
`research/results/block4-expanded-*.txt` (30 повторов + разогрев; p95
0,86 / 14,2 / 241 мс). Замеры сильно шумят: промежуточный прогон давал
189 мс p95 на 1M, финальный — 345 мс. Честный диапазон после оптимизации —
**189–345 мс** на 1M вместо 1037 мс до; это 3–5,5× при идентичном сценарии.
**Цель P95 ≤10 мс не достигнута.**

Аллокации измерены отдельно (`research/results/profile-alloc.txt`): 100k
документов, 5000 запросов, счётчик аллокаций включён. 41044000 вызовов
аллокатора, 15,56 ГБ суммарно, ≈8209 аллокаций и ≈3,1 МБ на запрос.
Эти числа получены с включённым counting allocator (накладные расходы),
поэтому с временными замерами напрямую не сравниваются.

Evidence Ranking измерен отдельно: `research/results/evidence-10k.txt` и
`evidence-100k.txt`, p95 1,20 мс и 4,23 мс.

## История

Приватные исходники Earflow остаются в history коммитов `1d57bb0` и
`14d9d2b`; переписывание истории не выполнялось без явного разрешения.
