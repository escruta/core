# Development

## Local Rust Worker development (`cf dev`)

1. Install the Wasm target and `worker-build` (v0.9.0):
   ```bash
   rustup target add wasm32-unknown-unknown
   cargo install worker-build --version 0.9.0 --locked
   ```
2. Copy `.dev.vars.example` to `.dev.vars` and fill in your SurrealDB + AI credentials.
3. Start the local Cloudflare Workers runtime (`cf dev` delegates to Wrangler, which runs `worker-build --release` and serves Queues + Durable Objects + Email locally):
   ```bash
   pnpm install
   pnpm dev
   ```

`cf` delegates Rust Worker build/dev to Wrangler (installed as a devDependency); `wrangler.config.ts` provides the custom build command `worker-build --release`.

If you prefer a local SurrealDB 4 instead of SurrealDB Earth, start it with `docker compose up -d` and set `ESCRUTA_DB_URL=http://127.0.0.1:8000` in `.dev.vars`.

## Database migrations

Migrations live in `migrations/` (`0001_schema.surql`, `0002_knowledge_graph.surql`) and run atomically inside transactions tracked in `_migrations`. When `ESCRUTA_EMBEDDING_MODEL` is configured, startup also provisions the SurrealDB 4 `HNSW` vector indexes on `source_chunks.embedding` and `kg_entities.embedding`.

On Workers, the isolate initializes lazily on the first request/queue message and always runs the idempotent embedded migrations.

## Development & verification commands

Tests compile for the host toolchain and use Tokio only as a test harness (`dev-dependencies`); the production Worker build targets `wasm32-unknown-unknown` and calls `worker::Delay`/`spawn_local` directly without platform-specific runtime branches.

```bash
# Rust engine (tests run on the host toolchain; production target is Workers)
cargo test --lib                                          # Unit tests (no DB required)
docker compose up -d && cargo test                        # Full integration suite against SurrealDB 4
RUST_MIN_STACK=16777216 cargo test --features embedded    # Full suite using embedded SurrealDB 4 (mem://)
cargo clippy --all-targets                                # Lints
cargo check --lib --target wasm32-unknown-unknown         # WASM/Worker target check

# Build & validate the Cloudflare Worker
worker-build --release                                    # Compile Rust Worker to build/ (same command used by cf)
pnpm build                                                # cf build → Build Output in .cloudflare/output/v1/
pnpm deploy:dry                                           # cf deploy --dry-run (builds and validates config/bindings)
pnpm dev                                                  # cf dev (local Cloudflare runtime via Wrangler delegate)
pnpm deploy                                               # cf deploy (builds & deploys to Cloudflare)
```
