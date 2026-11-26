# Справочные исходники Earflow (read-only)

Источник: приватный репозиторий `Belvist/earflow`, коммит
`736ebc54f748ac29f8ff0502463f29453c0d4846`.

Файлы скопированы **только как доказательство происхождения и тест-векторы**.
Они не собираются, не импортируются и не находятся в поисковом контуре.
Единственный источник истины для поиска остаётся `src/`.

| Файл | Что извлечено |
| --- | --- |
| `backend/search-service/internal/textnorm/textnorm.go` | ё→е, свёртка латинских акцентов, обмен раскладки в обе стороны, таблицы транслитерации, лимит 120 символов |
| `backend/search-service/internal/textnorm/textnorm_test.go` | тест-векторы для вышеуказанных преобразований |
| `frontend/src/search/searchCore.js` | точное совпадение > префикс > подстрока; детерминированный порядок |
| `frontend/src/search/searchCore.selftest.js` | сценарии: ё→е, префикс, приоритет точного названия, пустой запрос |
| `backend/ranking-service/internal/ranking/ranking.go` | идея многокомпонентного ранжирования — отложено до блока 4 |
| `backend/recommendations-service/services/engineV2/ranking.js` | поведенческие коэффициенты — отложено до блока 4 |
| `backend/search-service/internal/indexer/indexer.go` | фоновые обновления — отложено до блока 2 |
| `backend/search-service/internal/migrate/migrate.go` | очередь изменений — отложено до блока 2 |

## Что уже перенесено в Rust

- `src/document.rs`: свёртка `ё` и латинских акцентов в единой токенизации.
- `src/language/mod.rs`: `swap_keyboard_layout`, `transliterate_cyrillic`,
  `transliterate_latin`, лимит запроса 120 символов с сохранением исходной формы,
  расширение списка слов для исправления раскладки.
- `src/api.rs`: префиксное расширение терминов (из `searchCore.js`).
- `tests/language_goldens.rs`, `tests/foundation.rs`: векторы из
  `textnorm_test.go` и `searchCore.selftest.js`.

## Что не перенесено сознательно

Meilisearch-клиент, SQL/PostgreSQL, JWT/авторизация, HTTP-слой, музыкальные
сущности и поведенческие таблицы Earflow. Это либо не относится к ядру, либо
отложено до соответствующих блоков плана.

Фид Softline в репозиториях `Belvist` поиском кода не найден (`total_count: 0`);
реальный фид так и не передан. Никакие демонстрационные данные не выдаются за фид.
