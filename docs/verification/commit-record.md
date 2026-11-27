# Запись о коммите Foundation

- Коммит: `d28e90b` — "Foundation: canonical document, own index format and language engine".
- Remote: `https://github.com/Belvist/ear-search.git`, ветка `main` запушена; локальный HEAD совпадает с `refs/heads/main` на remote. `gh auth` восстановлен через device-flow (`Belvist`, scopes `gist, read:org, repo`).
- Источники Earflow: `Belvist/earflow` @ `736ebc54f748ac29f8ff0502463f29453c0d4846`; полные копии удалены из публичного репозитория, остались производные векторы и атрибуция в `research/references/earflow/README.md`.
- Проверки на этом дереве: `cargo test` — 154 passed в текущем дереве (на момент исходного коммита было 33), exit 0; `cargo fmt --check` — exit 0; `cargo clippy --all-targets -- -D warnings` — exit 0.
- RED-прогоны: 19 инвариантов (индекс == перебор, stale snapshot, varint, лимиты `build`, WAND upper bound, WAND multi-block, фильтрация в исполнителе, стоимость интерпретации, OR, отрицание, связи, рекурсия AST, AND-fallback, бренд в названии, fast-path AND, union dedup, lazy exclude, excluded+filter, multiple NOT), каждый с exit 101 до исправления и exit 0 после; коды зафиксированы в `red*.log`.
- Сырые логи: `2026-11-27-verification.log`, `2026-11-27-review-fixes-verification.log` и файлы `red*.log`, `green.log`, `fmt.log`, `clippy.log` в этом каталоге.
- Ревью: субагенты `general` после каждого блока; все P0/P1/P2/P3, найденные до текущего дерева, закрыты. Новые находки фиксируются в ADR текущего блока.
