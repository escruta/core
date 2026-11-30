use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::models::{ExtractorResponse, SearchResponse};
use async_trait::async_trait;
use regex::Regex;
use reqwest::multipart::{Form, Part};
use sqlx::MySqlPool;
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;
use uuid::Uuid;

static URL_SCHEME_AND_WWW: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)^(https?://)?(www\.)?").unwrap());
static URL_TRAILING_SLASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/+$").unwrap());

const SUPPORTED_TYPES: &[&str] = &[
    "application/pdf",
    "application/x-pdf",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/msword",
    "text/plain",
    "text/markdown",
    "text/x-markdown",
    "text/csv",
    "text/html",
    "audio/mpeg",
    "audio/mp3",
    "audio/wav",
    "audio/x-wav",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "application/vnd.ms-excel",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.ms-powerpoint",
];

const SUPPORTED_EXTENSIONS: &[&str] = &[
    ".pdf",
    ".doc",
    ".docx",
    ".txt",
    ".md",
    ".markdown",
    ".csv",
    ".html",
    ".htm",
    ".mp3",
    ".wav",
    ".xls",
    ".xlsx",
    ".ppt",
    ".pptx",
];

#[async_trait]
pub trait HelperClient: Send + Sync {
    async fn search(
        &self,
        query: &str,
        max_results: i32,
        notebook_id: Uuid,
    ) -> AppResult<SearchResponse>;
    async fn extract_file(&self, file_path: &Path, filename: &str) -> AppResult<ExtractorResponse>;
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse>;
}

#[derive(Clone)]
pub struct HttpHelperService {
    client: reqwest::Client,
    pool: MySqlPool,
    base_url: String,
    api_key: String,
}

impl HttpHelperService {
    pub fn new(pool: MySqlPool, config: &AppConfig) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(120))
            .http1_only()
            .build()?;

        Ok(Self {
            client,
            pool,
            base_url: config.helper_url.trim_end_matches('/').to_string(),
            api_key: config.helper_api_key.clone(),
        })
    }

    async fn post_form<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        form: Form,
    ) -> AppResult<T> {
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .client
            .post(&url)
            .header("ESCRUTA_INTERNAL_API_KEY", &self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Helper request failed: {e}")))?;

        let status = resp.status();
        if status.is_client_error() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "Helper request rejected: {status} {body}"
            )));
        }
        if status.is_server_error() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "Helper request failed: {status} {body}"
            )));
        }

        resp.json::<T>()
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Invalid helper response JSON: {e}")))
    }
}

#[async_trait]
impl HelperClient for HttpHelperService {
    async fn search(
        &self,
        query: &str,
        max_results: i32,
        notebook_id: Uuid,
    ) -> AppResult<SearchResponse> {
        let form = Form::new()
            .text("query", query.to_string())
            .text("max_results", max_results.to_string());
        let response: SearchResponse = self.post_form("/search", form).await?;

        let existing_links: Vec<(String,)> =
            sqlx::query_as("SELECT link FROM sources WHERE notebook_id = ? AND link IS NOT NULL")
                .bind(notebook_id)
                .fetch_all(&self.pool)
                .await?;

        let normalized_existing: HashSet<String> = existing_links
            .into_iter()
            .map(|(link,)| normalize_url(&link))
            .collect();

        if normalized_existing.is_empty() {
            return Ok(response);
        }

        let filtered = response
            .results
            .into_iter()
            .filter(|r| !normalized_existing.contains(&normalize_url(&r.link)))
            .collect();

        Ok(SearchResponse { results: filtered })
    }

    async fn extract_file(&self, file_path: &Path, filename: &str) -> AppResult<ExtractorResponse> {
        let bytes = tokio::fs::read(file_path).await.map_err(|e| {
            AppError::Internal(anyhow::anyhow!(
                "Failed to read uploaded file {}: {e}",
                file_path.display()
            ))
        })?;
        let part = Part::bytes(bytes).file_name(filename.to_string());
        let form = Form::new().part("file", part);
        self.post_form("/extract", form).await
    }

    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse> {
        let form = Form::new().text("url", url.to_string());
        self.post_form("/extract", form).await
    }
}

pub fn normalize_url(url: &str) -> String {
    let trimmed = url.trim();
    let without_scheme = URL_SCHEME_AND_WWW.replace(trimmed, "");
    URL_TRAILING_SLASHES
        .replace(&without_scheme, "")
        .to_lowercase()
}

pub fn is_supported_file_type(content_type: Option<&str>, filename: Option<&str>) -> bool {
    if let Some(ct) = content_type {
        let normalized = ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if SUPPORTED_TYPES.contains(&normalized.as_str()) {
            return true;
        }
    }
    if let Some(name) = filename
        && let Some(dot_idx) = name.rfind('.') {
            let ext = name[dot_idx..].to_ascii_lowercase();
            return SUPPORTED_EXTENSIONS.contains(&ext.as_str());
        }
    false
}
