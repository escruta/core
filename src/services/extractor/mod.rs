mod clean;
mod html;
mod http;
mod office;
mod pdf;
mod text;

use crate::error::{AppError, AppResult};
use crate::models::ExtractorResponse;
use async_trait::async_trait;
use std::path::Path;
use url::Url;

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

const HTML_MIME_TYPES: &[&str] = &["text/html", "application/xhtml+xml"];
const PDF_MIME_TYPES: &[&str] = &["application/pdf", "application/x-pdf"];
const TEXT_MIME_TYPES: &[&str] = &["text/plain", "text/markdown", "text/x-markdown"];

#[async_trait]
pub trait ContentExtractor: Send + Sync {
    async fn extract_file(&self, file_path: &Path, filename: &str) -> AppResult<ExtractorResponse>;
    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse>;
}

#[derive(Clone)]
pub struct NativeContentExtractor {
    client: reqwest::Client,
    allow_private_ips: bool,
}

impl NativeContentExtractor {
    pub fn new() -> anyhow::Result<Self> {
        let client = http::build_http_client(false)?;
        Ok(Self {
            client,
            allow_private_ips: false,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_allow_private_ips() -> anyhow::Result<Self> {
        let client = http::build_http_client(true)?;
        Ok(Self {
            client,
            allow_private_ips: true,
        })
    }
}

#[async_trait]
impl ContentExtractor for NativeContentExtractor {
    async fn extract_file(&self, file_path: &Path, filename: &str) -> AppResult<ExtractorResponse> {
        let bytes = tokio::fs::read(file_path).await.map_err(|e| {
            AppError::Internal(anyhow::anyhow!(
                "Failed to read uploaded file {}: {e}",
                file_path.display()
            ))
        })?;
        let filename_owned = filename.to_string();

        let (title, content) = tokio::task::spawn_blocking(move || {
            extract_file_bytes(bytes, &filename_owned)
        })
        .await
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
        let fetched = http::fetch_url(&self.client, url, self.allow_private_ips).await?;

        let (title, content) = tokio::task::spawn_blocking(move || extract_fetched_url(fetched))
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Extraction task failed: {e}")))??;

        if content.trim().is_empty() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "No readable content could be extracted from the provided URL"
            )));
        }

        Ok(ExtractorResponse {
            title,
            content: Some(content),
        })
    }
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
        && let Some(dot_idx) = name.rfind('.')
    {
        let ext = name[dot_idx..].to_ascii_lowercase();
        return SUPPORTED_EXTENSIONS.contains(&ext.as_str());
    }
    false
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

