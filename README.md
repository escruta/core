# Escruta - Core

Serverless core backend engine for the Escruta research assistant platform, running **directly on Cloudflare Workers as Rust/WASM** with [`workers-rs`](https://developers.cloudflare.com/workers/languages/rust/) (`worker` v0.9.0) and configured with the **Cloudflare CLI** (`cf` + `cloudflare.config.ts`). No Cloudflare Containers and no Docker image are used.

Bindings: **Cloudflare Queues + R2 + Durable Objects + Cloudflare Email Service + SurrealDB Earth**.

## Architecture

```text
@app/ (Tauri / Web)
  ├── HTTPS + Chat SSE Stream ──► Cloudflare Worker (Rust + workers-rs, src/worker_entry.rs)
  │                                  ├── Axum router (src/routes/, worker `http` feature)
  │                                  │     ├── R2 (UPLOADS)            ← uploaded files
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
- **TinyFish** API key (`ESCRUTA_TINYFISH_API_KEY`, URL extraction + web search; uploaded files are parsed locally in Rust)

### Run locally

Build and run the Rust Worker locally with the Cloudflare CLI (`cf`):

```bash
cp .dev.vars.example .dev.vars   # then fill in your SurrealDB + AI credentials
pnpm install
pnpm dev
```

`pnpm dev` runs `cf dev`, which delegates to Wrangler and invokes `worker-build --release` (configured in `wrangler.config.ts`) to serve the resulting Wasm Worker in workerd.

## Configuration

Copy `.dev.vars.example` to `.dev.vars` and fill in your SurrealDB + AI credentials for local development with `cf dev` (Cloudflare loads `.dev.vars` automatically). Required variables: `ESCRUTA_INTERNAL_SECRET`, `ESCRUTA_DB_URL`, `ESCRUTA_AI_BASE_URL`, `ESCRUTA_AI_API_KEY`, `ESCRUTA_AI_MODEL`, and `ESCRUTA_EMBEDDING_MODEL`. Everything else is optional or has a default. Worker vars/defaults, bindings, triggers, Durable Object exports, and limits live in `cloudflare.config.ts`; `wrangler.config.ts` holds only the `worker-build --release` tooling build command used by the Wrangler delegate. Production secrets are set with `cf workers secrets update`.

## Documentation

- [Architecture](docs/ARCHITECTURE.md): serverless principles enforced across `core/`.
- [Deployment](docs/DEPLOY.md): provision Cloudflare resources, set production secrets, and deploy.
- [Development](docs/DEV.md): local Worker runtime, database migrations, and verification commands.
- [Configuration](docs/CONFIG.md): full environment variable reference.
