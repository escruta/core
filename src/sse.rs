use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::Serialize;
use std::convert::Infallible;
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use tokio_stream::StreamExt;

/// Wire-compatible SSE event emitter matching Spring MVC's `SseEmitter` formatting:
/// `event:<name>\ndata:<line>\n\n` (no space after `event:` or `data:`),
/// which the Escruta frontend expects when slicing `line.slice(5)`.
#[derive(Clone)]
pub struct SseSender {
    tx: mpsc::UnboundedSender<Bytes>,
}

impl SseSender {
    pub fn channel() -> (Self, SseStreamResponse) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, SseStreamResponse { rx })
    }

    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }

    pub fn send_text(&self, event_name: &str, data: &str) -> bool {
        let mut frame = String::with_capacity(event_name.len() + data.len() + 16);
        frame.push_str("event:");
        frame.push_str(event_name);
        frame.push('\n');
        for line in data.split('\n') {
            frame.push_str("data:");
            frame.push_str(line.trim_end_matches('\r'));
            frame.push('\n');
        }
        frame.push('\n');
        self.tx.send(Bytes::from(frame)).is_ok()
    }

    pub fn send_json<T: Serialize>(&self, event_name: &str, value: &T) -> bool {
        match serde_json::to_string(value) {
            Ok(json) => self.send_text(event_name, &json),
            Err(e) => {
                tracing::warn!("Failed to serialize SSE payload for {}: {}", event_name, e);
                false
            }
        }
    }

    pub fn send_comment(&self, comment: &str) -> bool {
        let frame = format!(":{comment}\n\n");
        self.tx.send(Bytes::from(frame)).is_ok()
    }

    pub async fn closed(&self) {
        self.tx.closed().await
    }
}

pub struct SseStreamResponse {
    rx: mpsc::UnboundedReceiver<Bytes>,
}

impl IntoResponse for SseStreamResponse {
    fn into_response(self) -> Response {
        let stream = UnboundedReceiverStream::new(self.rx).map(Ok::<Bytes, Infallible>);
        let body = Body::from_stream(stream);
        let mut response = (StatusCode::OK, body).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream;charset=UTF-8"),
        );
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        headers.insert(
            header::HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        );
        response
    }
}
