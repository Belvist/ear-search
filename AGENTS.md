# AGENTS.md — ear-search

Долгосрочная память проекта. Обновлять состояние при каждом значимом изменении.

## Текущее состояние (2026-11-27)

- Репозиторий опубликован: `origin https://github.com/Belvist/ear-search.git`, `main`. `gh auth` восстановлен (`Belvist`, scopes `gist, read:org, repo`).
- Исходники Earflow забраны с SHA `736ebc54f748ac29f8ff0502463f29453c0d4846`, но полные копии удалены из публичного репозитория: не было явного разрешения на публикацию приватного кода. Остались производные тест-векторы и атрибуция в `research/references/earflow/README.md`. Реальный фид Softline получен локально, но не коммитится.
- Блок 1 Foundation готов по поисковому контуру; гейт открыт только до анализа реального фида.
- Блоки 1–4 реализованы; гейт блока 4 по P95 ≤10 мс не пройден (41–44 мс). Блок 5 начат: реальный фид Softline подключён.
- Реальный каталог: 136 040 предложений, 44 601 доступных, 80 269 нулевых цен, 4 413 group_id — контрольные числа совпали. Адаптер потоковый, фид не коммитится.
- Product Quality Sprint: search-as-you-type с debounce/AbortController/generation id; /suggest через товарный prefix index; intent-aware retrieval (объект до характеристик); RED `red-intent-retrieval.log`, `red-partial-analytics.log`; E2E `docs/verification/e2e-search-as-you-type.md`.
- Final Acceptance: валидатор ограничений применяется ко всем кандидатам; тёмный UI по референсу; 30 префиксных цепочек (23 с приоритетом ≥85); 115 экспертных запросов. Quality gate: «сервер», «сервак», «сервре», «cthdth», «сервер без подписки» → 4 Hardware; «сервер DDR5» → 2 (DDR4 отклонён); «сервер до 300к» → 0 (нет серверов в бюджете); «SYS-621P-TRT» → точный товар. Остатки: «ОС для сервера» и «замена VMware» → 0, «серверное ПО»/антивирус → 3. Language Intelligence: раскладка до токенизации, CorrectionIndex, каталожные псевдонимы; category-aware извлечение без широких anchor. Final Ranking: Evidence V2 с реальным BM25F/стоимостью исправления, один языковой проход, кандидаты по баллу, один поиск для partial, фильтры до Top-K, отдельные альтернативы и рекомендации с provenance. Регрессия 115: EAR P@4 0,2565 > Exact 0,2413, NDCG@10 0,4338 < 0,4367, ZRR 0,0609, 0 нарушений. Слепая 171: EAR P@4 0,1360 — ухудшение, преимущество не доказано. fair-comparison (286, одинаковые фильтры): EAR strict P@4 0,1879 < BM25F 0,2194. Стресс 1303: p95 287,75 мс, HTTP 1194 мс; /suggest p95 0,87–2,18 мс; цель ≤100 мс не достигнута; ADR-0015. UI переработан по второму референсу (фото в светлых областях, текст снизу, текстовые подсказки): ADR-0013, скриншоты `docs/verification/screenshots/`, RED-разбор 29 пустых выдач `research/results/zero-result-analysis.txt` (10 ложных ограничений исправлено, 19 — пустой пул кандидатов).
- 381 тест, fmt и clippy проходят. EAR Agent: tool calling поверх ядра, 7 инструментов, валидация ответа по каталогу, fallback без ключа; OpenRouter key только в env; ADR-0016. Сырые замеры: `research/results/softline-*.txt`, `block4-*.txt`.
- Полные копии Earflow остаются в истории коммитов `1d57bb0` и `14d9d2b`; переписывание истории без явного разрешения не выполнялось.

## Единые источники истины

- Формат документа: `src/document.rs`. Адаптеры обязаны преобразовать вход в `Document`.
- Формат индекса: `docs/ADR/ADR-0002-index-format.md` (`EARIDX03`) + `src/index/mod.rs`. Чтение/запись — через `src/storage.rs`.
- Токенизация: `src/document.rs::tokenize`. Одинаковая для индекса, эталона и запросов.
- Ранжирование: `src/index/bm25f.rs`. Эталон: `src/index/reference.rs`.
- Правила нормализации: `src/language/mod.rs` + `tests/language_goldens.rs`.
- Статус блоков: `docs/ENGINEERING_PLAN.md`; решения: `docs/ADR/`.

## Решения

- ADR-0001: ядро без внешних зависимостей (std only).
- ADR-0002: `EARIDX03`, atomic snapshot через уникальный temp + rename + fsync; старые `EARIDX02` пересобираются.
- ADR-0003: нормализация по ТЗ + векторы Earflow; исходники не исполняются в ядре.
- ADR-0004: BM25F по полям, Top-K куча, Block-Max WAND, адаптивный планировщик. Порог WAND поднят по синтетическому замеру (WAND проиграл Top-K).
- ADR-0005: единый контракт `compiler/ast.rs`; Query Lattice, стоимость преобразований, план на интерпретацию, фильтры внутри исполнителя.
- Snapshot хранит fingerprint содержимого; поиск использует исходную форму, каноническую форму и альтернативы (уверенность ≥ 0.35); оценка документа — максимум по вариантам, вес интерпретации = confidence / (1 + cost), префикс обесценен коэффициентом 0.3.

