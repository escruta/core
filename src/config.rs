use std::env;
use std::path::PathBuf;
use url::Url;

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

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub port: u16,
    pub db_url: String,
    pub db_namespace: String,
    pub db_database: String,
    pub db_user: String,
    pub db_password: String,
    pub db_token: String,
    pub db_auth_level: DbAuthLevel,
    pub ai_base_url: String,
    pub ai_api_key: String,
    pub ai_model: String,
    pub ai_session_header: String,
    pub ai_session_id: String,
    pub session_expiration_seconds: u64,
    pub auth_code_length: usize,
    pub auth_code_ttl_seconds: u64,
    pub auth_code_max_attempts: i64,
    pub auth_verification_token_ttl_seconds: u64,
    pub mail_host: String,
    pub mail_port: u16,
    pub mail_username: String,
    pub mail_password: String,
    pub mail_smtp_auth: bool,
    pub mail_smtp_starttls: bool,
    pub mail_from: String,
    pub mail_log_code: bool,
    pub mail_health_enabled: bool,
    pub uploads_dir: PathBuf,
    pub jobs_max_concurrency: usize,
    pub jobs_summary_parallelism: usize,
    pub jobs_summary_max_chunks: usize,
    pub rate_limit_enabled: bool,
    pub rate_limit_auth: i64,
    pub rate_limit_chat: i64,
    pub rate_limit_window_seconds: u64,
    pub sse_heartbeat_ms: u64,
}

impl AppConfig {
    pub fn from_env() -> Self {
        let port = env_u16("ESCRUTA_PORT")
            .or_else(|| env_u16("PORT"))
            .unwrap_or(8080);

        let default_uploads = env::temp_dir().join("escruta-uploads");

        Self {
            port,
            db_url: env_string("ESCRUTA_DB_URL", "ws://localhost:8000"),
            db_namespace: env_string("ESCRUTA_DB_NAMESPACE", "main"),
            db_database: env_string("ESCRUTA_DB_DATABASE", "main"),
            db_user: env_string("ESCRUTA_DB_USER", "root"),
            db_password: env_string("ESCRUTA_DB_PASSWORD", "root"),
            db_token: env_string("ESCRUTA_DB_TOKEN", ""),
            db_auth_level: DbAuthLevel::parse(&env_string("ESCRUTA_DB_AUTH_LEVEL", "root")),
            ai_base_url: env_string("ESCRUTA_AI_BASE_URL", ""),
            ai_api_key: env_string("ESCRUTA_AI_API_KEY", ""),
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
            mail_host: env_string("ESCRUTA_MAIL_HOST", ""),
            mail_port: env_u16("ESCRUTA_MAIL_PORT").unwrap_or(587),
            mail_username: env_string("ESCRUTA_MAIL_USERNAME", ""),
            mail_password: env_string("ESCRUTA_MAIL_PASSWORD", ""),
            mail_smtp_auth: env_bool("ESCRUTA_MAIL_SMTP_AUTH", true),
            mail_smtp_starttls: env_bool("ESCRUTA_MAIL_SMTP_STARTTLS", true),
            mail_from: env_string("ESCRUTA_MAIL_FROM", "noreply@escruta.com"),
            mail_log_code: env_bool("ESCRUTA_MAIL_LOG_CODE", true),
            mail_health_enabled: env_bool("ESCRUTA_MAIL_HEALTH_ENABLED", false),
            uploads_dir: env::var("ESCRUTA_UPLOADS_DIR")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or(default_uploads),
            jobs_max_concurrency: env_usize("ESCRUTA_JOBS_MAX_CONCURRENCY", 10).max(1),
            jobs_summary_parallelism: env_usize("ESCRUTA_JOBS_SUMMARY_PARALLELISM", 5).max(1),
            jobs_summary_max_chunks: env_usize("ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS", 12),
            rate_limit_enabled: env_bool("ESCRUTA_RATE_LIMIT_ENABLED", true),
            rate_limit_auth: env_i64("ESCRUTA_RATE_LIMIT_AUTH", 10),
            rate_limit_chat: env_i64("ESCRUTA_RATE_LIMIT_CHAT", 30),
            rate_limit_window_seconds: env_u64("ESCRUTA_RATE_LIMIT_WINDOW", 60),
            sse_heartbeat_ms: env_u64("ESCRUTA_SSE_HEARTBEAT_MS", 25_000),
        }
    }

    /// Returns a clean SurrealDB 4 endpoint suitable for `surrealdb::engine::any::connect`.
    /// Accepts SurrealDB Earth endpoints (e.g. `wss://<instance-id>.surrealdb.earth/rpc` or
    /// `https://<instance-id>.surrealdb.earth`), local WebSocket/HTTP URLs, and embedded
    /// `mem://` / `memory` / `surrealkv://` paths.
    pub fn surreal_endpoint(&self) -> anyhow::Result<String> {
        normalize_surreal_url(&self.db_url)
    }

    /// Returns `true` when the configured endpoint uses a protocol that supports
    /// SurrealDB `LIVE SELECT` subscriptions (`ws://`, `wss://`, or embedded engines).
    pub fn supports_live_queries(&self) -> bool {
        let lower = self.db_url.trim().to_ascii_lowercase();
        !lower.starts_with("http://") && !lower.starts_with("https://")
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
        // Convenience: bare hostnames like `<instance-id>.surrealdb.earth` default to WSS.
        format!("wss://{trimmed}")
    };

    let mut parsed = Url::parse(&with_scheme)?;
    match parsed.scheme() {
        "ws" | "wss" | "http" | "https" => {}
        other => anyhow::bail!("Unsupported SurrealDB URL scheme: {other}"),
    }

    // SurrealDB's Rust SDK joins `rpc` and `health` onto the base URL.
    // Strip any trailing `/rpc` or `/` from Earth Studio endpoints (e.g.
    // `wss://<id>.surrealdb.earth/rpc`) so the SDK never produces `/rpc/rpc`.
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
    fn normalizes_surrealdb_earth_wss_endpoint() {
        assert_eq!(
            normalize_surreal_url("wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth/rpc").unwrap(),
            "wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth"
        );
        assert_eq!(
            normalize_surreal_url("wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth/rpc/").unwrap(),
            "wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth"
        );
        assert_eq!(
            normalize_surreal_url("06gq7rerilpj12gv0o92kbshsk.surrealdb.earth").unwrap(),
            "wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth"
        );
    }

    #[test]
    fn normalizes_http_and_local_endpoints() {
        assert_eq!(
            normalize_surreal_url("https://abc.surrealdb.earth/rpc").unwrap(),
            "https://abc.surrealdb.earth"
        );
        assert_eq!(
            normalize_surreal_url("ws://localhost:8000").unwrap(),
            "ws://localhost:8000"
        );
        assert_eq!(normalize_surreal_url("mem://").unwrap(), "mem://");
        assert_eq!(normalize_surreal_url("memory").unwrap(), "memory");
    }
}
