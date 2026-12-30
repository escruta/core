use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::services::service_http::{
    build_http_client, ensure_api_key, http_error, normalize_title, truncate_chars,
};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

const DEFAULT_TINYFISH_SEARCH_URL: &str = "https://api.search.tinyfish.ai";
const MAX_RESULTS_PER_SEARCH: usize = 10;
const MAX_SNIPPET_CHARS: usize = 1_200;

fn normalize_result_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(parsed) = Url::parse(trimmed)
        && matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some()
    {
        return Some(trimmed.to_string());
    }
    if trimmed.starts_with("www.") {
        let candidate = format!("https://{trimmed}");
        if let Ok(parsed) = Url::parse(&candidate)
            && parsed.host_str().is_some()
        {
            return Some(candidate);
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WebSearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_date: Option<String>,
}

#[async_trait]
pub trait WebSearchService: Send + Sync {
    fn provider_name(&self) -> &'static str;

    async fn search(
        &self,
        query: &str,
        limit: usize,
        purpose: Option<&str>,
    ) -> AppResult<Vec<WebSearchResult>>;
}

/// Builds the TinyFish web search service. Returns `None` when web search is disabled or
/// the API key is missing, so the agent simply omits web tools.
pub fn build_web_search_service(config: &AppConfig) -> Option<Arc<dyn WebSearchService>> {
    if !config.web_search_enabled {
        return None;
    }
    if config.tinyfish_api_key.trim().is_empty() {
        tracing::warn!("Web search disabled: ESCRUTA_TINYFISH_API_KEY is not configured");
        return None;
    }

    let client = build_http_client(
        Some("escruta-core/0.1"),
        Some(Duration::from_secs(10)),
        Some(Duration::from_secs(45)),
    )
    .map_err(|e| tracing::warn!("Failed to build web search HTTP client: {e}"))
    .ok()?;

    Some(Arc::new(TinyFishWebSearch::new(
        client,
        config.tinyfish_api_key.clone(),
        config.tinyfish_search_url.clone(),
        config.web_search_location.clone(),
        config.web_search_language.clone(),
    )))
}

pub struct TinyFishWebSearch {
    client: reqwest::Client,
    api_key: String,
    search_url: String,
    location: String,
    language: String,
}

impl TinyFishWebSearch {
    pub fn new(
        client: reqwest::Client,
        api_key: String,
        search_url: String,
        location: String,
        language: String,
    ) -> Self {
        let search_url = if search_url.trim().is_empty() {
            DEFAULT_TINYFISH_SEARCH_URL.to_string()
        } else {
            search_url.trim().to_string()
        };
        Self {
            client,
            api_key,
            search_url,
            location: location.trim().to_string(),
            language: language.trim().to_string(),
        }
    }

    fn parse_results(payload: &Value, limit: usize) -> Vec<WebSearchResult> {
        payload
            .get("results")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        let url = item
                            .get("url")
                            .and_then(Value::as_str)
                            .and_then(normalize_result_url)?;
                        let title = normalize_title(item.get("title").and_then(Value::as_str))
                            .unwrap_or_else(|| "Untitled".to_string());
                        let snippet = item
                            .get("snippet")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let site_name = item
                            .get("site_name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|name| !name.is_empty())
                            .map(ToString::to_string);
                        let published_date = item
                            .get("date")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|date| !date.is_empty())
                            .map(ToString::to_string);
                        Some(WebSearchResult {
                            title,
                            url,
                            snippet: truncate_chars(&snippet, MAX_SNIPPET_CHARS),
                            site_name,
                            published_date,
                        })
                    })
                    .take(limit)
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl TinyFishWebSearch {
    async fn search_inner(
        &self,
        query: &str,
        limit: usize,
        purpose: Option<&str>,
    ) -> AppResult<Vec<WebSearchResult>> {
        ensure_api_key(
            &self.api_key,
            "ESCRUTA_TINYFISH_API_KEY",
            "TinyFish TinySearch",
        )?;
        let query = query.trim();
        if query.is_empty() {
            return Err(AppError::BadRequest(
                "Search query cannot be empty".to_string(),
            ));
        }

        let limit = limit.clamp(1, MAX_RESULTS_PER_SEARCH);
        let mut params: Vec<(&str, &str)> = vec![("query", query)];
        if let Some(purpose) = purpose.map(str::trim).filter(|value| !value.is_empty()) {
            params.push(("purpose", purpose));
        }
        if !self.location.is_empty() {
            params.push(("location", &self.location));
        }
        if !self.language.is_empty() {
            params.push(("language", &self.language));
        }

        let response = self
            .client
            .get(&self.search_url)
            .timeout(Duration::from_secs(45))
            .header("X-API-Key", self.api_key.trim())
            .query(&params)
            .send()
            .await
            .map_err(|e| {
                AppError::Internal(anyhow::anyhow!("TinyFish TinySearch request failed: {e}"))
            })?;

        let status = response.status();
        let body = response.text().await.map_err(|e| {
            AppError::Internal(anyhow::anyhow!(
                "TinyFish TinySearch response read failed: {e}"
            ))
        })?;

        if !status.is_success() {
            return Err(http_error("TinyFish TinySearch", status, &body));
        }

        let payload: Value = serde_json::from_str(&body).map_err(|e| {
            AppError::Internal(anyhow::anyhow!("Invalid TinyFish TinySearch JSON: {e}"))
        })?;
        Ok(Self::parse_results(&payload, limit))
    }
}

#[async_trait]
impl WebSearchService for TinyFishWebSearch {
    fn provider_name(&self) -> &'static str {
        "tinyfish"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        purpose: Option<&str>,
    ) -> AppResult<Vec<WebSearchResult>> {
        worker::send::SendFuture::new(async move {
            self.search_inner(query, limit, purpose).await
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use axum::{Json, Router};
    use parking_lot::Mutex;
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Arc;

    #[derive(Default)]
    struct Captured {
        key: Option<String>,
        query_params: HashMap<String, String>,
    }

    async fn spawn_tinyfish_search_mock() -> (String, Arc<Mutex<Captured>>) {
        let captured = Arc::new(Mutex::new(Captured::default()));
        let app = Router::new()
            .route(
                "/search",
                get(
                    |State(captured): State<Arc<Mutex<Captured>>>,
                     headers: HeaderMap,
                     Query(params): Query<HashMap<String, String>>| async move {
                        let mut cap = captured.lock();
                        cap.key = headers
                            .get("x-api-key")
                            .and_then(|v| v.to_str().ok())
                            .map(ToString::to_string);
                        cap.query_params = params;
                        Json(json!({
                            "query": "rust async",
                            "page": 0,
                            "total_results": 2,
                            "results": [
                                {
                                    "position": 1,
                                    "site_name": "docs.rs",
                                    "title": "tokio - Rust",
                                    "snippet": "An asynchronous runtime for Rust.",
                                    "url": "https://docs.rs/tokio"
                                },
                                {
                                    "position": 2,
                                    "site_name": "rust-lang.org",
                                    "title": "Async Book",
                                    "snippet": "Asynchronous programming in Rust.",
                                    "url": "https://rust-lang.github.io/async-book/",
                                    "date": "2026-01-10"
                                }
                            ]
                        }))
                    },
                ),
            )
            .with_state(captured.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/search"), captured)
    }

    #[test]
    fn normalizes_and_filters_result_urls() {
        assert_eq!(
            normalize_result_url(" https://docs.rs/tokio ").as_deref(),
            Some("https://docs.rs/tokio")
        );
        assert_eq!(
            normalize_result_url("http://example.com/article").as_deref(),
            Some("http://example.com/article")
        );
        assert_eq!(
            normalize_result_url("www.example.com/article").as_deref(),
            Some("https://www.example.com/article")
        );
        assert_eq!(normalize_result_url("javascript:alert(1)"), None);
        assert_eq!(normalize_result_url("not a url"), None);
    }

    #[tokio::test]
    async fn tinyfish_search_parses_results_and_truncates_limit() {
        let (url, captured) = spawn_tinyfish_search_mock().await;
        let service = TinyFishWebSearch::new(
            reqwest::Client::new(),
            "tf-test-key".to_string(),
            url,
            "ES".to_string(),
            "es".to_string(),
        );

        let results = service
            .search("rust async", 1, Some("find docs"))
            .await
            .expect("tinyfish search");

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "tokio - Rust");
        assert_eq!(results[0].url, "https://docs.rs/tokio");
        assert_eq!(results[0].site_name.as_deref(), Some("docs.rs"));
        assert!(results[0].snippet.contains("asynchronous runtime"));

        let cap = captured.lock();
        assert_eq!(cap.key.as_deref(), Some("tf-test-key"));
        assert_eq!(
            cap.query_params.get("query").map(String::as_str),
            Some("rust async")
        );
        assert_eq!(
            cap.query_params.get("purpose").map(String::as_str),
            Some("find docs")
        );
        assert_eq!(
            cap.query_params.get("location").map(String::as_str),
            Some("ES")
        );
        assert_eq!(
            cap.query_params.get("language").map(String::as_str),
            Some("es")
        );
    }

    #[tokio::test]
    async fn provider_http_errors_include_service_message() {
        let app = Router::new().route(
            "/search",
            get(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    Json(json!({ "error": "Rate limit exceeded" })),
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let service = TinyFishWebSearch::new(
            reqwest::Client::new(),
            "tf-test-key".to_string(),
            format!("http://{addr}/search"),
            String::new(),
            String::new(),
        );
        let err = service
            .search("query", 3, None)
            .await
            .expect_err("expected HTTP error");
        let msg = err.to_string();
        assert!(msg.contains("429"), "{msg}");
        assert!(msg.contains("Rate limit exceeded"), "{msg}");
    }
}
