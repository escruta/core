use crate::error::{AppError, AppResult};
use serde_json::Value;
use url::Url;

/// Ensures a provider API key is configured before issuing a paid network request.
pub(crate) fn ensure_api_key(api_key: &str, env_name: &str, service: &str) -> AppResult<()> {
    if api_key.trim().is_empty() {
        return Err(AppError::Internal(anyhow::anyhow!(
            "{service} is not configured: set {env_name}"
        )));
    }
    Ok(())
}

/// Validates and normalizes an HTTP(S) URL before handing it to an external extraction service.
pub(crate) fn validate_http_url(raw_url: &str) -> AppResult<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("URL cannot be empty".to_string()));
    }
    let parsed =
        Url::parse(trimmed).map_err(|e| AppError::BadRequest(format!("Invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::BadRequest(
            "Only HTTP(S) URLs are supported".to_string(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(AppError::BadRequest(
            "URL must include a valid host".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Collapses whitespace, rejects generic/empty titles, and truncates to 200 characters.
pub(crate) fn normalize_title(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("untitled") {
        return None;
    }
    Some(trimmed.chars().take(200).collect())
}

pub(crate) fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut out: String = value.chars().take(max_chars).collect();
    if value.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Builds an error from a non-2xx provider response, preserving the provider's JSON error message.
pub(crate) fn http_error(service: &str, status: reqwest::StatusCode, body: &str) -> AppError {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| json_error_message(&value))
        .unwrap_or_else(|| truncate_chars(body.trim(), 400));
    if detail.is_empty() {
        AppError::Internal(anyhow::anyhow!("{service} returned HTTP {status}"))
    } else {
        AppError::Internal(anyhow::anyhow!(
            "{service} returned HTTP {status}: {detail}"
        ))
    }
}

pub(crate) fn json_error_message(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(truncate_chars(s.trim(), 400)),
        Value::Object(map) => ["error", "message", "detail", "code"]
            .iter()
            .find_map(|key| map.get(*key).and_then(json_error_message)),
        _ => None,
    }
}
