use super::UrlExtractor;
use crate::error::{AppError, AppResult};
use crate::models::ExtractorResponse;
use crate::services::service_http::{
    ensure_api_key, http_error, normalize_title, validate_http_url,
};
use async_trait::async_trait;
use serde_json::{Value, json};

pub(super) const DEFAULT_FETCH_URL: &str = "https://api.fetch.tinyfish.ai";
const TINYFISH_PER_URL_TIMEOUT_MS: u64 = 110_000;

#[derive(Clone)]
pub(super) struct TinyFishFetchClient {
    client: reqwest::Client,
    api_key: String,
    fetch_url: String,
}

impl TinyFishFetchClient {
    pub(super) fn new(client: reqwest::Client, api_key: String, fetch_url: String) -> Self {
        let fetch_url = if fetch_url.trim().is_empty() {
            DEFAULT_FETCH_URL.to_string()
        } else {
            fetch_url.trim().trim_end_matches('/').to_string()
        };
        Self {
            client,
            api_key,
            fetch_url,
        }
    }
}

impl TinyFishFetchClient {
    async fn extract_url_inner(&self, url: &str) -> AppResult<ExtractorResponse> {
        ensure_api_key(
            &self.api_key,
            "ESCRUTA_TINYFISH_API_KEY",
            "TinyFish TinyFetch",
        )?;
        let url = validate_http_url(url)?;

        let timeout = std::time::Duration::from_millis(TINYFISH_PER_URL_TIMEOUT_MS + 40_000);
        let response = self
            .client
            .post(&self.fetch_url)
            .timeout(timeout)
            .header("X-API-Key", self.api_key.trim())
            .json(&json!({
                "urls": [url],
                "format": "markdown",
                "ttl": 0,
                "per_url_timeout_ms": TINYFISH_PER_URL_TIMEOUT_MS,
            }))
            .send()
            .await
            .map_err(|e| {
                AppError::Internal(anyhow::anyhow!("TinyFish TinyFetch request failed: {e}"))
            })?;

        let status = response.status();
        let body = response.text().await.map_err(|e| {
            AppError::Internal(anyhow::anyhow!(
                "TinyFish TinyFetch response read failed: {e}"
            ))
        })?;

        if !status.is_success() {
            return Err(http_error("TinyFish TinyFetch", status, &body));
        }

        let payload: Value = serde_json::from_str(&body).map_err(|e| {
            AppError::Internal(anyhow::anyhow!("Invalid TinyFish TinyFetch JSON: {e}"))
        })?;

        if let Some(result) = payload
            .get("results")
            .and_then(Value::as_array)
            .and_then(|results| results.first())
        {
            let title = normalize_title(result.get("title").and_then(Value::as_str));
            let text = result
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                return Err(AppError::Internal(anyhow::anyhow!(
                    "TinyFish fetched '{url}' but returned no readable content"
                )));
            }
            return Ok(ExtractorResponse {
                title,
                content: Some(text),
            });
        }

        if let Some(err) = payload
            .get("errors")
            .and_then(Value::as_array)
            .and_then(|errors| errors.first())
        {
            let code = err
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("unknown_error");
            let status_suffix = err
                .get("status")
                .and_then(Value::as_u64)
                .map(|status| format!(" (HTTP {status})"))
                .unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "TinyFish could not extract '{url}': {code}{status_suffix}"
            )));
        }

        Err(AppError::Internal(anyhow::anyhow!(
            "TinyFish returned no results for '{url}'"
        )))
    }
}

#[async_trait]
impl UrlExtractor for TinyFishFetchClient {
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse> {
        worker::send::SendFuture::new(async move { self.extract_url_inner(url).await }).await
    }
}
