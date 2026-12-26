# Architecture

The request flow diagram is in the [README](../README.md#architecture). The principles below are enforced across `core/`.

## Key serverless principles

- **Typed Cloudflare configuration (`cloudflare.config.ts`)**: Workers, Durable Objects, Containers, R2, Queues, Email Service, and triggers are declared in TypeScript with `cf/config`, inferring `Env` and `ctx.exports` types automatically into `.cloudflare/types/index.d.ts`.
- **Zero detached background tasks**: All job scheduling uses Cloudflare Queues (`JOBS_QUEUE`) with automatic retries and a dead-letter queue (`escruta-jobs-dlq`).
- **Zero local disk state**: Uploaded files (PDF, DOCX, XLSX, PPTX, HTML, CSV, Markdown) are stored in Cloudflare R2 (`UPLOADS`), parsed in memory to clean Markdown (native Rust parsers for files; TinyFish TinyFetch for URLs), and deleted immediately after indexing.
- **Agent web research**: Optional `webSearch` and `fetchUrl` tools delegate to TinyFish (TinySearch/TinyFetch), configured independently from notebook retrieval and cited inline by URL.
- **Scale-to-zero real-time**: Notifications use per-user Durable Objects (`UserRealtimeHub`) with the **WebSocket Hibernation API** (zero duration charges while idle, zero persistent SurrealDB `LIVE SELECT` sockets).
- **Stateless containers & DB**: No in-memory session/context caches (`moka`), no in-process Prometheus counters, and stateless HTTPS RPC to **SurrealDB Earth**.
- **Native transactional email**: Verification OTPs are sent through **Cloudflare Email Service** (`bindings.sendEmail()`, or the Cloudflare Email Service REST API in standalone mode).