## Команды

- `cargo test` — property-тесты BM25F/WAND/Top-K, goldens, filters, round-trip, конкурентность, corruption.
- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`.
- `cargo run --release --example bench_search_core` — синтетический замер.

## Запреты

- Не добавлять Elasticsearch/Meilisearch/Tantivy/Qdrant/PostgreSQL в поисковой контур.
- Не добавлять эмбеддинги, трансформеры, LLM в обработку запросов.
- Не выдавать синтетические данные за реальный фид; не делать заявок о качестве без размеченной выборки.
- Не начинать UI, обучение весов и рекомендации до гейтов блоков 1–2.
- Не заменять исходную форму запроса без сохранения альтернатив и уверенности.

## Инварианты

- Каждый оптимизированный путь имеет эталон полного перебора и property-тест равенства.
- Явные фильтры — жёсткие; нарушений быть не должно.
- Индекс детерминирован; snapshot обновляется атомарно и не блокирует чтение.
- Повреждённые varint/счётчики отклоняются до выделения памяти.

## Ревью

- Ревью №1: 5 P1 + 2 P2 (freshness snapshot, `.tmp`, альтернативы, decimal, varint, allocations, corruption) — исправлены.
- Ревью №2: P2/P3 (лимиты `build`, reader-тест, fingerprint=0, FP-цена, DP, 32-bit, порог) — исправлены.
- Ревью №3: 3 P3 (32-bit счётчики, `doc_len`, fingerprint=0) — исправлены.
- Ревью №4 (Earflow-порт): 2 P1 (ранжирование префиксов, ложный golden) и 2 P2 (раскладка, транслитерация) — исправлены.
- Ревью №5 (Search Core): P0 в WAND, P1 фильтры после Top-K, P1 префикс с высоким IDF, P2 голод exact-length ведра, P3 валидация `contribution` — исправлены.
- Блок 3: направления A (language/lattice), B (compiler), C (knowledge) работали параллельно по зафиксированным контрактам `compiler/ast.rs`; D (execution/optimizer/api) и интеграция — централизованно. Каждый агент провёл self-review.
- Ревью блока 3: P0 регистр сущностей (`Kingston` → `[]`), P1 отрицания и неиспользуемые связи, P2 канонизация единиц/атрибутов и замер legacy-пути, P3 документация — исправлены; добавлены тесты и RED (`red-negation.log`, `red-relation-edge.log`).
- Блок 4: A/B (Execution V2 и индексы) и F (замеры) сделаны централизованно; C (ranking/learning), D (suggest), E (recommendations) — параллельно по контрактам; интеграция после ревью.
- Ревью Performance Recovery: P1 обход фильтра (excluded + пустой base) и negation-only AND, P2 рассинхрон бенчмарков и отсутствие alloc-артефакта, P3 ключи атрибутов и вложенный Exclude — исправлены; RED `red-exclude-filter.log`, `red-multi-not.log`.
- Ревью DAAT: P0 OR внутри AND терял документы, P1 OR двух дополнений, P1 candidate-driven игнорировал AND, P2 разница дополнений — исправлены; RED `red-nested-or-mode.log`, `red-two-complements.log`. P3: тест разницы закрыл все 4 строки таблицы.
- Финальная оптимизация: RED `red-daat-missing-term.log`, `red-or-filter-zero.log`, `red-exclusion-fold.log` подтвердили дефекты до исправления.
- Exact Bounded Retrieval: RED `red-range-bound.log`, `red-bound-weight.log`; bounded DAAT проигрывает exact и отключён (ADR-0010).
- Блок 5: RED `red-group-diversity.log` (group_id), реальный фид импортирован; control numbers совпали; quality gate и screenshot UI проверены (ADR-0011).
- RED-прогоны: индекс == перебор, stale snapshot, varint, лимиты `build`, WAND upper bound, WAND multi-block, фильтрация внутри исполнителя, стоимость интерпретации, семантика OR, отрицание, связи, рекурсия AST, AND-fallback, бренд в названии, union dedup, lazy exclude — все exit 101 до исправления.

## Открытые блокировки

- Анализ реального фида Softline и адаптер `adapters/softline`: без него нельзя проверить понимание реальных запросов.
- P95 ≤ 10 мс на 1 млн не достигнут: 41 мс после финальной оптимизации, 1 поток; исходные 1,04 с — историческая база.
- Precision@4/NDCG@10 и сравнение с внешними движками — не проводились.
- Калибровка весов на реальных данных и UI — блок 5; Pairwise Learning уже реализован на синтетике.
