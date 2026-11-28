# Публичный демо-стенд EAR Search

Стенд использует **только демо-подмножество** `examples/demo/catalog-demo.jsonl`
(218 реальных предложений из 10 категорий). Полный фид Softline на стенд не
попадает.

## Состав

- `Dockerfile` — multi-stage сборка Rust, финальный образ с бинарником
  `softline_server` и демо-каталогом;
- `docker-compose.yml` — сервис с restart=always и томом для индекса `/data`;
- `setup-vps.sh` — установка Docker/nginx/certbot, клонирование репозитория,
  запуск контейнера и выпуск HTTPS-сертификата.

## Команда развёртывания на Ubuntu VPS

```bash
sudo bash docs/deploy/setup-vps.sh search.example.com admin@example.com
```

После выполнения проверка:

```bash
curl -fsS https://search.example.com/health
# {"ok":true,"documents":218}
curl -fsS 'https://search.example.com/search?q=%D1%81%D0%B5%D1%80%D0%B2%D0%B0%D0%BA'
```

## Развёрнутый стенд

Публичный адрес: **http://82.40.49.83/**

Проверено после развёртывания:

```
curl -fsS http://82.40.49.83/health
# {"ok":true,"documents":218}
curl -fsS 'http://82.40.49.83/search?q=%D1%81%D0%B5%D1%80%D0%B2%D0%B0%D0%BA'
# сервак → Rack-сервер DEPO Storm 3470S2A / E2A / Z1A / U1A
```

Контейнер `ear-search` запущен с `restart=always`; индекс хранится в томе
`ear-search_ear-index`, поэтому после рестарта сервис поднимается без повторного
импорта. Полный фид на стенд не загружался.

## Локальная проверка того же образа

```bash
docker compose up -d --build
curl -fsS http://127.0.0.1:8080/health
```
