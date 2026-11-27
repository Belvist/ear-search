# Запись о коммите Foundation

- Коммит: `d28e90b` — "Foundation: canonical document, own index format and language engine".
- Remote: `https://github.com/Belvist/ear-search.git`, ветка `main` запушена; локальный HEAD совпадает с `refs/heads/main` на remote. `gh auth` восстановлен через device-flow (`Belvist`, scopes `gist, read:org, repo`).
- Источники Earflow: `Belvist/earflow` @ `736ebc54f748ac29f8ff0502463f29453c0d4846`; полные копии удалены из публичного репозитория, остались производные векторы и атрибуция в `research/references/earflow/README.md`.
- Проверки на этом дереве: `cargo test` — 112 passed в текущем дереве (на момент исходного коммита было 33), exit 0; `cargo fmt --check` — exit 0; `cargo clippy --all-targets -- -D warnings` — exit 0.
- RED-прогоны: 4 инварианта, каждый с exit 101 до исправления и exit 0 после.
- Сырые логи: `2026-11-27-verification.log`, `2026-11-27-review-fixes-verification.log` и файлы `red*.log`, `green.log`, `fmt.log`, `clippy.log` в этом каталоге.
- Ревью: 4 субагента (`general`); P0/P1/P2 закрыты, P3 из финального ревью закрыты.
