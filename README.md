# Escruta - Core (Serverless)

Serverless core backend engine for the Escruta research assistant platform, architected for **Cloudflare Workers + Cloudflare Containers + Cloudflare Queues + Cloudflare R2 + Durable Objects + Cloudflare Email Service + SurrealDB Earth**, configured and managed with the **Cloudflare CLI (`cf`)** and typed `cloudflare.config.ts`.

## Architecture

```text
@app/ (Tauri / Web)
  ├── HTTPS + Chat SSE Stream ──► Cloudflare Worker (worker/src/index.ts)
  │                                  ├── Stateless CoreContainer pool (Rust Axum, scale-to-zero)
  │                                  │     └── Outbound intercept: http://bindings.internal
  │                                  │           ├── R2 (UPLOADS)            ← uploaded files
  │                                  │           ├── Queues (JOBS_QUEUE)     ← async job dispatch
  │                                  │           ├── Email Service (EMAIL)   ← OTP emails
  │                                  │           └── Durable Objects         ← realtime events
  │                                  └── Queue Consumer (escruta-jobs → DLQ)
  │                                        └── POST /internal/jobs/{source|tool}/{jobId}
  └── WSS /api/notifications/ws ──► Edge HMAC ticket check ──► UserRealtimeHub DO
                                                               (WebSocket Hibernation)
```

Key serverless principles enforced across `core/`:

- **Typed Cloudflare configuration (`cloudflare.config.ts`)**: Workers, Durable Objects, Containers, R2, Queues, Email Service, and triggers are declared in TypeScript with `cf/config`, inferring `Env` and `ctx.exports` types automatically into `.cloudflare/types/index.d.ts`.
- **Zero detached background tasks**: All job scheduling uses Cloudflare Queues (`JOBS_QUEUE`) with automatic retries and a dead-letter queue (`escruta-jobs-dlq`).
- **Zero local disk state**: Uploaded files (PDF, DOCX, XLSX, PPTX, HTML, CSV, Markdown) are stored in Cloudflare R2 (`UPLOADS`), extracted in memory (`pdf_oxide`, `office_oxide`, `trafilatura`), and deleted immediately after indexing.
- **Scale-to-zero real-time**: Notifications use per-user Durable Objects (`UserRealtimeHub`) with the **WebSocket Hibernation API** (zero duration charges while idle, zero persistent SurrealDB `LIVE SELECT` sockets).
- **Stateless containers & DB**: No in-memory session/context caches (`moka`), no in-process Prometheus counters, and stateless HTTPS RPC to **SurrealDB Earth**.
- **Native transactional email**: Verification OTPs are sent through **Cloudflare Email Service** (`bindings.sendEmail()`, or the Cloudflare Email Service REST API in standalone mode).

## Getting Started

### Prerequisites

- Rust toolchain (`1.88+` / edition 2024)
- Node.js + `pnpm` (for Cloudflare CLI `cf` and Worker tooling)
- Docker (for building/running Cloudflare Containers and optional local SurrealDB 4)
- A **SurrealDB Earth** instance (recommended) or local SurrealDB 4 via `docker compose up -d`
- An OpenAI-compatible AI API

### Option A: Cloudflare Serverless Deployment (`cf`)

1. **Install dependencies and sign in to Cloudflare**:

   ```bash
   pnpm install
   pnpm exec cf auth login
   ```

2. **Provision Cloudflare resources** (once per account):

   ```bash
   pnpm exec cf r2 buckets create --name escruta-uploads
   pnpm exec cf queues create --queue-name escruta-jobs
   pnpm exec cf queues create --queue-name escruta-jobs-dlq
   ```

   Ensure your sender domain is onboarded in **Cloudflare Email Service** (`ESCRUTA_MAIL_FROM`).

3. **Configure production secrets**:

   ```bash
   pnpm exec cf workers secrets update ESCRUTA_INTERNAL_SECRET --worker escruta-core
   pnpm exec cf workers secrets update ESCRUTA_DB_URL --worker escruta-core
   pnpm exec cf workers secrets update ESCRUTA_DB_USER --worker escruta-core
   pnpm exec cf workers secrets update ESCRUTA_DB_PASSWORD --worker escruta-core
   # Or token auth instead of user/password:
   # pnpm exec cf workers secrets update ESCRUTA_DB_TOKEN --worker escruta-core
   pnpm exec cf workers secrets update ESCRUTA_AI_BASE_URL --worker escruta-core
   pnpm exec cf workers secrets update ESCRUTA_AI_API_KEY --worker escruta-core
   pnpm exec cf workers secrets update ESCRUTA_AI_MODEL --worker escruta-core
   ```

   Point `ESCRUTA_DB_URL` at your SurrealDB Earth HTTPS endpoint (e.g. `https://<instance-id>.surrealdb.earth`). You can also upload all secrets alongside a deployment via `pnpm exec cf deploy --secrets-file .dev.vars`.

