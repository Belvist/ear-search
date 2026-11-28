# Материалы для конкурсной заявки

Репозиторий: https://github.com/Belvist/ear-search
Финальный коммит решения: `c1d373e0256503fd8dd1da5d56e83032bcb41aa6`

## Расчёт стоимости эксплуатации

Файл: `ear-search-operating-cost.xlsx` (4 листа: `Parameters`, `Calculation`,
`Scenarios`, `Sources`). Все числа на листах `Calculation` и `Scenarios` —
формулы, редактируемые параметры вынесены на `Parameters`.

Публичная ссылка на скачивание без входа:
https://raw.githubusercontent.com/Belvist/ear-search/main/docs/submission/ear-search-operating-cost.xlsx

Официальный шаблон организатора недоступен без входа в личный кабинет, поэтому
Подготовленные значения нужно перенести в него вручную. Источник тарифа: Selectel VDS
8-16-160, https://selectel.ru/services/vds/ (цена 3 000 ₽/мес — ориентир,
сервер не оплачен).

## Демо-видео

Файл: `ear-search-demo.mp4` (155 секунд, H.264/AAC, русская озвучка и титры,
одна непрерывная запись живого браузера на демо-каталоге). Озвучка: Qwen3-TTS,
голос `bootstrap_vivian_ru` из проекта voiseup (project-bootstrap), не macOS Siri.
Показаны обычный
поиск, EAR Agent с реальным tool calling, читаемый план, отдельные альтернативы
с причинами и аналитическая панель.

Публичная ссылка:
https://raw.githubusercontent.com/Belvist/ear-search/main/docs/submission/ear-search-demo.mp4

Страница с встроенным плеером (видео проигрывается в браузере, не скачивается):
https://belvist.github.io/ear-search/

## Публичный стенд

Сайт: http://82.40.49.83/

## Публичное демо-подмножество каталога

`examples/demo/catalog-demo.jsonl` — 218 реальных предложений Softline из 10
категорий (серверы, память, ноутбуки, сеть, накопители, антивирусы, ПО, ИБП,
процессоры, мониторы). Полный фид не публикуется и не коммитится.

Запуск демо-стенда:

```bash
cargo run --release --example softline_server -- ./demo-index examples/demo/catalog-demo.jsonl
```

`/health` возвращает `{"ok":true,"documents":218}`.
