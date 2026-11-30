# Escruta - Core

This is the core engine of the Escruta research assistant platform. Built with Rust, Axum, Tokio, and SQLx, it handles the
business logic, document processing, AI orchestration, and persistent storage for your research data.

Built with Rust (edition 2024), Axum, Tokio, SQLx (MariaDB), Redis, reqwest, and lettre.

## Getting Started

### Prerequisites

- Rust toolchain (1.85+ / edition 2024).
- Docker (for MariaDB and Redis).
- An OpenAI-compatible API.
- Escruta Helper service running (see [Escruta Helper](https://github.com/escruta/helper)).

> [!NOTE]
> Spin up all infrastructure dependencies with a single command:
>
> ```bash
> docker compose up -d
> ```

## Configuration

### Environment Variables

The application is configured via environment variables (and optionally a local `.env` file). All `ESCRUTA_*` variables
keep full compatibility with the previous Spring Boot backend, including JDBC-formatted `ESCRUTA_DB_URL` values.

| Variable                                      | Description                                            | Default                                 |
| --------------------------------------------- | ------------------------------------------------------ | --------------------------------------- |
| `ESCRUTA_PORT`                                | Backend port (falls back to `PORT`)                    | `8080`                                  |
| `ESCRUTA_DB_URL`                              | MariaDB/MySQL or JDBC URL for the database             | `jdbc:mariadb://localhost:3306/escruta` |
| `ESCRUTA_DB_USER`                             | Database username                                      | `root`                                  |
| `ESCRUTA_DB_PASSWORD`                         | Database password                                      | `1234`                                  |
| `ESCRUTA_DB_POOL_SIZE`                        | Maximum database connection pool size                  | `15`                                    |
| `ESCRUTA_JOBS_MAX_CONCURRENCY`                | Max concurrent AI/source jobs                          | `10`                                    |
| `ESCRUTA_JOBS_SUMMARY_PARALLELISM`            | Parallel AI calls per source summary                   | `5`                                     |
| `ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS`             | Max chunks sampled per summary of a large source       | `12`                                    |
| `ESCRUTA_RATE_LIMIT_ENABLED`                  | Enable Redis-based request rate limiting               | `true`                                  |
| `ESCRUTA_RATE_LIMIT_AUTH`                     | Auth requests per window (email + IP)                  | `10`                                    |
| `ESCRUTA_RATE_LIMIT_CHAT`                     | Chat/tool requests per window (user)                   | `30`                                    |
| `ESCRUTA_RATE_LIMIT_WINDOW`                   | Rate limit window in seconds                           | `60`                                    |
| `ESCRUTA_KV_HOST`                             | Redis database host                                    | `localhost`                             |
| `ESCRUTA_KV_PORT`                             | Redis database port                                    | `6379`                                  |
| `ESCRUTA_KV_PASSWORD`                         | Redis database password                                |                                         |
| `ESCRUTA_AI_BASE_URL`                         | Base URL for the OpenAI-compatible AI provider         | (Required)                              |
| `ESCRUTA_AI_API_KEY`                          | API Key for the AI provider                            | (Required)                              |
| `ESCRUTA_AI_MODEL`                            | AI model to use for chat                               | (Required)                              |
| `ESCRUTA_AI_SESSION_HEADER`                   | Custom session header name for the AI provider         | (Empty: header is not sent)             |
| `ESCRUTA_AI_SESSION_ID`                       | Value for the custom session header                    | (Empty: header is not sent)             |
| `ESCRUTA_SESSION_EXPIRATION_SECONDS`          | Session expiration interval (seconds)                  | `3600`                                  |
| `ESCRUTA_AUTH_CODE_LENGTH`                    | Verification code length (digits)                      | `6`                                     |
| `ESCRUTA_AUTH_CODE_TTL_SECONDS`               | Verification code lifetime (seconds)                   | `600`                                   |
| `ESCRUTA_AUTH_CODE_MAX_ATTEMPTS`              | Max verification attempts per code                     | `5`                                     |
| `ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS` | Registration token lifetime (seconds)                  | `900`                                   |
| `ESCRUTA_MAIL_HOST`                           | SMTP host; empty disables email sending                |                                         |
| `ESCRUTA_MAIL_LOG_CODE`                       | Log verification code at INFO when email is not sent   | `true`                                  |
| `ESCRUTA_MAIL_PORT`                           | SMTP port                                              | `587`                                   |
| `ESCRUTA_MAIL_USERNAME`                       | SMTP username                                          |                                         |
| `ESCRUTA_MAIL_PASSWORD`                       | SMTP password                                          |                                         |
| `ESCRUTA_MAIL_SMTP_AUTH`                      | Enable SMTP auth                                       | `true`                                  |
| `ESCRUTA_MAIL_SMTP_STARTTLS`                  | Enable SMTP STARTTLS                                   | `true`                                  |
| `ESCRUTA_MAIL_FROM`                           | Sender address for verification emails                 | `noreply@escruta.com`                   |
| `ESCRUTA_HELPER_URL`                          | Helper service URL (content extraction)                | `http://localhost:8000`                 |
| `ESCRUTA_HELPER_API_KEY`                      | Internal API Key for the Helper                        | (Required)                              |
| `ESCRUTA_UPLOADS_DIR`                         | Temporary directory for uploaded files                 | `<tmpdir>/escruta-uploads`              |
| `ESCRUTA_SSE_HEARTBEAT_MS`                    | SSE heartbeat interval in milliseconds                 | `25000`                                 |
| `RUST_LOG`                                    | Tracing log filter (e.g. `info`, `escruta_core=debug`) | `info`                                  |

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

## Database Migrations

SQL migrations live in `migrations/` (starting with `0001_initial_schema.sql`) and are automatically applied at startup
using `sqlx::migrate!`. Databases previously initialized with Flyway are automatically baselined into `_sqlx_migrations`
so existing deployments upgrade seamlessly.

## Testing

Integration tests run against a dedicated MariaDB database (`escruta_test`) and local Redis (`localhost:6379`) with
in-process mocks for AI, Helper, and SMTP providers.

### Prerequisites

Ensure you have a MariaDB database named `escruta_test`:

```bash
mariadb -h127.0.0.1 -u root -p1234 -e "CREATE DATABASE IF NOT EXISTS escruta_test;"
```

### Running Tests

```bash
cargo test --lib           # Unit tests only (no DB/Redis required)
cargo test                 # Full unit + integration test suite
```
