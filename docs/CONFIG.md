# Configuration

## Worker variables (`src/config.rs` & secrets)

Application defaults live in `src/config.rs` (`AppConfig::from_lookup`). Sensitive values are set as Cloudflare secrets (`cf workers secrets update <NAME> --worker escruta-core --type secret_text`) or in `.dev.vars` locally for `cf dev`. Cloudflare loads `.dev.vars` automatically.

| Variable                             | Description                                                                                                   | Default                 |
| ------------------------------------ | ------------------------------------------------------------------------------------------------------------- | ----------------------- |
| `ESCRUTA_INTERNAL_SECRET`            | Shared secret authenticating edge-blocked `/internal/jobs/*` routes (not used for WebSocket tickets)          | (Dev default if unset)  |
| `ESCRUTA_DB_URL`                     | SurrealDB 4 / SurrealDB Earth URL (`https://`, `http://`, `wss://`, `ws://`; WS mapped to HTTP(S) on Workers) | `http://localhost:8000` |
| `ESCRUTA_DB_NAMESPACE`               | SurrealDB namespace                                                                                           | `main`                  |
| `ESCRUTA_DB_DATABASE`                | SurrealDB database                                                                                            | `main`                  |
| `ESCRUTA_DB_USER`                    | SurrealDB username (ignored when `ESCRUTA_DB_TOKEN` is set)                                                   | `root`                  |
| `ESCRUTA_DB_PASSWORD`                | SurrealDB password                                                                                            | `root`                  |
| `ESCRUTA_DB_TOKEN`                   | Optional SurrealDB JWT/Bearer token (takes precedence over user/password)                                     |                         |
| `ESCRUTA_AI_BASE_URL`                | OpenAI-compatible AI provider base URL                                                                        | (Required)              |
| `ESCRUTA_AI_API_KEY`                 | AI provider API key                                                                                           | (Required)              |
| `ESCRUTA_AI_MODEL`                   | Chat/generation model ID                                                                                      | (Required)              |
| `ESCRUTA_AI_SESSION_HEADER`          | Optional custom session/routing header name (also sent to the embeddings endpoint)                            |                         |
| `ESCRUTA_AI_SESSION_ID`              | Value for the custom session header                                                                           |                         |
| `ESCRUTA_EMBEDDING_MODEL`            | OpenAI-compatible embedding model ID (empty disables embeddings)                                              |                         |
| `ESCRUTA_EMBEDDING_BASE_URL`         | Optional embeddings base URL                                                                                  | `ESCRUTA_AI_BASE_URL`   |
| `ESCRUTA_EMBEDDING_API_KEY`          | Optional embeddings API key                                                                                   | `ESCRUTA_AI_API_KEY`    |
| `ESCRUTA_EMBEDDING_DIMENSIONS`       | Vector dimensionality for SurrealDB's vector index                                                            | `1536`                  |
| `ESCRUTA_SESSION_EXPIRATION_SECONDS` | Access token expiration interval (seconds)                                                                    | `3600`                  |
| `ESCRUTA_MAIL_FROM`                  | Sender address configured in Cloudflare Email Service                                                         | `noreply@escruta.com`   |
| `ESCRUTA_GRAPH_RAG_ENABLED`          | Enable background Knowledge Graph indexing (`INDEX_GRAPH`) and Agentic GraphRAG tools                         | `true`                  |
| `ESCRUTA_RATE_LIMIT_ENABLED`         | Enable SurrealDB-backed rate limiting                                                                         | `true`                  |
| `ESCRUTA_TINYFISH_API_KEY`           | TinyFish API key for TinyFetch (URL extraction) and TinySearch (web search)                                   |                         |

## Fixed defaults

Internal tuning knobs are constants in the services instead of environment variables:

| Area                | Fixed behavior                                                                                                                     |
| ------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| Database migrations | Embedded migrations and vector index checks always run on isolate initialization (idempotent)                                      |
| Database auth       | SurrealDB root sign-in unless `ESCRUTA_DB_TOKEN` is set                                                                            |
| Embeddings          | `HNSW` index, batches of `64` chunks; dimensions are sent and retried without optional fields on HTTP 400                          |
| Authentication      | 6-digit OTP, 10-minute OTP TTL, 5 verification attempts, 15-minute registration verification token, 60-second WebSocket ticket TTL |
| Rate limits         | 10 auth requests and 30 chat/tool requests per 60-second window                                                                    |
| Source summaries    | Up to 12 sampled chunks with 5 parallel AI calls                                                                                   |
| GraphRAG extraction | Up to 24 sampled chunks with 4 parallel extraction windows                                                                         |
| Background jobs     | 4 total delivery attempts (`1 + maxRetries`, matching the queue trigger with `maxRetries: 3`)                                      |
| TinyFish            | Fixed TinyFetch/TinySearch endpoints; web search is enabled whenever `ESCRUTA_TINYFISH_API_KEY` is set                             |
| Agent web search    | 5 results per search (the `/web-search` endpoint accepts `1..=10` via `limit`)                                                     |
| Email verification  | OTP codes are logged at INFO only when the `EMAIL` binding is unavailable                                                          |

## Worker bindings (`cloudflare.config.ts`)

| Binding             | Type               | Purpose                                              |
| ------------------- | ------------------ | ---------------------------------------------------- |
| `JOBS_QUEUE`        | Queue Producer     | Enqueues background source/tool jobs                 |
| `escruta-jobs`      | Queue Consumer     | Runs `#[event(queue)]` in the Rust Worker directly   |
| `USER_REALTIME_HUB` | Durable Object     | Per-user WebSocket Hibernation notification hub      |
| `EMAIL`             | Send Email binding | Verification OTP emails via Cloudflare Email Service |
