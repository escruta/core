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

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the serverless principles enforced across `core/`.

## Getting Started

### Prerequisites

- Rust toolchain (`1.88+` / edition 2024)
- Node.js + `pnpm` (for Cloudflare CLI `cf` and Worker tooling)
- Docker (for building/running Cloudflare Containers and optional local SurrealDB 4)
- A **SurrealDB Earth** instance (recommended) or local SurrealDB 4 via `docker compose up -d`
- An OpenAI-compatible AI API
- **TinyFish** API key (`ESCRUTA_TINYFISH_API_KEY`, URL extraction + web search; uploaded files are parsed locally)

### Run locally

With the full Cloudflare runtime (Workers + Containers + R2 + Queues + Durable Objects):

```bash
cp .dev.vars.example .dev.vars   # then fill in your SurrealDB + AI credentials
pnpm install
pnpm dev
```

Without `cf`, the Rust binary runs in standalone mode when `ESCRUTA_BINDINGS_URL` is unset:

```bash
docker compose up -d
cargo run
```

## Configuration

Copy `.dev.vars.example` to `.dev.vars` and fill in your SurrealDB + AI credentials. Required variables: `ESCRUTA_INTERNAL_SECRET`, `ESCRUTA_DB_URL`, `ESCRUTA_AI_BASE_URL`, `ESCRUTA_AI_API_KEY`, `ESCRUTA_AI_MODEL`, and `ESCRUTA_EMBEDDING_MODEL`. Everything else is optional or has a default.

## Documentation

- [Architecture](docs/ARCHITECTURE.md): serverless principles enforced across `core/`.
- [Deployment](docs/DEPLOY.md): provision Cloudflare resources, set production secrets, and deploy.
- [Development](docs/DEV.md): local runtimes, database migrations, and verification commands.
- [Configuration](docs/CONFIG.md): full environment variable reference.
