use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::services::service_http::build_http_client;
use async_trait::async_trait;
use axum::http::StatusCode;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Returns `true` when vector embeddings are enabled and configured.
    fn is_enabled(&self) -> bool;

    /// Returns the configured embedding model identifier (empty when disabled).
    fn model_name(&self) -> &str;

    /// Returns the configured vector dimensionality (0 when disabled).
    fn dimensions(&self) -> usize;

    /// Generates dense float embeddings for a batch of input strings, preserving input order.
    async fn embed_batch(&self, inputs: &[String]) -> AppResult<Vec<Vec<f32>>>;

    /// Generates a dense float embedding for a single input string.
    async fn embed_one(&self, input: &str) -> AppResult<Vec<f32>> {
        let mut batch = self.embed_batch(&[input.to_string()]).await?;
        batch.pop().ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!(
                "Embedding provider returned an empty vector list"
            ))
        })
    }
}

/// No-op embedding provider used when `ESCRUTA_EMBEDDING_MODEL` is unset.
/// Retrieval gracefully falls back to SurrealDB's BM25 full-text search.
#[derive(Debug, Clone, Default)]
pub struct NoopEmbeddingProvider;

#[async_trait]
impl EmbeddingProvider for NoopEmbeddingProvider {
    fn is_enabled(&self) -> bool {
        false
    }

    fn model_name(&self) -> &str {
        ""
    }

    fn dimensions(&self) -> usize {
        0
    }

    async fn embed_batch(&self, _inputs: &[String]) -> AppResult<Vec<Vec<f32>>> {
        Err(AppError::Internal(anyhow::anyhow!(
            "Embeddings are disabled (ESCRUTA_EMBEDDING_MODEL is not configured)"
        )))
    }
}

/// OpenAI-compatible `/v1/embeddings` provider.
/// Compatible with OpenAI, OpenRouter, Azure OpenAI, LiteLLM, vLLM, Ollama, Fireworks, etc.
#[derive(Clone)]
pub struct OpenAiEmbeddingProvider {
    client: reqwest::Client,
    embeddings_url: String,
    api_key: String,
    model: String,
    dimensions: usize,
    send_dimensions: bool,
    session_header: Option<(String, String)>,
}

impl OpenAiEmbeddingProvider {
    pub fn new(config: &AppConfig) -> anyhow::Result<Self> {
        let base_url = config.embedding_base_url.trim();
        if base_url.is_empty() {
            anyhow::bail!(
                "ESCRUTA_EMBEDDING_BASE_URL (or ESCRUTA_AI_BASE_URL) must be set when ESCRUTA_EMBEDDING_MODEL is configured"
            );
        }
        let model = config.embedding_model.trim();
        if model.is_empty() {
            anyhow::bail!("ESCRUTA_EMBEDDING_MODEL must not be empty");
        }

        let client = build_http_client(
            None,
            Some(Duration::from_secs(5)),
            Some(Duration::from_secs(60)),
        )?;

        let embeddings_url = build_embeddings_url(base_url);
        let session_header =
            if !config.ai_session_header.trim().is_empty() && !config.ai_session_id.trim().is_empty()
            {
                Some((
                    config.ai_session_header.trim().to_string(),
                    config.ai_session_id.trim().to_string(),
                ))
            } else {
                None
            };

        Ok(Self {
            client,
            embeddings_url,
            api_key: config.embedding_api_key.clone(),
            model: model.to_string(),
            dimensions: config.embedding_dimensions,
            send_dimensions: config.embedding_send_dimensions,
            session_header,
        })
    }

    pub fn embeddings_url(&self) -> &str {
        &self.embeddings_url
    }

    fn build_request_body(&self, inputs: &[String], include_optional: bool) -> Value {
        let mut body = serde_json::json!({
            "model": self.model,
            "input": inputs,
        });

        if include_optional {
            body["encoding_format"] = Value::String("float".to_string());
            if self.send_dimensions {
                body["dimensions"] = Value::from(self.dimensions);
            }
        }

        body
    }

    fn apply_headers(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut b = builder.header("User-Agent", "escruta-core");
        if !self.api_key.trim().is_empty() {
            b = b.bearer_auth(&self.api_key);
        }
        if let Some((name, value)) = &self.session_header {
            b = b.header(name, value);
        }
        b
    }

