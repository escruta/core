# Escruta - Core

This is the core engine of the Escruta research assistant platform. Built with Rust, Axum, Tokio, and SurrealDB 4, it handles the
business logic, document processing, AI orchestration, real-time notifications, and persistent storage for your research data.

Built with Rust (edition 2024), Axum, Tokio, SurrealDB 4 (compatible with **SurrealDB Earth** and self-hosted SurrealDB 4), reqwest, lettre, pdf_oxide, office_oxide, trafilatura, and htmd.

## Getting Started

### Prerequisites

- Rust toolchain (1.88+ / edition 2024).
- A **SurrealDB Earth** instance (serverless SurrealDB 4 on Cloudflare) or Docker for local SurrealDB 4 development.
- An OpenAI-compatible API.

### Option A: Connect to SurrealDB Earth

1. Create a SurrealDB Earth instance from [SurrealDB Studio](https://studio.surrealdb.com) or via CLI:

   ```bash
   surreal cloud instance create escruta --region earth
   ```

2. Create a system user (or copy an authentication token) in the instance's **Authentication** / **Connect** panel in Studio.

3. Point `ESCRUTA_DB_URL` at your Earth endpoint:

   ```env
   ESCRUTA_DB_URL=wss://<instance-id>.surrealdb.earth/rpc
   ESCRUTA_DB_NAMESPACE=main
   ESCRUTA_DB_DATABASE=main
   ESCRUTA_DB_USER=<username>
   ESCRUTA_DB_PASSWORD=<password>
   # Or authenticate with a JWT token instead of user/password:
   # ESCRUTA_DB_TOKEN=<token>
   ```

   SurrealDB Earth auto-creates namespaces/databases on first use, supports WebSocket (`wss://`, recommended for persistent connections and `LIVE SELECT` SSE fan-out) as well as HTTP (`https://`), and scales to zero automatically when idle.

### Option B: Local Development with Docker

Spin up a local SurrealDB 4 (SurrealKV) server with a single command:

```bash
docker compose up -d
```

By default, Escruta Core connects to `ws://localhost:8000` (`main`/`main`, `root`/`root`).

## Configuration

### Environment Variables

The application is configured via environment variables (and optionally a local `.env` file).

| Variable                                      | Description                                                                   | Default                    |
| --------------------------------------------- | ----------------------------------------------------------------------------- | -------------------------- |
| `ESCRUTA_PORT`                                | Backend port (falls back to `PORT`)                                           | `8080`                     |
| `ESCRUTA_DB_URL`                              | SurrealDB 4 / SurrealDB Earth URL (`wss://`, `ws://`, `https://`, `http://`)  | `ws://localhost:8000`      |
| `ESCRUTA_DB_NAMESPACE`                        | SurrealDB namespace                                                           | `main`                     |
| `ESCRUTA_DB_DATABASE`                         | SurrealDB database                                                            | `main`                     |
| `ESCRUTA_DB_USER`                             | SurrealDB system username (ignored when `ESCRUTA_DB_TOKEN` is set)            | `root`                     |
| `ESCRUTA_DB_PASSWORD`                         | SurrealDB system password                                                     | `root`                     |
| `ESCRUTA_DB_TOKEN`                            | Optional SurrealDB JWT/Bearer token (takes precedence over user/password)     |                            |
| `ESCRUTA_DB_AUTH_LEVEL`                       | System auth scope (`root`, `namespace`, `database`, or `none`)                | `root`                     |
| `ESCRUTA_JOBS_MAX_CONCURRENCY`                | Max concurrent AI/source jobs                                                 | `10`                       |
| `ESCRUTA_JOBS_SUMMARY_PARALLELISM`            | Parallel AI calls per source summary                                          | `5`                        |
| `ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS`             | Max chunks sampled per summary of a large source                              | `12`                       |
| `ESCRUTA_RATE_LIMIT_ENABLED`                  | Enable SurrealDB-backed request rate limiting                                 | `true`                     |
| `ESCRUTA_RATE_LIMIT_AUTH`                     | Auth requests per window (email + IP)                                         | `10`                       |
| `ESCRUTA_RATE_LIMIT_CHAT`                     | Chat/tool requests per window (user)                                          | `30`                       |
| `ESCRUTA_RATE_LIMIT_WINDOW`                   | Rate limit window in seconds                                                  | `60`                       |
| `ESCRUTA_AI_BASE_URL`                         | Base URL for the OpenAI-compatible AI provider                                | (Required)                 |
| `ESCRUTA_AI_API_KEY`                          | API Key for the AI provider                                                   | (Required)                 |
| `ESCRUTA_AI_MODEL`                            | AI model to use for chat                                                      | (Required)                 |
| `ESCRUTA_AI_SESSION_HEADER`                   | Custom session header name for the AI provider                                | (Empty: header not sent)   |
| `ESCRUTA_AI_SESSION_ID`                       | Value for the custom session header                                           | (Empty: header not sent)   |
| `ESCRUTA_SESSION_EXPIRATION_SECONDS`          | Session expiration interval (seconds)                                         | `3600`                     |
| `ESCRUTA_AUTH_CODE_LENGTH`                    | Verification code length (digits)                                             | `6`                        |
| `ESCRUTA_AUTH_CODE_TTL_SECONDS`               | Verification code lifetime (seconds)                                          | `600`                      |
| `ESCRUTA_AUTH_CODE_MAX_ATTEMPTS`              | Max verification attempts per code                                            | `5`                        |
| `ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS` | Registration token lifetime (seconds)                                         | `900`                      |
| `ESCRUTA_MAIL_HOST`                           | SMTP host; empty disables email sending                                       |                            |
| `ESCRUTA_MAIL_LOG_CODE`                       | Log verification code at INFO when email is not sent                          | `true`                     |
| `ESCRUTA_MAIL_PORT`                           | SMTP port                                                                     | `587`                      |
| `ESCRUTA_MAIL_USERNAME`                       | SMTP username                                                                 |                            |
| `ESCRUTA_MAIL_PASSWORD`                       | SMTP password                                                                 |                            |
| `ESCRUTA_MAIL_SMTP_AUTH`                      | Enable SMTP auth                                                              | `true`                     |
| `ESCRUTA_MAIL_SMTP_STARTTLS`                  | Enable SMTP STARTTLS                                                          | `true`                     |
| `ESCRUTA_MAIL_FROM`                           | Sender address for verification emails                                        | `noreply@escruta.com`      |
| `ESCRUTA_UPLOADS_DIR`                         | Temporary directory for uploaded files                                        | `<tmpdir>/escruta-uploads` |
| `ESCRUTA_SSE_HEARTBEAT_MS`                    | SSE heartbeat interval in milliseconds                                        | `25000`                    |
| `RUST_LOG`                                    | Tracing log filter (e.g. `info`, `escruta_core=debug`)                        | `info`                     |

### Provider session header

Some OpenAI-compatible providers require a session or routing header. If your provider does, set:

| Variable                    | Value                                   |
| --------------------------- | --------------------------------------- |
| `ESCRUTA_AI_SESSION_HEADER` | Header name required by the provider    |
| `ESCRUTA_AI_SESSION_ID`     | Stable value sent with every AI request |

If either variable is empty, no session header is sent.

### Development Commands

```bash
cargo run                  # Start development server
cargo build --release      # Build optimized production binary
cargo clippy --all-targets # Run lints
cargo test                 # Run unit & integration tests
```

## Database Schema & Migrations

SurrealQL schema migrations live in `migrations/` (starting with `0001_initial_schema.surql`) and are applied atomically inside a
single `BEGIN TRANSACTION ... COMMIT TRANSACTION` block at startup, tracked in the `_migrations` table. This includes:

- Domain tables with `SCHEMAFULL` definitions and `REFERENCE ON DELETE CASCADE` / `ON DELETE UNSET` referential integrity.
- BM25 full-text search index (`FULLTEXT ANALYZER escruta_text BM25`) on `source_chunks.content`.
- Distributed `DEFINE SEQUENCE` (`messages_seq`) for monotonic message IDs.
- Auth sessions (`access_tokens`), email OTPs (`email_auth_codes`), registration verifications (`email_verifications`), rate limits (`rate_limits`), and real-time `LIVE SELECT` SSE fan-out (`sse_events`).

## Testing

Integration tests run against SurrealDB 4 (`ws://127.0.0.1:8000` by default via `docker compose up -d`), isolating each test in its own database, with in-process mocks for AI, content extraction, and SMTP providers.

To run against a different SurrealDB 4 server or a SurrealDB Earth instance, set `ESCRUTA_TEST_DB_URL` (and optionally `ESCRUTA_TEST_DB_USER`, `ESCRUTA_TEST_DB_PASSWORD`, `ESCRUTA_TEST_DB_TOKEN`, `ESCRUTA_TEST_DB_NAMESPACE`, `ESCRUTA_TEST_DB_DATABASE`). You can also run against an embedded in-memory SurrealDB 4 engine with the optional `embedded` feature.

```bash
cargo test --lib                                          # Unit tests only (no DB required)
docker compose up -d && cargo test                        # Full unit + integration test suite against SurrealDB 4
RUST_MIN_STACK=16777216 cargo test --features embedded    # Full suite using embedded SurrealDB 4 (mem://)
```
