use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::models::ReasoningEffort;
use crate::services::service_http::build_http_client;
use async_trait::async_trait;
use axum::http::StatusCode;
use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub call_type: String,
    pub function: AiFunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiFunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiMessage {
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<AiToolCall>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl AiMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: None,
        }
    }

    pub fn assistant_tool_calls(content: Option<String>, tool_calls: Vec<AiToolCall>) -> Self {
        Self {
            role: "assistant".to_string(),
            content,
            tool_calls: Some(tool_calls),
            tool_call_id: None,
        }
    }

    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".to_string(),
            content: Some(content.into()),
            tool_calls: None,
            tool_call_id: Some(tool_call_id.into()),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct AiToolDefinition {
    #[serde(rename = "type")]
    pub tool_type: &'static str,
    pub function: AiFunctionDefinition,
}

#[derive(Debug, Clone, Serialize)]
pub struct AiFunctionDefinition {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

#[derive(Debug, Clone)]
pub struct AiCompletionRequest {
    pub messages: Vec<AiMessage>,
    pub tools: Vec<AiToolDefinition>,
    pub json_mode: bool,
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[derive(Debug, Clone, Default)]
pub struct AiCompletionResponse {
    pub content: String,
    pub reasoning_content: Option<String>,
    pub tool_calls: Vec<AiToolCall>,
}

#[derive(Debug, Clone)]
pub enum AiStreamChunk {
    Reasoning(String),
    Content(String),
    ToolCalls(Vec<AiToolCall>),
    Done,
}

#[async_trait]
pub trait AiProvider: Send + Sync {
    async fn complete(&self, request: AiCompletionRequest) -> AppResult<AiCompletionResponse>;

    async fn stream(
        &self,
        request: AiCompletionRequest,
    ) -> AppResult<mpsc::UnboundedReceiver<AppResult<AiStreamChunk>>>;
}

pub struct OpenAiProvider {
    client: reqwest::Client,
    completions_url: String,
    api_key: String,
    model: String,
    session_header: Option<(String, String)>,
}

impl OpenAiProvider {
    pub fn new(config: &AppConfig) -> anyhow::Result<Self> {
        let client = build_http_client(None, Some(Duration::from_secs(5)), None)?;

        let completions_url = build_completions_url(&config.ai_base_url);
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
            completions_url,
            api_key: config.ai_api_key.clone(),
            model: config.ai_model.clone(),
            session_header,
        })
    }

    fn build_request_body(&self, req: &AiCompletionRequest, stream: bool) -> Value {
        let effort = req.reasoning_effort.unwrap_or(ReasoningEffort::Low);
        let mut body = serde_json::json!({
            "model": self.model,
            "messages": req.messages,
            "temperature": 0.5,
            "reasoning_effort": effort.as_api_str(),
            "stream": stream,
        });

        if !req.tools.is_empty() {
            body["tools"] = serde_json::to_value(&req.tools).unwrap_or(Value::Null);
            body["tool_choice"] = Value::String("auto".to_string());
        }

        if req.json_mode && !stream {
            body["response_format"] = serde_json::json!({ "type": "json_object" });
        }

        body
    }

    fn apply_headers(&self, builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let mut b = builder
            .header("User-Agent", "escruta-core")
            .bearer_auth(&self.api_key);
        if let Some((name, value)) = &self.session_header {
            b = b.header(name, value);
        }
        b
    }

