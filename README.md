# Escruta - Core

Serverless core backend engine for the Escruta research assistant platform, running **directly on Cloudflare Workers as Rust/WASM** with [`workers-rs`](https://developers.cloudflare.com/workers/languages/rust/) (`worker` v0.9.0) and configured with the **Cloudflare CLI** (`cf` + `cloudflare.config.ts`). No Cloudflare Containers and no Docker image are used.

Bindings: **Cloudflare Queues + Durable Objects + Cloudflare Email Service + SurrealDB Earth**.

## Architecture

```text
@app/ (Tauri / Web)
  ├── HTTPS + Chat SSE Stream ──► Cloudflare Worker (Rust + workers-rs, src/worker_entry.rs)
  │                                  ├── Axum router (src/routes/, worker `http` feature)
  │                                  │     ├── Queues (JOBS_QUEUE)     ← async job dispatch
  │                                  │     ├── Email Service (EMAIL)   ← OTP emails
  │                                  │     └── Durable Objects         ← realtime events
  │                                  ├── Queue Consumer (escruta-jobs → DLQ)
  │                                  │     └── Runs Rust source/tool jobs in-Worker
  │                                  └── SurrealDB Earth (HTTP transport, fetch-based)
  └── WSS /api/notifications/ws ──► Edge HMAC ticket check ──► UserRealtimeHub DO
                                                               (Rust, WebSocket Hibernation)
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the serverless principles enforced across `core/`.

## Getting Started

### Prerequisites

- Rust `1.91+` (edition 2024) with the `wasm32-unknown-unknown` target:
  ```bash
  rustup target add wasm32-unknown-unknown
  ```
- [`worker-build`](https://github.com/cloudflare/workers-rs/tree/main/worker-build) (`cargo install worker-build`, v0.9.0 matches the `worker` crate)
- Node.js + `pnpm` (for the Cloudflare CLI `cf`; `cf` delegates Rust Worker build/dev to Wrangler, installed as a devDependency)
- Docker (optional, only for running a local SurrealDB 4 via `docker compose up -d`)
- A **SurrealDB Earth** instance (recommended) or local SurrealDB 4
- An OpenAI-compatible AI API
- **TinyFish** API key (`ESCRUTA_TINYFISH_API_KEY`, URL extraction + web search)

### Run locally

Build and run the Rust Worker locally with the Cloudflare CLI (`cf`):

```bash
cp .dev.vars.example .dev.vars   # then fill in your SurrealDB + AI credentials
pnpm install
pnpm dev
```

`pnpm dev` runs `cf dev`, which delegates to Wrangler and invokes `worker-build --release` (configured in `wrangler.config.ts`) to serve the resulting Wasm Worker in workerd.

## Configuration

For local development, copy `.dev.vars.example` to `.dev.vars` and fill in your credentials; `cf dev` loads `.dev.vars` automatically:

```bash
cp .dev.vars.example .dev.vars
```

### Required variables

| Variable                  | Purpose                                                                           |
| ------------------------- | --------------------------------------------------------------------------------- |
| `ESCRUTA_INTERNAL_SECRET` | Shared secret authenticating internal routes and signing WebSocket tickets        |
| `ESCRUTA_DB_URL`          | SurrealDB Earth or local SurrealDB URL (`https://`, `http://`, `wss://`, `ws://`) |
| `ESCRUTA_AI_BASE_URL`     | OpenAI-compatible AI provider base URL                                            |
| `ESCRUTA_AI_API_KEY`      | AI provider API key                                                               |
| `ESCRUTA_AI_MODEL`        | Chat/generation model ID                                                          |
| `ESCRUTA_EMBEDDING_MODEL` | OpenAI-compatible embedding model ID                                              |

Everything else is optional or has a default. Embeddings reuse `ESCRUTA_AI_BASE_URL` / `ESCRUTA_AI_API_KEY` unless overridden, and TinyFish web tools stay hidden until `ESCRUTA_TINYFISH_API_KEY` is configured.

### Configuration files

| File                   | Responsibility                                                                     |
| ---------------------- | ---------------------------------------------------------------------------------- |
| `.dev.vars.example`    | Template for local secrets and overrides (`.dev.vars`)                             |
| `cloudflare.config.ts` | Worker vars/defaults, bindings, Queue triggers, Durable Object exports, and limits |
| `wrangler.config.ts`   | Tooling-only `worker-build --release` build command used by the Wrangler delegate  |

Production secrets are managed with `cf`:

```bash
cf workers secrets update ESCRUTA_INTERNAL_SECRET --worker escruta-core --type secret_text
```

See [Configuration](docs/CONFIG.md) for the full environment variable reference and [Deployment](docs/DEPLOY.md) for provisioning and production secret setup.

## Documentation

- [Architecture](docs/ARCHITECTURE.md): serverless principles enforced across `core/`.
- [Deployment](docs/DEPLOY.md): provision Cloudflare resources, set production secrets, and deploy.
- [Development](docs/DEV.md): local Worker runtime, database migrations, and verification commands.
- [Configuration](docs/CONFIG.md): full environment variable reference.
