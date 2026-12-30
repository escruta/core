mod tinyfish;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::models::ExtractorResponse;
use crate::services::service_http::build_http_client;
use async_trait::async_trait;
use std::sync::Arc;
use std::time::Duration;

const SERVICE_TIMEOUT: Duration = Duration::from_secs(150);

#[async_trait]
pub trait ContentExtractor: Send + Sync {
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse>;
}

#[async_trait]
trait UrlExtractor: Send + Sync {
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse>;
}

/// Delegates URL extraction to TinyFish TinyFetch.
pub struct ServiceContentExtractor {
    url_extractor: Arc<dyn UrlExtractor>,
}

impl ServiceContentExtractor {
    fn new(url_extractor: Arc<dyn UrlExtractor>) -> Self {
        Self { url_extractor }
    }
}

#[async_trait]
impl ContentExtractor for ServiceContentExtractor {
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse> {
        let response = self.url_extractor.extract_url(url).await?;
        if response
            .content
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .is_empty()
        {
            return Err(AppError::Internal(anyhow::anyhow!(
                "No readable content could be extracted from the provided URL"
            )));
        }
        Ok(response)
    }
}

/// Builds the TinyFish-backed content extractor. Missing API keys do not abort startup;
/// extraction requests fail with a clear configuration error until the key is provided.
pub fn build_content_extractor(config: &AppConfig) -> anyhow::Result<Arc<dyn ContentExtractor>> {
    let client = build_http_client(
        Some("escruta-core/0.1"),
        Some(Duration::from_secs(10)),
        Some(SERVICE_TIMEOUT),
    )?;

    let url_extractor: Arc<dyn UrlExtractor> = Arc::new(tinyfish::TinyFishFetchClient::new(
        client,
        config.tinyfish_api_key.clone(),
        config.tinyfish_fetch_url.clone(),
    ));

    Ok(Arc::new(ServiceContentExtractor::new(url_extractor)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::routing::post;
    use axum::{Json, Router};
    use parking_lot::Mutex;
    use serde_json::{Value, json};
    use std::sync::Arc;

    #[derive(Default)]
    struct Captured {
        tinyfish_key: Option<String>,
        tinyfish_body: Option<Value>,
    }

    async fn spawn_tinyfish_mock() -> (String, Arc<Mutex<Captured>>) {
        let captured = Arc::new(Mutex::new(Captured::default()));
        let app = Router::new()
            .route(
                "/fetch",
                post(
                    |State(captured): State<Arc<Mutex<Captured>>>,
                     headers: HeaderMap,
                     Json(body): Json<Value>| async move {
                        let mut cap = captured.lock();
                        cap.tinyfish_key = headers
                            .get("x-api-key")
                            .and_then(|v| v.to_str().ok())
                            .map(ToString::to_string);
                        cap.tinyfish_body = Some(body);
                        Json(json!({
                            "results": [{
                                "url": "https://example.com/article",
                                "final_url": "https://example.com/article",
                                "title": "TinyFish Article",
                                "text": "# Heading\n\nClean markdown from TinyFish."
                            }],
                            "errors": []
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
        (format!("http://{addr}/fetch"), captured)
    }

    fn build_extractor(tinyfish_fetch_url: &str) -> Arc<dyn ContentExtractor> {
        let client = reqwest::Client::new();
        let url_extractor: Arc<dyn UrlExtractor> = Arc::new(tinyfish::TinyFishFetchClient::new(
            client,
            "tf-test-key".to_string(),
            tinyfish_fetch_url.to_string(),
        ));
        Arc::new(ServiceContentExtractor::new(url_extractor))
    }

    #[tokio::test]
    async fn tinyfish_fetch_extracts_url_markdown() {
        let (url, captured) = spawn_tinyfish_mock().await;
        let extractor = build_extractor(&url);

        let response = extractor
            .extract_url("https://example.com/article")
            .await
            .expect("extract url via TinyFish");

        assert_eq!(response.title.as_deref(), Some("TinyFish Article"));
        assert!(
            response
                .content
                .as_deref()
                .unwrap()
                .contains("Clean markdown from TinyFish.")
        );

        let cap = captured.lock();
        assert_eq!(cap.tinyfish_key.as_deref(), Some("tf-test-key"));
        let body = cap.tinyfish_body.as_ref().unwrap();
        assert_eq!(body["urls"][0], "https://example.com/article");
        assert_eq!(body["format"], "markdown");
    }

    #[tokio::test]
    async fn missing_api_key_returns_clear_configuration_error() {
        let client = reqwest::Client::new();
        let extractor = ServiceContentExtractor::new(Arc::new(
            tinyfish::TinyFishFetchClient::new(
                client,
                String::new(),
                "http://127.0.0.1:9".to_string(),
            ),
        ));

        let err = extractor
            .extract_url("https://example.com")
            .await
            .expect_err("missing key must fail");
        assert!(err.to_string().contains("ESCRUTA_TINYFISH_API_KEY"));
    }
}
