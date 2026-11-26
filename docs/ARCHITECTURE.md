# Архитектура EAR Search

## Реализовано в блоке 1 (Foundation)

```
Запрос
  → language::normalize      исходная форма + selected + alternatives
  → document::tokenize       единая токенизация
  → index::Index::search     инвертированный/позиционный индекс
  → index::reference         эталонный полный перебор (только проверка)
  → storage                  atomic snapshot индекса
```

| Модуль | Состояние |
| --- | --- |
| `src/document.rs` | каноническая модель, единая токенизация |
| `src/compression.rs` | varint, дельта-кодирование, строгий декодер |
| `src/language/` | раскладка, Дамерау–Левенштейн, морфология-эвристика, транслитерация, синонимы, единицы |
| `src/index/` | inverted + positional + prefix, эталонный перебор |
| `src/storage.rs` | atomic snapshot (temp + fsync + rename) |
| `src/api.rs` | открыть/пересобрать/искать |
| `src/compiler/`, `optimizer/`, `execution/`, `ranking/`, `knowledge/`, `suggest/`, `recommend/`, `analytics/`, `adapters/` | не начаты |

## Проектируемые модули (блоки 2–5)

- **Query Compiler**: Lexer → Parser → Entity Resolver → Intent Resolver →
  Type Checker → Query Optimizer; несколько интерпретаций для неоднозначных
  запросов; жёсткие фильтры только при высокой уверенности.
- **Adaptive Execution**: Block-Max WAND, MaxScore, Galloping Intersection,
  Bitmap, SIMD, cost-based optimizer. Каждый алгоритм — с эталоном.
- **Evidence Ranking**: сумма признаков-доказательств с вычислимыми верхними оценками
  первого уровня; обучение весов на втором этапе.
- **Knowledge Engine**: типизированные связи с источником, уверенностью и
  датой проверки; не векторное пространство.

## Инварианты

1. Единая модель документа: все адаптеры преобразуют вход в `Document`.
2. Единая токенизация для индекса, запроса и эталонного перебора.
3. Детерминированный индекс и ранжирование; одинаковый вход → одинаковый файл.
4. Любая оптимизация проверяется против эталонного полного перебора.
5. Явные фильтры проверяются отдельно; цена/популярность не делают нерелевантный
   товар релевантным.
6. PostgreSQL, Elasticsearch, Meilisearch, Tantivy, Qdrant и LLM не находятся
   в поисковом контуре; сравнительный стенд — отдельно от ядра.

## Границы

Ядро не знает о Softline. Softline — первый адаптер (>= 4 товара при
достаточном числе подходящих позиций; иначе альтернативы с явным обозначением).
