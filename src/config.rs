use url::Url;

pub const DEFAULT_DEV_INTERNAL_SECRET: &str = "escruta-dev-internal-secret";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddingIndexType {
    Hnsw,
    DiskAnn,
}

impl EmbeddingIndexType {
    pub fn as_surql_str(self) -> &'static str {
        match self {
            Self::Hnsw => "HNSW",
            Self::DiskAnn => "DISKANN",
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub db_url: String,
    pub db_namespace: String,
    pub db_database: String,
    pub db_user: String,
    pub db_password: String,
    pub db_token: String,
    pub internal_secret: String,
    pub ai_base_url: String,
    pub ai_api_key: String,
    pub ai_model: String,
    pub ai_session_header: String,
    pub ai_session_id: String,
    pub embedding_base_url: String,
    pub embedding_api_key: String,
    pub embedding_model: String,
    pub embedding_dimensions: usize,
    pub session_expiration_seconds: u64,
    pub mail_from: String,
    pub graph_rag_enabled: bool,
    pub rate_limit_enabled: bool,
    pub tinyfish_api_key: String,
}

impl AppConfig {
    pub fn from_lookup<F>(get: F) -> Self
    where
        F: Fn(&str) -> Option<String>,
    {
        let env_string = |key: &str, default: &str| get(key).unwrap_or_else(|| default.into());
        let env_parse = |key: &str| -> Option<String> { get(key).map(|v| v.trim().to_string()) };
        let env_u64 = |key: &str, default: u64| {
            env_parse(key)
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(default)
        };
        let env_bool = |key: &str, default: bool| {
            env_parse(key)
                .and_then(|v| match v.to_ascii_lowercase().as_str() {
                    "true" | "1" | "yes" => Some(true),
                    "false" | "0" | "no" => Some(false),
                    _ => None,
                })
                .unwrap_or(default)
        };

        let internal_secret = env_string("ESCRUTA_INTERNAL_SECRET", "").trim().to_string();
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
        let embedding_base_url = if embedding_base_url_raw.is_empty() {
            ai_base_url.clone()
        } else {
            embedding_base_url_raw
        };
        let embedding_api_key = if embedding_api_key_raw.is_empty() {
            ai_api_key.clone()
        } else {
            embedding_api_key_raw
        };

        Self {
            db_url: env_string("ESCRUTA_DB_URL", "http://localhost:8000"),
            db_namespace: env_string("ESCRUTA_DB_NAMESPACE", "main"),
            db_database: env_string("ESCRUTA_DB_DATABASE", "main"),
            db_user: env_string("ESCRUTA_DB_USER", "root"),
            db_password: env_string("ESCRUTA_DB_PASSWORD", "root"),
            db_token: env_string("ESCRUTA_DB_TOKEN", ""),
            internal_secret: resolved_secret,
            ai_base_url,
            ai_api_key,
            ai_model: env_string("ESCRUTA_AI_MODEL", ""),
            ai_session_header: env_string("ESCRUTA_AI_SESSION_HEADER", ""),
            ai_session_id: env_string("ESCRUTA_AI_SESSION_ID", ""),
            embedding_base_url,
            embedding_api_key,
            embedding_model: env_string("ESCRUTA_EMBEDDING_MODEL", "").trim().to_string(),
            embedding_dimensions: env_parse("ESCRUTA_EMBEDDING_DIMENSIONS")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(1536)
                .clamp(1, 65_536),
            session_expiration_seconds: env_u64("ESCRUTA_SESSION_EXPIRATION_SECONDS", 3600),
            mail_from: env_string("ESCRUTA_MAIL_FROM", "noreply@escruta.com"),
            graph_rag_enabled: env_bool("ESCRUTA_GRAPH_RAG_ENABLED", true),
            rate_limit_enabled: env_bool("ESCRUTA_RATE_LIMIT_ENABLED", true),
            tinyfish_api_key: env_string("ESCRUTA_TINYFISH_API_KEY", "")
                .trim()
                .to_string(),
        }
    }

    pub fn is_embeddings_enabled(&self) -> bool {
        !self.embedding_model.trim().is_empty()
    }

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
        format!("https://{trimmed}")
    };

    let mut parsed = Url::parse(&with_scheme)?;
    match parsed.scheme() {
        "ws" | "wss" | "http" | "https" => {}
        other => anyhow::bail!("Unsupported SurrealDB URL scheme: {other}"),
    }

    let stripped = {
        let path = parsed.path().trim_end_matches('/');
        path.strip_suffix("/rpc").unwrap_or(path).to_string()
    };
    parsed.set_path(&stripped);

    let out = parsed.to_string();
    Ok(out.trim_end_matches('/').to_string())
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
            normalize_surreal_url("wss://06gq7rerilpj12gv0o92kbshsk.surrealdb.earth/rpc/").unwrap(),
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