    async fn send_with_retry(
        &self,
        body: &Value,
        timeout: Option<Duration>,
    ) -> AppResult<reqwest::Response> {
        let mut attempt = 0;
        let max_attempts = 3;
        loop {
            attempt += 1;
            let mut req_builder = self.apply_headers(self.client.post(&self.completions_url));
            if let Some(t) = timeout {
                req_builder = req_builder.timeout(t);
            }
            let result = req_builder.json(body).send().await;

            match result {
                Ok(resp) => {
                    let status = resp.status();
                    if status.is_success() {
                        return Ok(resp);
                    }
                    let status_code = status.as_u16();
                    let err_body = resp.text().await.unwrap_or_default();
                    tracing::warn!(
                        "AI provider returned HTTP {} (attempt {}): {}",
                        status_code,
                        attempt,
                        truncate_log(&err_body, 300)
                    );

                    // Match application.yml: exclude-on-http-codes: 429 (do not retry 429)
                    if status_code == 429 {
                        return Err(AppError::AiRetryable);
                    }

                    // Retry transient 5xx responses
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
                    tracing::warn!("AI request failed (attempt {}): {}", attempt, err);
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

impl OpenAiProvider {
    async fn complete_inner(&self, request: AiCompletionRequest) -> AppResult<AiCompletionResponse> {
        let mut body = self.build_request_body(&request, false);
        let resp = match self
            .send_with_retry(&body, Some(Duration::from_secs(120)))
            .await
        {
            Ok(r) => r,
            Err(AppError::AiFatal(StatusCode::BAD_REQUEST)) if request.json_mode => {
                // Some OpenAI-compatible providers reject `response_format` or `reasoning_effort`;
                // fall back gracefully without `response_format`.
                if let Some(obj) = body.as_object_mut() {
                    obj.remove("response_format");
                    obj.remove("reasoning_effort");
                }
                self.send_with_retry(&body, Some(Duration::from_secs(120)))
                    .await?
            }
            Err(e) => return Err(e),
        };

        let raw: Value = resp
            .json()
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Invalid AI JSON response: {e}")))?;

        let choice = raw
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .ok_or_else(|| {
                AppError::status(
                    StatusCode::BAD_GATEWAY,
                    "The AI provider returned an empty response",
                )
            })?;

        let message = choice.get("message").ok_or_else(|| {
            AppError::status(
                StatusCode::BAD_GATEWAY,
                "The AI provider returned an empty response",
            )
        })?;

        let content = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let reasoning_content = message
            .get("reasoning_content")
            .or_else(|| message.get("reasoning"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let tool_calls = message
            .get("tool_calls")
            .and_then(|v| serde_json::from_value::<Vec<AiToolCall>>(v.clone()).ok())
            .unwrap_or_default();

        Ok(AiCompletionResponse {
            content,
            reasoning_content,
            tool_calls,
        })
    }

    async fn stream_inner(
        &self,
        request: AiCompletionRequest,
    ) -> AppResult<mpsc::UnboundedReceiver<AppResult<AiStreamChunk>>> {
        let body = self.build_request_body(&request, true);
        let resp = self.send_with_retry(&body, None).await?;
        let (tx, rx) = mpsc::unbounded_channel();

        crate::runtime::spawn(async move {
            let mut byte_stream = resp.bytes_stream();
            let mut line_buffer = String::new();
            let mut pending_calls: BTreeMap<usize, (String, String, String)> = BTreeMap::new();

            while let Some(chunk_res) = byte_stream.next().await {
                if tx.is_closed() {
                    return;
                }
                let bytes = match chunk_res {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(AppError::Internal(anyhow::anyhow!(
                            "AI stream error: {e}"
                        ))));
                        return;
                    }
                };
                line_buffer.push_str(&String::from_utf8_lossy(&bytes));

                while let Some(pos) = line_buffer.find('\n') {
                    let line = line_buffer[..pos].trim_end_matches('\r').to_string();
                    line_buffer.drain(..=pos);

                    let Some(data) = line
                        .strip_prefix("data:")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };

                    if data == "[DONE]" {
                        if !pending_calls.is_empty() {
                            let calls = finalize_tool_calls(&mut pending_calls);
                            let _ = tx.send(Ok(AiStreamChunk::ToolCalls(calls)));
                        }
                        let _ = tx.send(Ok(AiStreamChunk::Done));
                        return;
                    }

                    let Ok(parsed) = serde_json::from_str::<Value>(data) else {
                        continue;
                    };

                    let Some(choice) = parsed
                        .get("choices")
                        .and_then(Value::as_array)
                        .and_then(|c| c.first())
                    else {
                        continue;
                    };

                    if let Some(delta) = choice.get("delta") {
                        if let Some(reasoning) = delta
                            .get("reasoning_content")
                            .or_else(|| delta.get("reasoning"))
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            && tx
                                .send(Ok(AiStreamChunk::Reasoning(reasoning.to_string())))
                                .is_err()
                            {
                                return;
                            }

                        if let Some(content) = delta
                            .get("content")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            && tx
                                .send(Ok(AiStreamChunk::Content(content.to_string())))
                                .is_err()
                            {
                                return;
                            }

                        if let Some(tc_arr) = delta.get("tool_calls").and_then(Value::as_array) {
                            for tc in tc_arr {
                                let idx = tc.get("index").and_then(Value::as_u64).unwrap_or(0)
                                    as usize;
                                let entry = pending_calls
                                    .entry(idx)
                                    .or_insert_with(|| (String::new(), String::new(), String::new()));
                                if let Some(id) = tc.get("id").and_then(Value::as_str) {
                                    entry.0.push_str(id);
                                }
                                if let Some(func) = tc.get("function") {
                                    if let Some(name) = func.get("name").and_then(Value::as_str) {
                                        entry.1.push_str(name);
                                    }
                                    if let Some(args) =
                                        func.get("arguments").and_then(Value::as_str)
                                    {
                                        entry.2.push_str(args);
                                    }
                                }
                            }
                        }
                    }

                    if choice
                        .get("finish_reason")
                        .and_then(Value::as_str)
                        == Some("tool_calls")
                        && !pending_calls.is_empty()
                    {
                        let calls = finalize_tool_calls(&mut pending_calls);
                        if tx.send(Ok(AiStreamChunk::ToolCalls(calls))).is_err() {
                            return;
                        }
                    }
                }
            }

            if !pending_calls.is_empty() {
                let calls = finalize_tool_calls(&mut pending_calls);
                let _ = tx.send(Ok(AiStreamChunk::ToolCalls(calls)));
            }
            let _ = tx.send(Ok(AiStreamChunk::Done));
        });

        Ok(rx)
    }
}

#[async_trait]
impl AiProvider for OpenAiProvider {
    async fn complete(&self, request: AiCompletionRequest) -> AppResult<AiCompletionResponse> {
        worker::send::SendFuture::new(async move { self.complete_inner(request).await }).await
    }

    async fn stream(
        &self,
        request: AiCompletionRequest,
    ) -> AppResult<mpsc::UnboundedReceiver<AppResult<AiStreamChunk>>> {
        worker::send::SendFuture::new(async move { self.stream_inner(request).await }).await
    }
}

fn finalize_tool_calls(
    pending: &mut BTreeMap<usize, (String, String, String)>,
) -> Vec<AiToolCall> {
    let taken = std::mem::take(pending);
    taken
        .into_iter()
        .enumerate()
        .map(|(i, (_, (id, name, arguments)))| AiToolCall {
            id: if id.is_empty() {
                format!("call_{i}")
            } else {
                id
            },
            call_type: "function".to_string(),
            function: AiFunctionCall { name, arguments },
        })
        .collect()
}

pub fn build_completions_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/chat/completions") {
        trimmed.to_string()
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/chat/completions")
    } else {
        format!("{trimmed}/v1/chat/completions")
    }
}

/// Calls the AI provider asking for a structured JSON entity matching `schema_hint`
/// and cleanly strips `<think>...</think>` blocks or markdown code fences before deserializing.
pub async fn complete_structured<T: DeserializeOwned>(
    ai: &dyn AiProvider,
    system_prompt: Option<&str>,
    user_prompt: &str,
    schema_hint: &str,
) -> AppResult<T> {
    let format_instruction = format!(
        "\n\nYour response MUST be valid raw JSON (no markdown code fences, no extra prose) matching this schema:\n{schema_hint}"
    );

    let mut messages = Vec::new();
    if let Some(sys) = system_prompt {
        messages.push(AiMessage::system(format!("{sys}{format_instruction}")));
        messages.push(AiMessage::user(user_prompt));
    } else {
        messages.push(AiMessage::user(format!("{user_prompt}{format_instruction}")));
    }

    let resp = ai
        .complete(AiCompletionRequest {
            messages,
            tools: Vec::new(),
            json_mode: true,
            reasoning_effort: None,
        })
        .await?;

    parse_structured_json(&resp.content)
}

pub fn parse_structured_json<T: DeserializeOwned>(raw: &str) -> AppResult<T> {
    let stripped = strip_thinking_and_fences(raw);
    if let Ok(parsed) = serde_json::from_str::<T>(&stripped) {
        return Ok(parsed);
    }

    // Fallback: extract the outermost JSON object `{ ... }`
    if let (Some(start), Some(end)) = (stripped.find('{'), stripped.rfind('}'))
        && start < end
            && let Ok(parsed) = serde_json::from_str::<T>(&stripped[start..=end]) {
                return Ok(parsed);
            }

    Err(AppError::Internal(anyhow::anyhow!(
        "Failed to parse structured JSON from AI response: {}",
        truncate_log(&stripped, 300)
    )))
}

fn strip_thinking_and_fences(raw: &str) -> String {
    let mut cleaned = String::new();
    {
        let mut parser =
            crate::services::think_parser::ThinkTagStreamParser::new(|_| {}, |a| cleaned.push_str(a));
        parser.accept(raw);
        parser.flush();
    }
    let trimmed = cleaned.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest
            .find('\n')
            .map(|idx| &rest[idx + 1..])
            .unwrap_or(rest);
        if let Some(inner) = after_lang.trim_end().strip_suffix("```") {
            return inner.trim().to_string();
        }
    }
    trimmed.to_string()
}

fn truncate_log(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ExampleQuestions;

    #[test]
    fn builds_completions_url_correctly() {
        assert_eq!(
            build_completions_url("https://api.openai.com"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            build_completions_url("https://api.openai.com/v1/"),
            "https://api.openai.com/v1/chat/completions"
        );
        assert_eq!(
            build_completions_url("https://proxy.example/v1/chat/completions"),
            "https://proxy.example/v1/chat/completions"
        );
    }

    #[test]
    fn parses_structured_json_with_fences_and_think_tags() {
        let raw = "<think>planning...</think>\n```json\n{\"questions\": [\"Q1?\", \"Q2?\"]}\n```";
        let parsed: ExampleQuestions = parse_structured_json(raw).unwrap();
        assert_eq!(parsed.questions, vec!["Q1?", "Q2?"]);
    }
}
