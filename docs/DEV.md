# Development

## Local serverless development (`cf dev`)

1. Copy `.dev.vars.example` to `.dev.vars` and fill in your SurrealDB + AI credentials.
2. Make sure Docker is running locally.
3. Start the full Cloudflare Workers + Containers + R2 + Queues + Durable Objects local runtime:

   ```bash
   pnpm install
   pnpm dev
   ```

## Standalone local Rust development (without `cf`)

When `ESCRUTA_BINDINGS_URL` is unset, the Rust binary automatically runs in standalone local-development mode (in-memory blob store, local in-process queue consumer, Axum WebSocket endpoint on `/api/notifications/ws`, and verification code logging when Cloudflare Email Service credentials are omitted):

```bash
docker compose up -d
cargo run
```

## Database migrations

Migrations live in `migrations/` (`0001_schema.surql`, `0002_knowledge_graph.surql`) and run atomically inside transactions tracked in `_migrations`. When `ESCRUTA_EMBEDDING_MODEL` is configured, startup and `escruta-core migrate` also provision the SurrealDB 4 vector indexes (`HNSW` or `DISKANN`) on `source_chunks.embedding` and `kg_entities.embedding`.

To run migrations explicitly in CI/CD (and optionally set `ESCRUTA_DB_AUTO_MIGRATE=false` for faster container cold starts):

```bash
cargo run -- migrate
```

## Development & verification commands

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
