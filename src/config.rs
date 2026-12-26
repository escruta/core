use std::env;
use url::Url;

pub const DEFAULT_DEV_INTERNAL_SECRET: &str = "escruta-dev-internal-secret";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DbAuthLevel {
    Root,
    Namespace,
    Database,
    None,
}

impl DbAuthLevel {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "ns" | "namespace" => Self::Namespace,
            "db" | "database" => Self::Database,
            "none" | "anonymous" => Self::None,
            _ => Self::Root,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingIndexType {
    Hnsw,
    DiskAnn,
}

impl EmbeddingIndexType {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_uppercase().as_str() {
            "DISKANN" | "DISK_ANN" => Self::DiskAnn,
            _ => Self::Hnsw,
        }
    }

    pub fn as_surql_str(self) -> &'static str {
        match self {
            Self::Hnsw => "HNSW",
            Self::DiskAnn => "DISKANN",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub port: u16,
    pub log_format: String,
    pub db_url: String,
    pub db_namespace: String,
    pub db_database: String,
    pub db_user: String,
    pub db_password: String,
    pub db_token: String,
    pub db_auth_level: DbAuthLevel,
    pub db_auto_migrate: bool,
    /// Base URL for the Cloudflare Worker bindings gateway (e.g. `http://bindings.internal`).
    /// When empty, Escruta Core runs in standalone local-development mode (in-memory blob
    /// storage, local in-process queue consumer, and direct Axum WebSockets).
    pub bindings_url: String,
    /// Optional local-dev fallback URL (`http://host.docker.internal:<port>/_bindings`)
    /// used automatically on Docker Desktop where `host.docker.internal` reaches local `workerd`.
    pub dev_host_bindings_url: String,
    /// Optional local-dev fallback DB URL (`http://host.docker.internal:<port>`)
    /// used automatically on Docker Desktop to reach host SurrealDB 4.
    pub dev_host_db_url: String,
    /// Shared secret used to authenticate Worker <-> Container internal calls and sign
    /// short-lived WebSocket connection tickets.
    pub internal_secret: String,
    pub ws_ticket_ttl_seconds: u64,
    pub ai_base_url: String,
    pub ai_api_key: String,
    pub ai_model: String,
    pub ai_session_header: String,
    pub ai_session_id: String,
    /// OpenAI-compatible embeddings endpoint base URL (defaults to `ai_base_url`).
    pub embedding_base_url: String,
    /// API key for the embeddings endpoint (defaults to `ai_api_key`).
    pub embedding_api_key: String,
    /// Embedding model ID (e.g. `text-embedding-3-small`). Empty disables embeddings.
    pub embedding_model: String,
    /// Vector dimensionality used for SurrealDB's vector index and validation.
    pub embedding_dimensions: usize,
    /// Whether `dimensions` was explicitly configured and should be forwarded to `/v1/embeddings`.
    pub embedding_send_dimensions: bool,
    /// SurrealDB 4 vector index strategy (`HNSW` or `DISKANN`).
    pub embedding_index_type: EmbeddingIndexType,
    /// Maximum number of chunks sent per `/v1/embeddings` batch request.
    pub embedding_batch_size: usize,
    pub session_expiration_seconds: u64,
    pub auth_code_length: usize,
    pub auth_code_ttl_seconds: u64,
    pub auth_code_max_attempts: i64,
    pub auth_verification_token_ttl_seconds: u64,
    /// Sender address for Cloudflare Email Service transactional emails.
    pub mail_from: String,
    /// Log verification code at INFO level when no email transport is configured.
    pub mail_log_code: bool,
    /// Optional Cloudflare Email Service REST API credentials for standalone deployments
    /// outside Cloudflare Workers/Containers.
    pub cf_account_id: String,
    pub cf_api_token: String,
    pub cf_email_api_base_url: String,
    pub jobs_summary_parallelism: usize,
    pub jobs_summary_max_chunks: usize,
    /// Enable automatic background Knowledge Graph extraction & GraphRAG tools.
    pub graph_rag_enabled: bool,
    /// Max source chunks sampled per source for LLM entity/relation extraction.
    pub graph_rag_max_chunks: usize,
    /// Parallel LLM extraction windows per `INDEX_GRAPH` job.
    pub graph_rag_parallelism: usize,
    pub rate_limit_enabled: bool,
    pub rate_limit_auth: i64,
    pub rate_limit_chat: i64,
    pub rate_limit_window_seconds: u64,
    /// API key for TinyFish TinyFetch / TinySearch.
    pub tinyfish_api_key: String,
    pub tinyfish_fetch_url: String,
    pub tinyfish_search_url: String,
    /// Enable the agent web search tools (`webSearch` / `fetchUrl`) when TinyFish is configured.
    pub web_search_enabled: bool,
    pub web_search_max_results: usize,
    /// Optional country/language hints forwarded to TinyFish TinySearch.
    pub web_search_location: String,
    pub web_search_language: String,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let port = env_u16("ESCRUTA_PORT")
            .or_else(|| env_u16("PORT"))
            .unwrap_or(8787);

        let bindings_url = env_string("ESCRUTA_BINDINGS_URL", "").trim().to_string();
        let internal_secret = env_string("ESCRUTA_INTERNAL_SECRET", "")
            .trim()
            .to_string();
        let resolved_secret = if internal_secret.is_empty() {
            DEFAULT_DEV_INTERNAL_SECRET.to_string()
        } else {
            internal_secret
        };

        let ai_base_url = env_string("ESCRUTA_AI_BASE_URL", "");
        let ai_api_key = env_string("ESCRUTA_AI_API_KEY", "");
        let embedding_base_url_raw = env_string("ESCRUTA_EMBEDDING_BASE_URL", "")
            .trim()
            .to_string();
        let embedding_api_key_raw = env_string("ESCRUTA_EMBEDDING_API_KEY", "")
            .trim()
            .to_string();
        let embedding_dimensions_raw = env::var("ESCRUTA_EMBEDDING_DIMENSIONS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok());

        Self {
            port,
            log_format: env_string("ESCRUTA_LOG_FORMAT", "pretty"),
            db_url: env_string("ESCRUTA_DB_URL", "http://localhost:8000"),
            db_namespace: env_string("ESCRUTA_DB_NAMESPACE", "main"),
            db_database: env_string("ESCRUTA_DB_DATABASE", "main"),
            db_user: env_string("ESCRUTA_DB_USER", "root"),
            db_password: env_string("ESCRUTA_DB_PASSWORD", "root"),
            db_token: env_string("ESCRUTA_DB_TOKEN", ""),
            db_auth_level: DbAuthLevel::parse(&env_string("ESCRUTA_DB_AUTH_LEVEL", "root")),
            db_auto_migrate: env_bool("ESCRUTA_DB_AUTO_MIGRATE", true),
            bindings_url,
            dev_host_bindings_url: env_string("ESCRUTA_DEV_HOST_BINDINGS_URL", "")
                .trim()
                .to_string(),
            dev_host_db_url: env_string("ESCRUTA_DEV_HOST_DB_URL", "").trim().to_string(),
            internal_secret: resolved_secret,
            ws_ticket_ttl_seconds: env_u64("ESCRUTA_WS_TICKET_TTL_SECONDS", 60).clamp(10, 600),
            embedding_base_url: if embedding_base_url_raw.is_empty() {
                ai_base_url.clone()
            } else {
                embedding_base_url_raw
            },
            embedding_api_key: if embedding_api_key_raw.is_empty() {
                ai_api_key.clone()
            } else {
                embedding_api_key_raw
            },
            embedding_model: env_string("ESCRUTA_EMBEDDING_MODEL", "").trim().to_string(),
            embedding_dimensions: embedding_dimensions_raw.unwrap_or(1536).clamp(1, 65_536),
            embedding_send_dimensions: embedding_dimensions_raw.is_some(),
            embedding_index_type: EmbeddingIndexType::parse(&env_string(
                "ESCRUTA_EMBEDDING_INDEX_TYPE",
                "HNSW",
            )),
            embedding_batch_size: env_usize("ESCRUTA_EMBEDDING_BATCH_SIZE", 64).clamp(1, 256),
            ai_base_url,
            ai_api_key,
            ai_model: env_string("ESCRUTA_AI_MODEL", ""),
            ai_session_header: env_string("ESCRUTA_AI_SESSION_HEADER", ""),
            ai_session_id: env_string("ESCRUTA_AI_SESSION_ID", ""),
            session_expiration_seconds: env_u64("ESCRUTA_SESSION_EXPIRATION_SECONDS", 3600),
            auth_code_length: env_usize("ESCRUTA_AUTH_CODE_LENGTH", 6).clamp(4, 9),
            auth_code_ttl_seconds: env_u64("ESCRUTA_AUTH_CODE_TTL_SECONDS", 600),
            auth_code_max_attempts: env_i64("ESCRUTA_AUTH_CODE_MAX_ATTEMPTS", 5),
            auth_verification_token_ttl_seconds: env_u64(
                "ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS",
                900,
            ),
            mail_from: env_string("ESCRUTA_MAIL_FROM", "noreply@escruta.com"),
            mail_log_code: env_bool("ESCRUTA_MAIL_LOG_CODE", true),
            cf_account_id: env_string("ESCRUTA_CF_ACCOUNT_ID", "").trim().to_string(),
            cf_api_token: env_string("ESCRUTA_CF_API_TOKEN", "").trim().to_string(),
            cf_email_api_base_url: env_string(
                "ESCRUTA_CF_EMAIL_API_BASE_URL",
                "https://api.cloudflare.com/client/v4",
            ),
            jobs_summary_parallelism: env_usize("ESCRUTA_JOBS_SUMMARY_PARALLELISM", 5).max(1),
            jobs_summary_max_chunks: env_usize("ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS", 12),
            graph_rag_enabled: env_bool("ESCRUTA_GRAPH_RAG_ENABLED", true),
            graph_rag_max_chunks: env_usize("ESCRUTA_GRAPH_RAG_MAX_CHUNKS", 24).clamp(1, 200),
            graph_rag_parallelism: env_usize("ESCRUTA_GRAPH_RAG_PARALLELISM", 4).clamp(1, 16),
            rate_limit_enabled: env_bool("ESCRUTA_RATE_LIMIT_ENABLED", true),
            rate_limit_auth: env_i64("ESCRUTA_RATE_LIMIT_AUTH", 10),
            rate_limit_chat: env_i64("ESCRUTA_RATE_LIMIT_CHAT", 30),
            rate_limit_window_seconds: env_u64("ESCRUTA_RATE_LIMIT_WINDOW", 60),
            tinyfish_api_key: env_string("ESCRUTA_TINYFISH_API_KEY", "")
                .trim()
                .to_string(),
            tinyfish_fetch_url: env_string(
                "ESCRUTA_TINYFISH_FETCH_URL",
                "https://api.fetch.tinyfish.ai",
            )
            .trim()
            .to_string(),
            tinyfish_search_url: env_string(
                "ESCRUTA_TINYFISH_SEARCH_URL",
                "https://api.search.tinyfish.ai",
            )
            .trim()
            .to_string(),
            web_search_enabled: env_bool("ESCRUTA_WEB_SEARCH_ENABLED", true),
            web_search_max_results: env_usize("ESCRUTA_WEB_SEARCH_MAX_RESULTS", 5).clamp(1, 10),
            web_search_location: env_string("ESCRUTA_WEB_SEARCH_LOCATION", "")
                .trim()
                .to_string(),
            web_search_language: env_string("ESCRUTA_WEB_SEARCH_LANGUAGE", "")
                .trim()
                .to_string(),
        }
    }

    /// Returns `true` when running behind the Cloudflare Worker bindings gateway.
    pub fn is_cloudflare_serverless(&self) -> bool {
        !self.bindings_url.trim().is_empty()
    }

    /// Returns `true` when an OpenAI-compatible embedding model is configured.
    pub fn is_embeddings_enabled(&self) -> bool {
        !self.embedding_model.trim().is_empty()
    }

    /// Returns `true` when web search is enabled and the TinyFish API key is configured.
    pub fn is_web_search_configured(&self) -> bool {
        self.web_search_enabled && !self.tinyfish_api_key.is_empty()
    }

    /// Returns a clean SurrealDB 4 endpoint suitable for `surrealdb::engine::any::connect`.
    /// Accepts SurrealDB Earth endpoints (e.g. `https://<instance-id>.surrealdb.earth/rpc` or
    /// `wss://<instance-id>.surrealdb.earth/rpc`), local HTTP/WebSocket URLs, and embedded
    /// `mem://` / `memory` / `surrealkv://` paths.
    pub fn surreal_endpoint(&self) -> anyhow::Result<String> {
        normalize_surreal_url(&self.db_url)
    }
}

pub fn normalize_surreal_url(raw: &str) -> anyhow::Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("ESCRUTA_DB_URL must not be empty");
    }

    if trimmed == "memory"
        || trimmed.starts_with("memory?")
        || trimmed.starts_with("mem://")
        || trimmed.starts_with("surrealkv://")
    {
        return Ok(trimmed.to_string());
    }

    let with_scheme = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        // Bare hostnames like `<instance-id>.surrealdb.earth` default to stateless HTTPS RPC
        // so serverless containers never hold idle persistent sockets open.
        format!("https://{trimmed}")
    };

    let mut parsed = Url::parse(&with_scheme)?;
    match parsed.scheme() {
        "ws" | "wss" | "http" | "https" => {}
        other => anyhow::bail!("Unsupported SurrealDB URL scheme: {other}"),
    }

    // SurrealDB's Rust SDK joins `rpc` and `health` onto the base URL.
    // Strip any trailing `/rpc` or `/` from Earth Studio endpoints so the SDK never produces `/rpc/rpc`.
    let stripped = {
        let path = parsed.path().trim_end_matches('/');
        path.strip_suffix("/rpc").unwrap_or(path).to_string()
    };
    parsed.set_path(&stripped);

    let out = parsed.to_string();
    Ok(out.trim_end_matches('/').to_string())
}