4. **Build and deploy Worker + Container image**:

   ```bash
   pnpm deploy
   ```

   Or build once into `.cloudflare/output/v1/` and deploy the prebuilt artifact in CI:

   ```bash
   pnpm build
   pnpm exec cf deploy --prebuilt
   ```

### Option B: Local Serverless Development (`cf dev`)

1. Copy `.dev.vars.example` to `.dev.vars` and fill in your SurrealDB + AI credentials.
2. Make sure Docker is running locally.
3. Start the full Cloudflare Workers + Containers + R2 + Queues + Durable Objects local runtime:

   ```bash
   pnpm install
   pnpm dev
   ```

### Option C: Standalone Local Rust Development (without `cf`)

When `ESCRUTA_BINDINGS_URL` is unset, the Rust binary automatically runs in standalone local-development mode (in-memory blob store, local in-process queue consumer, Axum WebSocket endpoint on `/api/notifications/ws`, and verification code logging when Cloudflare Email Service credentials are omitted):

```bash
docker compose up -d
cargo run
```

## Configuration

### Worker / Container Variables (`cloudflare.config.ts` & Secrets)

| Variable                                      | Description                                                                                       | Default                                    |
| --------------------------------------------- | ------------------------------------------------------------------------------------------------- | ------------------------------------------ |
| `ESCRUTA_INTERNAL_SECRET`                     | Shared secret authenticating Worker ↔ Container internal routes and HMAC-SHA256 WebSocket tickets | (Required in prod)                         |
| `ESCRUTA_CONTAINER_POOL_SIZE`                 | Number of stateless API container Durable Objects in the production routing pool                  | `3`                                        |
| `ESCRUTA_JOB_CONTAINER_POOL_SIZE`             | Number of dedicated job container Durable Objects for Cloudflare Queue workers in production      | `2`                                        |
| `ESCRUTA_CONTAINER_INSTANCE_TYPE`             | Cloudflare Container instance (`lite`, `basic`, `standard-1`..`standard-4`)                       | `basic`                                    |
| `ESCRUTA_CONTAINER_INACTIVITY_MS`             | Scale-to-zero inactivity timeout in milliseconds                                                  | `300000` (5m)                              |
| `ESCRUTA_JOB_MAX_ATTEMPTS`                    | Total queue delivery attempts (`1 + maxRetries`)                                                  | `4`                                        |
| `ESCRUTA_DB_URL`                              | SurrealDB 4 / SurrealDB Earth URL (`https://`, `http://`, `wss://`, `ws://`)                      | `http://localhost:8000`                    |
| `ESCRUTA_DB_NAMESPACE`                        | SurrealDB namespace                                                                               | `main`                                     |
| `ESCRUTA_DB_DATABASE`                         | SurrealDB database                                                                                | `main`                                     |
| `ESCRUTA_DB_USER`                             | SurrealDB username (ignored when `ESCRUTA_DB_TOKEN` is set)                                       | `root`                                     |
| `ESCRUTA_DB_PASSWORD`                         | SurrealDB password                                                                                | `root`                                     |
| `ESCRUTA_DB_TOKEN`                            | Optional SurrealDB JWT/Bearer token                                                               |                                            |
| `ESCRUTA_DB_AUTH_LEVEL`                       | Auth scope (`root`, `namespace`, `database`, `none`)                                              | `root`                                     |
| `ESCRUTA_DB_AUTO_MIGRATE`                     | Run embedded migrations on startup (set `false` if using `escruta-core migrate` in CI)            | `true`                                     |
| `ESCRUTA_AI_BASE_URL`                         | OpenAI-compatible AI provider base URL                                                            | (Required)                                 |
| `ESCRUTA_AI_API_KEY`                          | AI provider API key                                                                               | (Required)                                 |
| `ESCRUTA_AI_MODEL`                            | Chat/generation model ID                                                                          | (Required)                                 |
| `ESCRUTA_AI_SESSION_HEADER`                   | Optional custom session/routing header name                                                       |                                            |
| `ESCRUTA_AI_SESSION_ID`                       | Value for the custom session header                                                               |                                            |
| `ESCRUTA_EMBEDDING_MODEL`                     | Optional OpenAI-compatible embedding model ID (empty disables vector search, BM25 only)           |                                            |
| `ESCRUTA_EMBEDDING_BASE_URL`                  | Optional embeddings base URL (defaults to `ESCRUTA_AI_BASE_URL`)                                  | `ESCRUTA_AI_BASE_URL`                      |
| `ESCRUTA_EMBEDDING_API_KEY`                   | Optional embeddings API key (defaults to `ESCRUTA_AI_API_KEY`)                                    | `ESCRUTA_AI_API_KEY`                       |
| `ESCRUTA_EMBEDDING_DIMENSIONS`                | Vector dimensionality for SurrealDB's vector index (forwarded as `dimensions` when set)           | `1536`                                     |
| `ESCRUTA_EMBEDDING_INDEX_TYPE`                | SurrealDB 4 vector index type (`HNSW` or `DISKANN`)                                               | `HNSW`                                     |
| `ESCRUTA_EMBEDDING_BATCH_SIZE`                | Chunks per `/v1/embeddings` batch request (`1..=256`)                                             | `64`                                       |
| `ESCRUTA_MAIL_FROM`                           | Sender address configured in Cloudflare Email Service                                             | `noreply@escruta.com`                      |
| `ESCRUTA_MAIL_LOG_CODE`                       | Log verification code at INFO when email transport is unconfigured                                | `true` (`false` in `cloudflare.config.ts`) |
| `ESCRUTA_CF_ACCOUNT_ID`                       | Optional Cloudflare Account ID for Email Service REST API (standalone mode)                       |                                            |
| `ESCRUTA_CF_API_TOKEN`                        | Optional Cloudflare API token for Email Service REST API (standalone mode)                        |                                            |
| `ESCRUTA_WS_TICKET_TTL_SECONDS`               | Short-lived WebSocket auth ticket lifetime (seconds)                                              | `60`                                       |
| `ESCRUTA_SESSION_EXPIRATION_SECONDS`          | Access token expiration interval (seconds)                                                        | `3600`                                     |
| `ESCRUTA_AUTH_CODE_LENGTH`                    | Email OTP length (digits)                                                                         | `6`                                        |
| `ESCRUTA_AUTH_CODE_TTL_SECONDS`               | Email OTP lifetime (seconds)                                                                      | `600`                                      |
| `ESCRUTA_AUTH_CODE_MAX_ATTEMPTS`              | Max OTP verification attempts                                                                     | `5`                                        |
| `ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS` | Registration verification token lifetime (seconds)                                                | `900`                                      |
| `ESCRUTA_JOBS_SUMMARY_PARALLELISM`            | Parallel AI calls per source summary                                                              | `5`                                        |
| `ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS`             | Max chunks sampled per large source summary                                                       | `12`                                       |
| `ESCRUTA_GRAPH_RAG_ENABLED`                   | Enable background Knowledge Graph indexing (`INDEX_GRAPH`) and Agentic GraphRAG tools             | `true`                                     |
| `ESCRUTA_GRAPH_RAG_MAX_CHUNKS`                | Max chunks sampled per source for LLM entity/relation extraction (`1..=200`)                      | `24`                                       |
| `ESCRUTA_GRAPH_RAG_PARALLELISM`               | Parallel LLM extraction windows per `INDEX_GRAPH` job (`1..=16`)                                  | `4`                                        |
| `ESCRUTA_RATE_LIMIT_ENABLED`                  | Enable SurrealDB-backed rate limiting                                                             | `true`                                     |
| `ESCRUTA_RATE_LIMIT_AUTH`                     | Auth requests per window                                                                          | `10`                                       |
| `ESCRUTA_RATE_LIMIT_CHAT`                     | Chat/tool requests per window                                                                     | `30`                                       |
| `ESCRUTA_RATE_LIMIT_WINDOW`                   | Rate limit window in seconds                                                                      | `60`                                       |
| `ESCRUTA_LOG_FORMAT`                          | Log format (`json` in Containers, `pretty` locally)                                               | `pretty`                                   |
| `RUST_LOG`                                    | Tracing filter (`info`, `escruta_core=debug`, etc.)                                               | `info`                                     |