    async fn send_with_retry(&self, body: &Value) -> AppResult<reqwest::Response> {
        let mut attempt = 0;
        let max_attempts = 3;
        loop {
            attempt += 1;
            let result = self
                .apply_headers(self.client.post(&self.embeddings_url))
                .timeout(Duration::from_secs(60))
                .json(body)
                .send()
                .await;

            match result {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    }
                    let status_code = status.as_u16();
                    let err_body = resp.text().await.unwrap_or_default();
                    tracing::warn!(
                        "Embedding provider returned HTTP {} (attempt {}): {}",
                        status_code,
                        attempt,
                        truncate_log(&err_body, 300)
                    );

                    if status_code == 429 {
                        return Err(AppError::AiRetryable);
                    }

                    if (status_code == 500
                        || status_code == 502
                        || status_code == 503
                        || status_code == 504)
                        && attempt < max_attempts
                    {
                        crate::runtime::sleep(Duration::from_millis(500 * attempt as u64)).await;
                        continue;
                    }

                    let mapped = match status_code {
                        400 => StatusCode::BAD_REQUEST,
                        429 => StatusCode::TOO_MANY_REQUESTS,
                        503 => StatusCode::SERVICE_UNAVAILABLE,
                        504 => StatusCode::GATEWAY_TIMEOUT,
                        _ => StatusCode::INTERNAL_SERVER_ERROR,
                    };
                    return Err(AppError::AiFatal(mapped));
                }
                Err(err) => {
                    tracing::warn!("Embedding request failed (attempt {}): {}", attempt, err);
                    if attempt < max_attempts {
                        crate::runtime::sleep(Duration::from_millis(500 * attempt as u64)).await;
                        continue;
                    }
                    let status = if err.is_timeout() {
                        StatusCode::GATEWAY_TIMEOUT
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    };
                    return Err(AppError::AiFatal(status));
                }
            }
        }
    }
}

impl OpenAiEmbeddingProvider {
    async fn embed_batch_inner(&self, inputs: &[String]) -> AppResult<Vec<Vec<f32>>> {
        if inputs.is_empty() {
            return Ok(Vec::new());
        }

        let body = self.build_request_body(inputs, true);
        let resp = match self.send_with_retry(&body).await {
            Ok(r) => r,
            Err(AppError::AiFatal(StatusCode::BAD_REQUEST)) => {
                // Some OpenAI-compatible servers (e.g. Ollama / older vLLM gateways) reject
                // optional `dimensions` or `encoding_format` parameters; retry minimally.
                let minimal_body = self.build_request_body(inputs, false);
                self.send_with_retry(&minimal_body).await?
            }
            Err(e) => return Err(e),
        };

        let raw: Value = resp.json().await.map_err(|e| {
            AppError::Internal(anyhow::anyhow!("Invalid embedding JSON response: {e}"))
        })?;

        parse_embeddings_response(&raw, inputs.len(), self.dimensions)
    }
}

#[async_trait]
impl EmbeddingProvider for OpenAiEmbeddingProvider {
    fn is_enabled(&self) -> bool {
        true
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }

    async fn embed_batch(&self, inputs: &[String]) -> AppResult<Vec<Vec<f32>>> {
        worker::send::SendFuture::new(async move { self.embed_batch_inner(inputs).await }).await
    }
}

/// Builds the configured embedding provider (`OpenAiEmbeddingProvider`).
/// Fails at startup if `ESCRUTA_EMBEDDING_MODEL` (or its base URL) is not configured.
pub fn build_embedding_provider(config: &AppConfig) -> anyhow::Result<Arc<dyn EmbeddingProvider>> {
    Ok(Arc::new(OpenAiEmbeddingProvider::new(config)?))
}

pub fn build_embeddings_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/embeddings") {
        trimmed.to_string()
    } else if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
        format!("{prefix}/embeddings")
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/embeddings")
    } else {
        format!("{trimmed}/v1/embeddings")
    }
}

