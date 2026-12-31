use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures::channel::{mpsc, oneshot};
use futures::future::Shared;
use futures::{FutureExt, Stream};
use serde::Serialize;
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

#[derive(Clone)]
pub struct SseSender {
    tx: mpsc::UnboundedSender<Bytes>,
    closed: Shared<oneshot::Receiver<()>>,
}

impl SseSender {
    pub fn channel() -> (Self, SseStreamResponse) {
        let (tx, rx) = mpsc::unbounded();
        let (closed_tx, closed_rx) = oneshot::channel();
        (
            Self {
                tx,
                closed: closed_rx.shared(),
            },
            SseStreamResponse {
                rx,
                _closed_tx: closed_tx,
                task: None,
            },
        )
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
        self.tx.unbounded_send(Bytes::from(frame)).is_ok()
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
        self.tx.unbounded_send(Bytes::from(frame)).is_ok()
    }

    pub async fn closed(&self) {
        let _ = self.closed.clone().await;
    }
}

pub struct SseStreamResponse {
    rx: mpsc::UnboundedReceiver<Bytes>,
    _closed_tx: oneshot::Sender<()>,
    task: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl SseStreamResponse {
    pub fn with_task<F>(mut self, task: F) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.task = Some(Box::pin(task));
        self
    }
}

impl IntoResponse for SseStreamResponse {
    fn into_response(self) -> Response {
        let body = Body::from_stream(SseBody {
            rx: self.rx,
            _closed_tx: self._closed_tx,
            task: self.task,
        });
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

struct SseBody {
    rx: mpsc::UnboundedReceiver<Bytes>,
    _closed_tx: oneshot::Sender<()>,
    task: Option<Pin<Box<dyn Future<Output = ()> + Send>>>,
}

impl Stream for SseBody {
    type Item = Result<Bytes, Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(task) = this.task.as_mut()
            && task.as_mut().poll(cx).is_ready()
        {
            this.task = None;
        }
        match Pin::new(&mut this.rx).poll_next(cx) {
            Poll::Ready(Some(bytes)) => Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;
    use http_body_util::BodyExt;

    #[test]
    fn response_body_drives_stream_task_to_completion() {
        let (sink, response) = SseSender::channel();
        let response = response.with_task(async move {
            sink.send_text("first", "one");
            sink.send_text("second", "two");
        });
        let body = response.into_response().into_body();
        let bytes = block_on(body.collect()).expect("collect SSE body").to_bytes();
        let text = String::from_utf8(bytes.to_vec()).expect("UTF-8 SSE body");

        assert!(text.contains("event:first\ndata:one\n\n"));
        assert!(text.contains("event:second\ndata:two\n\n"));
    }
}
