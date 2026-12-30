# Architecture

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

The principles below are enforced across `core/`.

## Key serverless principles

- **Direct Rust Worker (`workers-rs` + `cloudflare.config.ts`)**: The backend is a single Rust crate compiled to `wasm32-unknown-unknown` with `worker-build` and deployed directly as a Cloudflare Worker. There are no Cloudflare Containers, no Docker image, and no TypeScript gateway layer. `cloudflare.config.ts` declares bindings, triggers, Durable Object exports, and runtime limits; `wrangler.config.ts` only defines the `worker-build --release` tooling build command used by the `cf` CLI's Wrangler delegate.
- **Axum router on the Worker `http` feature**: HTTP handlers stay in Axum (`src/routes/`, `src/auth/`) and are served via `worker::HttpRequest` / `tower::ServiceExt::oneshot`. Worker-only concerns (edge checks, `/internal/*` blocking, WebSocket ticket verification, Durable Object routing) live in `src/worker_entry.rs`.
- **Zero detached background tasks**: All job scheduling uses Cloudflare Queues (`JOBS_QUEUE`) with automatic retries and a dead-letter queue (`escruta-jobs-dlq`). The Rust `#[event(queue)]` handler executes jobs directly inside the Worker; there is no internal HTTP hop to a container. `/internal/jobs/*` routes remain only as authenticated, edge-blocked execution endpoints for direct/testing use.
- **URL and text sources only**: Uploaded files are not supported. URL sources are converted to Markdown through TinyFish TinyFetch; text sources are indexed directly. The queue consumer concurrency is capped in `cloudflare.config.ts` within the 128 MB isolate memory limit.
- **Agent web research**: Optional `webSearch` and `fetchUrl` tools delegate to TinyFish (TinySearch/TinyFetch), configured independently from notebook retrieval and cited inline by URL.
- **Scale-to-zero real-time**: Notifications use per-user Durable Objects (`UserRealtimeHub`, implemented in Rust) with the **WebSocket Hibernation API** (zero duration charges while idle, zero persistent SurrealDB `LIVE SELECT` sockets). The Worker verifies the short-lived HMAC ticket at the edge and forwards the upgrade to the user's Durable Object.
- **Stateless Worker & DB**: No in-memory session/context caches (`moka`), no in-process Prometheus counters, and stateless **SurrealDB Earth** queries over the `surrealdb` Rust SDK's HTTP transport (`protocol-http`, backed by the Workers `fetch()` API).
- **Transactional email**: Verification OTPs are sent through **Cloudflare Email Service** (`EMAIL` `send_email` binding).
- **Workers-only runtime**: The service targets Cloudflare Workers (`wasm32-unknown-unknown`) exclusively. Timers/tasks/clock use `worker::Delay`, `spawn_local`, and `web-time`; reqwest-backed async service boundaries wrap JS-API futures with `worker::send::SendFuture` (Workers is single-threaded).