## Database Migrations

Migrations live in `migrations/` (`0001_schema.surql`, `0002_knowledge_graph.surql`) and run atomically inside transactions tracked in `_migrations`. When `ESCRUTA_EMBEDDING_MODEL` is configured, startup and `escruta-core migrate` also provision the SurrealDB 4 vector indexes (`HNSW` or `DISKANN`) on `source_chunks.embedding` and `kg_entities.embedding`.

To run migrations explicitly in CI/CD (and optionally set `ESCRUTA_DB_AUTO_MIGRATE=false` for faster container cold starts):

```bash
cargo run -- migrate
```

## Development & Verification Commands

```bash
# Rust engine
cargo test --lib                                          # Unit tests (no DB required)
docker compose up -d && cargo test                        # Full integration suite against SurrealDB 4
RUST_MIN_STACK=16777216 cargo test --features embedded    # Full suite using embedded SurrealDB 4 (mem://)
cargo clippy --all-targets                                # Rust lints

# Cloudflare CLI (cf) + Worker layer
pnpm install                                              # Install cf & TypeScript tooling
pnpm types                                                # Generate .cloudflare/types/index.d.ts via `cf workers types`
pnpm check                                                # types + oxlint + oxfmt + tsc typecheck
pnpm build                                                # Build output into .cloudflare/output/v1/ via `cf build`
pnpm dev                                                  # Local Cloudflare Workers + Containers runtime (`cf dev`)
pnpm deploy                                               # Build container & deploy to Cloudflare (`cf deploy`)
pnpm exec cf observability tail --worker escruta-core     # Stream live Worker logs
```
