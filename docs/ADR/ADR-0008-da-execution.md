# ADR-0008 — DAAT executor и SoA hot arrays

Дата: 2026-11-27. Статус: реализовано, гейт P95 ≤10 мс не пройден.

## Контекст

Профиль текущего HEAD (до DAAT) снят заново, потому что старый профиль
Agent A относился к версии с HashSet. Сырые файлы:
`research/results/profile-current-sample.txt`, `profile-current-run.log`.
Из 8210 sample:
- `Index::search_top_k_sorted` — 4851 (59%), накопитель BTreeMap;
- `evaluate_part` — 783 (9,5%);
- `KnowledgeView::find` — 712 (8,7%);
- `search_intelligent_impl` — 546 (6,6%);
- `union_term_lists` + quicksort — ~6%.

Вывод: узкое место — не хеширование (оно уже убрано), а накопление оценок
всех кандидатов и повторная сортировка.

## Решение

1. **DAAT** (`src/execution/daat.rs`): заимствованные posting lists, курсоры
   с монотонным `seek`, pivot-пересечение для AND, k-way слияние для OR,
   ограниченная `TopKHeap` O(k). BTreeMap-путь оставлен как эталон.
   - Pivot для AND = максимальный текущий doc; минимальный pivot приводил
     к бесконечному циклу (RED `red-daat-pivot.log`, exit 124 по timeout).
   - Селективные фильтры: candidate-driven обход малого множества ID.
2. **SoA hot arrays** (`Index::hot_slice`): `doc_ids` и `contributions`
   вынесены в отдельные массивы без изменения дискового формата EARIDX03;
   DAAT не читает позиции и field_tf.
3. **Множества**: `union_term_lists` — настоящий k-way merge через
   `BinaryHeap<Reverse<...>>`; `intersect_term_lists` выбирает линейное
   двухуказательное пересечение или galloping по соотношению длин.
   RED `red-intersect-linear.log` (exit 101) подтвердил ошибку, когда
   result[i] ошибочно добавлялся при `result[i] < other[j]`.
4. **Ленивые дополнения**: `A OR NOT B` остаётся complement set
   `All \ (E \ U)` без материализации AllDocs; двойные отрицания и
   `Difference` с complement покрыты тестами.
5. **Счётчики**: `search_intelligent_k_with_stats` возвращает
   `postings_visited` и `scores_computed`.

## Профиль после DAAT

`research/results/profile-after-daat-sample.txt`, 7652 sample:
`search_daat_with_stats` 2085 (27%), `evaluate_part` 1859 (24%),
`KnowledgeView::find` 1148 (15%), `union_term_lists` 639 (8%),
`search_intelligent_impl` 598 (8%), `TopKHeap::push` 253 (3%).
Накопитель BTreeMap исчез; оставшиеся расходы — логика AST, разрешение
сущностей и построение списков ID.

## Результат (одинаковый сценарий, 9 повторов, без разогрева)

| N | p95 до DAAT | p95 после DAAT+SoA | p99 до DAAT | p99 после DAAT+SoA |
| --- | --- | --- | --- | --- |
| 10k | 0,83 мс | 0,51 мс | 1,85 мс | 0,60 мс |
| 100k | 41,5 мс | 6,28 мс | 69,3 мс | 7,31 мс |
| 1M | 345 мс | 66,3 мс | 728 мс | 70,6 мс |

Сырые файлы: `block4-before-daat-*.txt`, `block4-before-soa-*.txt`,
`block4-*.txt`. Ускорение p95 на 1M относительно предыдущего замера — 5,2×.
**Цель P95 ≤10 мс не достигнута** (остаётся ~6,6×).

## Оставшиеся измеренные узкие места

`evaluate_part` (~24%), `KnowledgeView::find` (~15%) и `union_term_lists`
(~8%). WAND оформлен как дополнительный путь и не включается в основной
контур без дифференциального доказательства блок-отсечения.
