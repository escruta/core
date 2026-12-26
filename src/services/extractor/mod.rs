mod clean;
mod html;
mod office;
mod pdf;
mod text;
mod tinyfish;

use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::models::ExtractorResponse;
use async_trait::async_trait;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const EXTRACTION_TIMEOUT: Duration = Duration::from_secs(120);
const SERVICE_TIMEOUT: Duration = Duration::from_secs(150);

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
    "application/xhtml+xml",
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
    ".xls",
    ".xlsx",
    ".ppt",
    ".pptx",
];

#[async_trait]
pub trait ContentExtractor: Send + Sync {
    async fn extract_bytes(&self, bytes: Vec<u8>, filename: &str) -> AppResult<ExtractorResponse>;
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse>;
}

#[async_trait]
trait UrlExtractor: Send + Sync {
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse>;
}

/// Content extractor that delegates URL extraction to TinyFish TinyFetch and parses
/// uploaded files locally in Rust.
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
    async fn extract_bytes(&self, bytes: Vec<u8>, filename: &str) -> AppResult<ExtractorResponse> {
        if bytes.is_empty() {
            return Err(AppError::BadRequest(
                "Uploaded file cannot be empty".to_string(),
            ));
        }

        let filename_owned = filename.to_string();

        let (title, content) = tokio::time::timeout(
            EXTRACTION_TIMEOUT,
            tokio::task::spawn_blocking(move || extract_file_bytes(bytes, &filename_owned)),
        )
        .await
        .map_err(|_| {
            AppError::Internal(anyhow::anyhow!(
                "Document extraction timed out after {}s",
                EXTRACTION_TIMEOUT.as_secs()
            ))
        })?
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Extraction task failed: {e}")))??;

        if content.trim().is_empty() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "No readable content could be extracted from the provided file"
            )));
        }

        Ok(ExtractorResponse {
            title,
            content: Some(content),
        })
    }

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
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(SERVICE_TIMEOUT)
        .user_agent("escruta-core/0.1")
        .build()?;

    let url_extractor: Arc<dyn UrlExtractor> = Arc::new(tinyfish::TinyFishFetchClient::new(
        client,
        config.tinyfish_api_key.clone(),
        config.tinyfish_fetch_url.clone(),
    ));

    Ok(Arc::new(ServiceContentExtractor::new(url_extractor)))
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
    if let Some(name) = filename {
        let ext = file_extension(name);
        if !ext.is_empty() {
            return SUPPORTED_EXTENSIONS.contains(&ext.as_str());
        }
    }
    false
}

fn file_extension(filename: &str) -> String {
    let base = Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(filename);
    match base.rfind('.') {
        Some(idx) if idx > 0 => base[idx..].to_ascii_lowercase(),
        _ => String::new(),
    }
}

fn split_stem_and_ext(filename: &str) -> (Option<String>, String) {
    let base = Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(filename);
    match base.rfind('.') {
        Some(idx) if idx > 0 => {
            let stem = base[..idx].trim();
            let ext = base[idx..].to_ascii_lowercase();
            ((!stem.is_empty()).then(|| stem.to_string()), ext)
        }
        _ => {
            let stem = base.trim();
            ((!stem.is_empty()).then(|| stem.to_string()), String::new())
        }
    }
}

fn is_pdf_magic(bytes: &[u8]) -> bool {
    bytes.starts_with(b"%PDF")
}

