# rust-payment-webhooks

Идемпотентный приём платёжных вебхуков на Rust: проверка HMAC-SHA256 по сырому телу, защита от повторов и конфликтов суммы, конечный автомат платежа, метрики Prometheus и in-memory ledger.

[![ci](https://github.com/ibuildrun/rust-payment-webhooks/actions/workflows/ci.yml/badge.svg)](https://github.com/ibuildrun/rust-payment-webhooks/actions/workflows/ci.yml)

## Что решает

Платёжный провайдер может доставить одно событие несколько раз, прислать событие с другой суммой или опоздать с событием после терминального статуса. Сервис принимает вебхук только при валидной подписи и применяет его ровно один раз:

- `X-Signature: sha256=<hex>` проверяется по исходным байтам тела через HMAC-SHA256 и constant-time сравнение;
- повтор события с тем же `event.id` и тем же телом возвращает `duplicate` и не меняет платёж; изменённое тело с тем же `id` даёт `409 event_id_conflict`;
- несовпадение суммы или валюты возвращает `409` без изменения платежа;
- переход `paid -> failed` и `failed -> paid` запрещён;
- повторное успешное или неуспешное событие с новым `id` для уже терминального платежа возвращает `already_paid` или `already_failed`;
- создание платежа идемпотентно по заголовку `Idempotency-Key`; повтор с тем же телом возвращает тот же платёж, повтор с другой суммой или валютой даёт `409 idempotency_conflict`.

## Архитектура

```mermaid
flowchart LR
    M[Merchant] -->|POST /payments<br/>Idempotency-Key| API[Axum API]
    P[Payment provider] -->|POST /webhooks/payments<br/>X-Signature| API
    API --> HMAC[HMAC-SHA256 verify]
    HMAC --> L[Ledger: Mutex + HashMap]
    API --> MET[/metrics/]
    L --> DB[(in-memory state)]
```

Модули:

- `src/store.rs` - ledger, идемпотентность, состояния платежа и применения событий;
- `src/webhook.rs` - проверка подписи и обработчик вебхука;
- `src/payments.rs` - создание и чтение платежей;
- `src/error.rs` - единый JSON-формат ошибок;
- `src/metrics.rs` - счётчики Prometheus;
- `src/state.rs`, `src/config.rs`, `src/lib.rs`, `src/main.rs` - состояние, конфигурация, роутер и запуск.

## Быстрый старт

Через Docker Compose:

```bash
WEBHOOK_SECRET=local-demo-secret docker compose up --build
```

Секрет обязателен: без `WEBHOOK_SECRET` в окружении или `.env` Compose остановится с подсказкой, а не запустится с публичным значением по умолчанию.

Локально через Cargo (Rust 1.85+):

```bash
export WEBHOOK_SECRET=local-demo-secret
cargo run --locked
```

Проверка:

```bash
curl -s http://127.0.0.1:8080/healthz

curl -s -X POST http://127.0.0.1:8080/payments \
  -H 'Content-Type: application/json' \
  -H 'Idempotency-Key: order-1' \
  -d '{"amount_minor":250000,"currency":"RUB"}'
```

Ответ создания:

```json
{"payment":{"id":"pay_1","amount_minor":250000,"currency":"RUB","status":"pending","event_id":null},"idempotent_replay":false}
```

Подписанный вебхук (пример для macOS/Linux с `openssl`):

```bash
BODY='{"id":"evt_1","type":"payment.succeeded","payment_id":"pay_1","amount_minor":250000,"currency":"RUB"}'
SIG=$(printf '%s' "$BODY" | openssl dgst -sha256 -hmac "$WEBHOOK_SECRET" -hex | sed 's/^.*= //')

curl -s -X POST http://127.0.0.1:8080/webhooks/payments \
  -H 'Content-Type: application/json' \
  -H "X-Signature: sha256=$SIG" \
  -d "$BODY"
```

Ожидаемый ответ: `{"status":"settled","payment_id":"pay_1","payment_status":"paid"}`. Повторите тот же запрос и получите `{"status":"duplicate",...}`.

## API

### `POST /payments`

Заголовок `Idempotency-Key` обязателен, 1-200 символов. Тело: `{"amount_minor": <положительное целое>, "currency": "<3 буквы>"}`. Валюта приводится к верхнему регистру.

Ответы:

- `201` - платёж создан;
- `200` - повтор того же запроса, `idempotent_replay: true`;
- `400` - неверный JSON, сумма, валюта или отсутствует ключ;
- `409 idempotency_conflict` - тот же ключ с другой суммой или валютой;
- `413` - тело больше лимита.

### `GET /payments/{id}`

Возвращает `{"payment": {...}}` или `404`.

### `POST /webhooks/payments`

Заголовок `X-Signature: sha256=<hex>` (принимается и просто `<hex>`). Тело:

```json
{"id":"evt_1","type":"payment.succeeded","payment_id":"pay_1","amount_minor":250000,"currency":"RUB"}
```

Поддерживаемые типы: `payment.succeeded`, `payment.failed`.

Ответы:

- `200` - `settled`, `duplicate`, `already_paid` или `already_failed`;
- `400` - невалидный JSON, неизвестный тип события или невалидные поля;
- `401 invalid_signature` - нет подписи или подпись неверна;
- `404` - платёж не найден;
- `409` - `amount_mismatch`, `currency_mismatch`, `invalid_transition`, `event_id_conflict` (тот же `event.id` с другим телом или другим платежом);
- `413` - тело больше лимита.

Ошибки имеют формат `{"error":{"code":"...","message":"..."}}`. Лимит тела проверяется во время чтения запроса, а не после полной буферизации: `413 payload_too_large` всегда приходит как JSON и работает для настроек больше 2 МиБ.

### `GET /healthz` и `GET /metrics`

`/healthz` возвращает `{"status":"ok"}`. `/metrics` отдаёт текстовые счётчики Prometheus: `payment_webhooks_total`, `payment_webhook_duplicates_total`, `payment_webhook_invalid_signature_total`, `payment_webhook_conflicts_total`, `payments_created_total`, `payments_idempotent_hits_total`.

## Конфигурация

| Переменная | По умолчанию | Назначение |
| --- | --- | --- |
| `WEBHOOK_SECRET` | обязательно | Секрет HMAC для вебхуков |
| `BIND_ADDR` | `127.0.0.1:8080` | Адрес прослушивания; в Docker используется `0.0.0.0:8080` |
| `MAX_BODY_BYTES` | `1048576` | Максимальный размер тела запроса |
| `RUST_LOG` | `info` | Уровень логов `tracing-subscriber` |

Если `MAX_BODY_BYTES` задан, но не является положительным целым, сервис завершается с ошибкой конфигурации и кодом `2`.

## Модель состояний

`pending -> paid` по `payment.succeeded`; `pending -> failed` по `payment.failed`. После перехода в `paid` или `failed` платёж терминален. Повтор события с тем же `event.id` и тем же телом возвращает `duplicate`; то же `event.id` с другим телом, суммой, валютой, типом или платежом даёт `409 event_id_conflict`. Новое событие об успехе для `paid` даёт `already_paid`, новое событие об отказе для `failed` даёт `already_failed`, противоположные переходы дают `409 invalid_transition`.

Событие записывается в журнал обработанных только после успешной проверки суммы, валюты и допустимости перехода. Конфликтующие события не занимают `event.id`.

Сервис корректно завершается по `SIGINT` и `SIGTERM` (в том числе как PID 1 в контейнере), оставляя время на дозавершение in-flight запросов.

## Проверка

```bash
make test
make lint
make build
docker build -t rust-payment-webhooks:local .
```

Тесты: 3 модульных теста конфигурации, 12 интеграционных тестов API и тест корректного завершения по `SIGTERM` (`tests/shutdown.rs`). Они покрывают здоровье и все метрики, идемпотентность платежей, подпись HMAC, повтор и изменённый повтор вебхука, неверную подпись, конфликты суммы и валюты, терминальные переходы, повторное использование `event.id` после конфликта, лимит тела с JSON `413` и настройкой выше 2 МиБ, конкурентные создания платежей и события, а также остановку процесса по сигналу.

## Ограничения и следующий шаг

- Ledger хранится в памяти процесса; для продакшена нужны PostgreSQL, уникальные индексы по `idempotency_key` и `event_id` и транзакция на применение события.
- Нет аутентификации на `POST /payments`: сервис рассчитан на запуск во внутренней сети или за API gateway.
- Нет timestamp-окна для отсечения старых подписанных событий; защита от повторов строится на `event.id` и терминальности статуса.
- Для нескольких реплик нужны общий ledger, распределённая блокировка или очередь.
- Лимит тела действует на оба эндпоинта и настраивается через `MAX_BODY_BYTES`; слишком большие запросы не буферизуются целиком.
