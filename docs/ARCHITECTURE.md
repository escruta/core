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
  └── WSS /api/notifications/ws ──► SurrealDB ticket check ──► UserRealtimeHub DO
                                                               (Rust, WebSocket Hibernation)
```

The principles below are enforced across `core/`.

## Key serverless principles

- **Direct Rust Worker (`workers-rs` + `cloudflare.config.ts`)**: The backend is a single Rust crate compiled to `wasm32-unknown-unknown` with `worker-build` and deployed directly as a Cloudflare Worker. `cloudflare.config.ts` declares bindings, triggers, and Durable Object exports; `wrangler.config.ts` only defines the `worker-build --release` tooling build command used by the `cf` CLI's Wrangler delegate.
- **Axum router on the Worker `http` feature**: HTTP handlers stay in Axum (`src/routes/`, `src/auth/`) and are served via `worker::HttpRequest` / `tower::ServiceExt::oneshot`. Worker-only concerns (WebSocket ticket verification, Durable Object routing) live in `src/worker_entry.rs`.
- **Zero detached background tasks**: All job scheduling uses Cloudflare Queues (`JOBS_QUEUE`) with automatic retries and a dead-letter queue (`escruta-jobs-dlq`). The Rust `#[event(queue)]` handler executes jobs directly inside the Worker.
- **URL, text and client-extracted file sources**: URL sources are converted to Markdown through TinyFish TinyFetch; text sources are indexed directly; PDFs are converted to Markdown locally in the desktop app and submitted as `FILE` sources, so the Worker never parses PDFs. The queue consumer concurrency is capped in `cloudflare.config.ts` within the 128 MB isolate memory limit.
- **Agent web research**: Optional `webSearch` and `fetchUrl` tools delegate to TinyFish (TinySearch/TinyFetch), configured independently from notebook retrieval and cited inline by URL.
- **Scale-to-zero real-time**: Notifications use per-user Durable Objects (`UserRealtimeHub`, implemented in Rust) with the **WebSocket Hibernation API** (zero duration charges while idle, zero persistent SurrealDB `LIVE SELECT` sockets). The Worker verifies the short-lived opaque single-use ticket against SurrealDB (`ws_tickets`) and forwards the upgrade to the user's Durable Object.
- **Stateless Worker & DB**: No in-memory session/context caches and stateless **SurrealDB Earth** queries over the `surrealdb` Rust SDK's HTTP transport (`protocol-http`, backed by the Workers `fetch()` API).
- **Transactional email**: Verification OTPs are sent through **Cloudflare Email Service** (`EMAIL` `send_email` binding).
- **Workers-only runtime**: The service targets Cloudflare Workers (`wasm32-unknown-unknown`) exclusively. Production code calls Workers primitives directly (`worker::Delay`, `spawn_local`, `web-time::Instant` and `futures` channels) with no native/fallback runtime branches; reqwest-backed async service boundaries wrap JS-API futures with `worker::send::SendFuture` (Workers is single-threaded). Tokio is only a native test-harness dependency.
