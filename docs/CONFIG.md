# Configuration

## Worker variables (`cloudflare.config.ts` & secrets)

Runtime defaults are declared in `cloudflare.config.ts` (`bindings.text(...)`), and sensitive values are set as Cloudflare secrets (`cf workers secrets update <NAME> --worker escruta-core --type secret_text`) or `.dev.vars` locally for `cf dev`. Cloudflare loads `.dev.vars` automatically.

| Variable                                      | Description                                                                                                   | Default                                    |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------ |
| `ESCRUTA_INTERNAL_SECRET`                     | Shared secret authenticating internal routes and signing HMAC-SHA256 WebSocket tickets                        | (Required in prod)                         |
| `ESCRUTA_JOB_MAX_ATTEMPTS`                    | Total queue delivery attempts (`1 + maxRetries`)                                                              | `4`                                        |
| `ESCRUTA_DB_URL`                              | SurrealDB 4 / SurrealDB Earth URL (`https://`, `http://`, `wss://`, `ws://`; WS mapped to HTTP(S) on Workers) | `http://localhost:8000`                    |
| `ESCRUTA_DB_NAMESPACE`                        | SurrealDB namespace                                                                                           | `main`                                     |
| `ESCRUTA_DB_DATABASE`                         | SurrealDB database                                                                                            | `main`                                     |
| `ESCRUTA_DB_USER`                             | SurrealDB username (ignored when `ESCRUTA_DB_TOKEN` is set)                                                   | `root`                                     |
| `ESCRUTA_DB_PASSWORD`                         | SurrealDB password                                                                                            | `root`                                     |
| `ESCRUTA_DB_TOKEN`                            | Optional SurrealDB JWT/Bearer token                                                                           |                                            |
| `ESCRUTA_DB_AUTH_LEVEL`                       | Auth scope (`root`, `namespace`, `database`, `none`)                                                          | `root`                                     |
| `ESCRUTA_DB_AUTO_MIGRATE`                     | Run embedded migrations on isolate initialization (set `false` if using `escruta-core migrate` in CI)         | `true`                                     |
| `ESCRUTA_AI_BASE_URL`                         | OpenAI-compatible AI provider base URL                                                                        | (Required)                                 |
| `ESCRUTA_AI_API_KEY`                          | AI provider API key                                                                                           | (Required)                                 |
| `ESCRUTA_AI_MODEL`                            | Chat/generation model ID                                                                                      | (Required)                                 |
| `ESCRUTA_AI_SESSION_HEADER`                   | Optional custom session/routing header name                                                                   |                                            |
| `ESCRUTA_AI_SESSION_ID`                       | Value for the custom session header                                                                           |                                            |
| `ESCRUTA_EMBEDDING_MODEL`                     | OpenAI-compatible embedding model ID                                                                          | (Required)                                 |
| `ESCRUTA_EMBEDDING_BASE_URL`                  | Optional embeddings base URL (defaults to `ESCRUTA_AI_BASE_URL`)                                              | `ESCRUTA_AI_BASE_URL`                      |
| `ESCRUTA_EMBEDDING_API_KEY`                   | Optional embeddings API key (defaults to `ESCRUTA_AI_API_KEY`)                                                | `ESCRUTA_AI_API_KEY`                       |
| `ESCRUTA_EMBEDDING_DIMENSIONS`                | Vector dimensionality for SurrealDB's vector index (forwarded as `dimensions` when set)                       | `1536`                                     |
| `ESCRUTA_EMBEDDING_INDEX_TYPE`                | SurrealDB 4 vector index type (`HNSW` or `DISKANN`)                                                           | `HNSW`                                     |
| `ESCRUTA_EMBEDDING_BATCH_SIZE`                | Chunks per `/v1/embeddings` batch request (`1..=256`)                                                         | `64`                                       |
| `ESCRUTA_MAIL_FROM`                           | Sender address configured in Cloudflare Email Service                                                         | `noreply@escruta.com`                      |
| `ESCRUTA_MAIL_LOG_CODE`                       | Log verification code at INFO when no email transport is configured                                           | `true` (`false` in `cloudflare.config.ts`) |
| `ESCRUTA_WS_TICKET_TTL_SECONDS`               | Short-lived WebSocket auth ticket lifetime (seconds)                                                          | `60`                                       |
| `ESCRUTA_SESSION_EXPIRATION_SECONDS`          | Access token expiration interval (seconds)                                                                    | `3600`                                     |
| `ESCRUTA_AUTH_CODE_LENGTH`                    | Email OTP length (digits)                                                                                     | `6`                                        |
| `ESCRUTA_AUTH_CODE_TTL_SECONDS`               | Email OTP lifetime (seconds)                                                                                  | `600`                                      |
| `ESCRUTA_AUTH_CODE_MAX_ATTEMPTS`              | Max OTP verification attempts                                                                                 | `5`                                        |
| `ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS` | Registration verification token lifetime (seconds)                                                            | `900`                                      |
| `ESCRUTA_JOBS_SUMMARY_PARALLELISM`            | Parallel AI calls per source summary                                                                          | `5`                                        |
| `ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS`             | Max chunks sampled per large source summary                                                                   | `12`                                       |
| `ESCRUTA_GRAPH_RAG_ENABLED`                   | Enable background Knowledge Graph indexing (`INDEX_GRAPH`) and Agentic GraphRAG tools                         | `true`                                     |
| `ESCRUTA_GRAPH_RAG_MAX_CHUNKS`                | Max chunks sampled per source for LLM entity/relation extraction (`1..=200`)                                  | `24`                                       |
| `ESCRUTA_GRAPH_RAG_PARALLELISM`               | Parallel LLM extraction windows per `INDEX_GRAPH` job (`1..=16`)                                              | `4`                                        |
| `ESCRUTA_RATE_LIMIT_ENABLED`                  | Enable SurrealDB-backed rate limiting                                                                         | `true`                                     |
| `ESCRUTA_RATE_LIMIT_AUTH`                     | Auth requests per window                                                                                      | `10`                                       |
| `ESCRUTA_RATE_LIMIT_CHAT`                     | Chat/tool requests per window                                                                                 | `30`                                       |
| `ESCRUTA_RATE_LIMIT_WINDOW`                   | Rate limit window in seconds                                                                                  | `60`                                       |
| `ESCRUTA_TINYFISH_API_KEY`                    | TinyFish API key for TinyFetch (URL extraction) and TinySearch (web search)                                   |                                            |
| `ESCRUTA_TINYFISH_FETCH_URL`                  | TinyFish TinyFetch endpoint override                                                                          | `https://api.fetch.tinyfish.ai`            |
| `ESCRUTA_TINYFISH_SEARCH_URL`                 | TinyFish TinySearch endpoint override                                                                         | `https://api.search.tinyfish.ai`           |
| `ESCRUTA_WEB_SEARCH_ENABLED`                  | Expose agent `webSearch` / `fetchUrl` tools when the TinyFish API key is configured                           | `true`                                     |
| `ESCRUTA_WEB_SEARCH_MAX_RESULTS`              | Maximum web results returned per search (`1..=10`)                                                            | `5`                                        |
| `ESCRUTA_WEB_SEARCH_LOCATION`                 | Optional TinySearch country hint (e.g. `ES`, `US`)                                                            |                                            |
| `ESCRUTA_WEB_SEARCH_LANGUAGE`                 | Optional TinySearch language hint (e.g. `es`, `en`)                                                           |                                            |
| `RUST_LOG`                                    | Tracing filter (`info`, `escruta_core=debug`, etc.)                                                           | `info`                                     |

## Worker bindings (`cloudflare.config.ts`)

| Binding             | Type               | Purpose                                              |
| ------------------- | ------------------ | ---------------------------------------------------- |
| `JOBS_QUEUE`        | Queue Producer     | Enqueues background source/tool jobs                 |
| `escruta-jobs`      | Queue Consumer     | Runs `#[event(queue)]` in the Rust Worker directly   |
| `USER_REALTIME_HUB` | Durable Object     | Per-user WebSocket Hibernation notification hub      |
| `EMAIL`             | Send Email binding | Verification OTP emails via Cloudflare Email Service |