fn parse_embeddings_response(
    raw: &Value,
    expected_count: usize,
    expected_dimensions: usize,
) -> AppResult<Vec<Vec<f32>>> {
    let data = raw
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            AppError::status(
                StatusCode::BAD_GATEWAY,
                "Embedding provider response missing 'data' array",
            )
        })?;

    if data.len() != expected_count {
        return Err(AppError::Internal(anyhow::anyhow!(
            "Embedding provider returned {} vectors for {} inputs",
            data.len(),
            expected_count
        )));
    }

    let mut indexed: Vec<(usize, Vec<f32>)> = Vec::with_capacity(data.len());
    for (fallback_idx, item) in data.iter().enumerate() {
        let idx = item
            .get("index")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(fallback_idx);

        let arr = item
            .get("embedding")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!(
                    "Embedding item {idx} missing numeric 'embedding' array"
                ))
            })?;

        let mut vec = Vec::with_capacity(arr.len());
        for val in arr {
            let f = val.as_f64().ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!(
                    "Embedding item {idx} contains non-numeric element"
                ))
            })? as f32;
            if !f.is_finite() {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "Embedding item {idx} contains non-finite float value"
                )));
            }
            vec.push(f);
        }

        if vec.len() != expected_dimensions {
            return Err(AppError::Internal(anyhow::anyhow!(
                "Embedding dimension mismatch: expected {}, got {} (check ESCRUTA_EMBEDDING_DIMENSIONS)",
                expected_dimensions,
                vec.len()
            )));
        }

        indexed.push((idx, vec));
    }

    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, v)| v).collect())
}

fn truncate_log(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn builds_embeddings_url_correctly() {
        assert_eq!(
            build_embeddings_url("https://api.openai.com"),
            "https://api.openai.com/v1/embeddings"
        );
        assert_eq!(
            build_embeddings_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/embeddings"
        );
        assert_eq!(
            build_embeddings_url("https://proxy.example/v1/chat/completions"),
            "https://proxy.example/v1/embeddings"
        );
        assert_eq!(
            build_embeddings_url("https://proxy.example/v1/embeddings/"),
            "https://proxy.example/v1/embeddings"
        );
    }

    #[test]
    fn parses_out_of_order_embeddings_and_validates_dimensions() {
        let raw = serde_json::json!({
            "data": [
                { "index": 1, "embedding": [0.0, 1.0, 0.0] },
                { "index": 0, "embedding": [1.0, 0.0, 0.0] }
            ]
        });
        let parsed = parse_embeddings_response(&raw, 2, 3).unwrap();
        assert_eq!(parsed, vec![vec![1.0, 0.0, 0.0], vec![0.0, 1.0, 0.0]]);

        let bad_dim = parse_embeddings_response(&raw, 2, 4);
        assert!(bad_dim.is_err());
    }

    #[tokio::test]
    async fn openai_embedding_provider_retries_without_optional_fields_on_400() {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/v1/embeddings",
                post(
                    |State(counter): State<Arc<AtomicUsize>>, Json(payload): Json<Value>| async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        if payload.get("dimensions").is_some()
                            || payload.get("encoding_format").is_some()
                        {
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(serde_json::json!({"error": "unsupported optional param"})),
                            );
                        }
                        (
                            StatusCode::OK,
                            Json(serde_json::json!({
                                "data": [
                                    { "index": 1, "embedding": [0.2, 0.8, 0.0] },
                                    { "index": 0, "embedding": [0.9, 0.1, 0.0] }
                                ]
                            })),
                        )
                    },
                ),
            )
            .with_state(calls.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = AppConfig::from_lookup(|_| None);
        cfg.embedding_base_url = format!("http://{addr}/v1");
        cfg.embedding_api_key = "test-key".to_string();
        cfg.embedding_model = "text-embedding-test".to_string();
        cfg.embedding_dimensions = 3;
        cfg.embedding_send_dimensions = true;

        let provider = OpenAiEmbeddingProvider::new(&cfg).unwrap();
        let vectors = provider
            .embed_batch(&["first".to_string(), "second".to_string()])
            .await
            .expect("embedding batch should succeed after 400 fallback");

        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert_eq!(vectors, vec![vec![0.9, 0.1, 0.0], vec![0.2, 0.8, 0.0]]);

        server.abort();
    }

    #[tokio::test]
    async fn openai_embedding_provider_maps_429_to_retryable() {
        let app = Router::new().route(
            "/v1/embeddings",
            post(|| async { (StatusCode::TOO_MANY_REQUESTS, "rate limited") }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let mut cfg = AppConfig::from_lookup(|_| None);
        cfg.embedding_base_url = format!("http://{addr}/v1");
        cfg.embedding_api_key = "test-key".to_string();
        cfg.embedding_model = "text-embedding-test".to_string();
        cfg.embedding_dimensions = 3;
        cfg.embedding_send_dimensions = false;

        let provider = OpenAiEmbeddingProvider::new(&cfg).unwrap();
        let err = provider.embed_one("hello").await.unwrap_err();
        assert!(matches!(err, AppError::AiRetryable));

        server.abort();
    }
}