fn extract_fetched_url(fetched: http::FetchedUrl) -> AppResult<(Option<String>, String)> {
    let (url_stem, url_ext) = Url::parse(&fetched.final_url)
        .ok()
        .and_then(|u| u.path_segments()?.next_back().map(str::to_string))
        .filter(|seg| !seg.is_empty())
        .map(|seg| split_stem_and_ext(&seg))
        .unwrap_or((None, String::new()));

    let fallback_ref = url_stem.as_deref();
    let mime = fetched.content_type.as_str();
    let charset = fetched.charset.as_deref();

    // 1. PDF
    if PDF_MIME_TYPES.contains(&mime) || url_ext == ".pdf" || is_pdf_magic(&fetched.bytes) {
        return pdf::extract_pdf_bytes(fetched.bytes, fallback_ref);
    }

    // 2. HTML
    let is_html = if !mime.is_empty() {
        HTML_MIME_TYPES.contains(&mime)
    } else {
        matches!(url_ext.as_str(), "" | ".html" | ".htm")
    };
    if is_html {
        let html_text = clean::decode_text_bytes(&fetched.bytes, charset);
        let (title, content) = html::extract_html(&html_text, &fetched.final_url);
        return Ok((title.or_else(|| clean::clean_title(fallback_ref)), content));
    }

    // 3. Microsoft Office documents
    if let Some(office_fmt) = office::detect_office_format(Some(mime), Some(&url_ext)) {
        return office::extract_office_bytes(fetched.bytes, office_fmt, fallback_ref);
    }

    // 4. CSV
    if mime == "text/csv" || url_ext == ".csv" {
        return Ok(text::extract_csv(&fetched.bytes, charset, fallback_ref));
    }

    // 5. Plain text / Markdown
    if TEXT_MIME_TYPES.contains(&mime) || matches!(url_ext.as_str(), ".txt" | ".md" | ".markdown") {
        return Ok(text::extract_plain_text(&fetched.bytes, charset, fallback_ref));
    }

    Err(AppError::Internal(anyhow::anyhow!(
        "Unsupported remote content type: '{}'",
        if mime.is_empty() { "unknown" } else { mime }
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header;
    use axum::routing::get;
    use axum::Router;

    #[test]
    fn supported_file_types_excludes_audio_and_allows_documents() {
        assert!(is_supported_file_type(Some("application/pdf"), Some("a.pdf")));
        assert!(is_supported_file_type(None, Some("paper.docx")));
        assert!(is_supported_file_type(None, Some("slides.pptx")));
        assert!(is_supported_file_type(None, Some("sheet.xlsx")));
        assert!(is_supported_file_type(None, Some("legacy.doc")));
        assert!(is_supported_file_type(None, Some("legacy.xls")));
        assert!(is_supported_file_type(None, Some("legacy.ppt")));
        assert!(is_supported_file_type(None, Some("notes.md")));
        assert!(is_supported_file_type(None, Some("data.csv")));
        assert!(is_supported_file_type(Some("text/html; charset=utf-8"), None));

        // Audio formats are intentionally unsupported
        assert!(!is_supported_file_type(Some("audio/mpeg"), Some("podcast.mp3")));
        assert!(!is_supported_file_type(Some("audio/wav"), Some("voice.wav")));
        assert!(!is_supported_file_type(None, Some("audio.mp3")));
        assert!(!is_supported_file_type(None, Some("audio.wav")));
    }

    #[tokio::test]
    async fn extracts_html_and_csv_from_local_http_server() {
        let app = Router::new()
            .route(
                "/article",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                        r#"<!doctype html><html><head><title>Rust Extraction</title></head><body>
                        <article>
                            <h1>Native Rust Extraction</h1>
                            <p>Moving document extraction directly into Escruta Core eliminates network hops, simplifies deployment, and improves throughput for PDF, Office, and HTML documents.</p>
                            <p>Readability and Trafilatura heuristics remove boilerplate navigation while preserving structured Markdown content.</p>
                        </article>
                        </body></html>"#,
                    )
                }),
            )
            .route(
                "/data.csv",
                get(|| async {
                    (
                        [(header::CONTENT_TYPE, "text/csv; charset=utf-8")],
                        "Language,Speed\nRust,Fast\n",
                    )
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let extractor = NativeContentExtractor::new_allow_private_ips().unwrap();

        let html_res = extractor
            .extract_url(&format!("http://{addr}/article"))
            .await
            .expect("extract html url");
        assert_eq!(html_res.title.as_deref(), Some("Native Rust Extraction"));
        let html_content = html_res.content.unwrap();
        assert!(html_content.contains("eliminates network hops"));

        let csv_res = extractor
            .extract_url(&format!("http://{addr}/data.csv"))
            .await
            .expect("extract csv url");
        assert_eq!(csv_res.title.as_deref(), Some("data"));
        let csv_content = csv_res.content.unwrap();
        assert!(csv_content.contains("| Language | Speed |"));
        assert!(csv_content.contains("| Rust | Fast |"));

        // Verify SSRF-protected default extractor blocks localhost
        let ssrf_extractor = NativeContentExtractor::new().unwrap();
        let blocked = ssrf_extractor
            .extract_url(&format!("http://{addr}/article"))
            .await;
        assert!(blocked.is_err(), "SSRF protection must block 127.0.0.1");

        server.abort();
    }

    #[tokio::test]
    async fn extracts_files_end_to_end_via_content_extractor_trait() {
        let dir = std::env::temp_dir().join(format!("escruta-extract-test-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await.unwrap();

        let extractor = NativeContentExtractor::new().unwrap();

        // 1. Real PDF file
        let mut pdf_builder = pdf_oxide::writer::DocumentBuilder::new().title("Paper Title");
        pdf_builder
            .page(pdf_oxide::writer::PageSize::Letter)
            .heading(1, "Abstract")
            .text("Native Rust PDF extraction works without Python.")
            .done();
        let pdf_path = dir.join("upload-1.bin");
        tokio::fs::write(&pdf_path, pdf_builder.build().unwrap())
            .await
            .unwrap();
        let pdf_resp = extractor
            .extract_file(&pdf_path, "paper.pdf")
            .await
            .expect("extract pdf file");
        assert_eq!(pdf_resp.title.as_deref(), Some("Paper Title"));
        assert!(pdf_resp
            .content
            .as_deref()
            .unwrap_or("")
            .contains("Native Rust PDF extraction"));

        // 2. Real DOCX file
        let mut docx_buf = std::io::Cursor::new(Vec::new());
        office_oxide::create::create_from_markdown_to_writer(
            "# Study Notes\n\nKey takeaway from chapter 1.\n",
            office_oxide::DocumentFormat::Docx,
            &mut docx_buf,
        )
        .unwrap();
        let docx_path = dir.join("upload-2.bin");
        tokio::fs::write(&docx_path, docx_buf.into_inner())
            .await
            .unwrap();
        let docx_resp = extractor
            .extract_file(&docx_path, "notes.docx")
            .await
            .expect("extract docx file");
        assert!(docx_resp
            .content
            .as_deref()
            .unwrap_or("")
            .contains("Key takeaway from chapter 1."));

        // 3. Reject unsupported audio file
        let mp3_path = dir.join("upload-3.bin");
        tokio::fs::write(&mp3_path, b"ID3fake").await.unwrap();
        assert!(extractor.extract_file(&mp3_path, "audio.mp3").await.is_err());

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