fn env_string(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_u16(key: &str) -> Option<u16> {
    env::var(key).ok()?.trim().parse().ok()
}

fn env_u64(key: &str, default: u64) -> u64 {
    env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn env_i64(key: &str, default: i64) -> i64 {
    env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn env_usize(key: &str, default: usize) -> usize {
    env::var(key)
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(default)
}

fn env_bool(key: &str, default: bool) -> bool {
    env::var(key)
        .ok()
        .and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Some(true),
            "false" | "0" | "no" => Some(false),
            _ => None,
        })
        .unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_surrealdb_earth_endpoints() {
        assert_eq!(
            normalize_surreal_url("https://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth/rpc")
                .unwrap(),
            "https://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth"
        );
        assert_eq!(
            normalize_surreal_url("wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth/rpc/")
                .unwrap(),
            "wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth"
        );
        assert_eq!(
            normalize_surreal_url("06gq7rerilpj12gv0o92kbshsk.surrealdb.earth").unwrap(),
            "https://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth"
        );
    }

    #[test]
    fn normalizes_http_and_local_endpoints() {
        assert_eq!(
            normalize_surreal_url("http://localhost:8000").unwrap(),
            "http://localhost:8000"
        );
        assert_eq!(
            normalize_surreal_url("ws://localhost:8000").unwrap(),
            "ws://localhost:8000"
        );
        assert_eq!(normalize_surreal_url("mem://").unwrap(), "mem://");
        assert_eq!(normalize_surreal_url("memory").unwrap(), "memory");
    }
}