fn extract_file_bytes(bytes: Vec<u8>, filename: &str) -> AppResult<(Option<String>, String)> {
    let (fallback_title, ext) = split_stem_and_ext(filename);
    let fallback_ref = fallback_title.as_deref();

    if ext == ".pdf" || is_pdf_magic(&bytes) {
        return pdf::extract_pdf_bytes(bytes, fallback_ref);
    }

    if matches!(ext.as_str(), ".html" | ".htm") {
        let html_text = clean::decode_text_bytes(&bytes, None);
        let (title, content) = html::extract_html(&html_text, "");
        return Ok((title.or_else(|| clean::clean_title(fallback_ref)), content));
    }

    if let Some(office_fmt) = office::detect_office_format(None, Some(&ext)) {
        return office::extract_office_bytes(bytes, office_fmt, fallback_ref);
    }

    if ext == ".csv" {
        return Ok(text::extract_csv(&bytes, None, fallback_ref));
    }

    if matches!(ext.as_str(), ".txt" | ".md" | ".markdown") {
        return Ok(text::extract_plain_text(&bytes, None, fallback_ref));
    }

    Err(AppError::BadRequest(format!(
        "Unsupported file extension: '{ext}'"
    )))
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

    #[test]
    fn supported_file_types_excludes_audio_and_allows_documents() {
        assert!(is_supported_file_type(
            Some("application/pdf"),
            Some("a.pdf")
        ));
        assert!(is_supported_file_type(None, Some("paper.docx")));
        assert!(is_supported_file_type(None, Some("slides.pptx")));
        assert!(is_supported_file_type(None, Some("sheet.xlsx")));
        assert!(is_supported_file_type(None, Some("legacy.doc")));
        assert!(is_supported_file_type(None, Some("legacy.xls")));
        assert!(is_supported_file_type(None, Some("legacy.ppt")));
        assert!(is_supported_file_type(None, Some("notes.md")));
        assert!(is_supported_file_type(None, Some("data.csv")));
        assert!(is_supported_file_type(
            Some("text/html; charset=utf-8"),
            None
        ));

        // Audio formats are intentionally unsupported
        assert!(!is_supported_file_type(
            Some("audio/mpeg"),
            Some("podcast.mp3")
        ));
        assert!(!is_supported_file_type(
            Some("audio/wav"),
            Some("voice.wav")
        ));
        assert!(!is_supported_file_type(None, Some("audio.mp3")));
        assert!(!is_supported_file_type(None, Some("audio.wav")));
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
    async fn rejects_unsupported_extension_without_calling_service() {
        let extractor = build_extractor("http://127.0.0.1:9");

        let err = extractor
            .extract_bytes(b"ID3fake".to_vec(), "audio.mp3")
            .await
            .expect_err("audio must be rejected");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn plain_text_and_markdown_files_are_decoded_locally() {
        let extractor = build_extractor("http://127.0.0.1:9");

        let response = extractor
            .extract_bytes(b"\xEF\xBB\xBF# Notes\r\n\r\nHello world.\r\n".to_vec(), "notes.md")
            .await
            .expect("markdown should decode locally");
        assert_eq!(response.title.as_deref(), Some("Notes"));
        assert_eq!(response.content.as_deref(), Some("# Notes\n\nHello world."));
    }

    #[tokio::test]
    async fn native_file_parsers_extract_pdf_and_docx() {
        let extractor = build_extractor("http://127.0.0.1:9");

        let mut pdf_builder = pdf_oxide::writer::DocumentBuilder::new().title("Paper Title");
        pdf_builder
            .page(pdf_oxide::writer::PageSize::Letter)
            .heading(1, "Abstract")
            .text("Native Rust PDF extraction works without Python.")
            .done();
        let pdf_resp = extractor
            .extract_bytes(pdf_builder.build().unwrap(), "paper.pdf")
            .await
            .expect("extract pdf bytes");
        assert_eq!(pdf_resp.title.as_deref(), Some("Paper Title"));
        assert!(pdf_resp
            .content
            .as_deref()
            .unwrap_or("")
            .contains("Native Rust PDF extraction"));

        let mut docx_buf = std::io::Cursor::new(Vec::new());
        office_oxide::create::create_from_markdown_to_writer(
            "# Study Notes\n\nKey takeaway from chapter 1.\n",
            office_oxide::DocumentFormat::Docx,
            &mut docx_buf,
        )
        .unwrap();
        let docx_resp = extractor
            .extract_bytes(docx_buf.into_inner(), "notes.docx")
            .await
            .expect("extract docx bytes");
        assert!(docx_resp
            .content
            .as_deref()
            .unwrap_or("")
            .contains("Key takeaway from chapter 1."));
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
