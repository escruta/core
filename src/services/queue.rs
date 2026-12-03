use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::services::storage::INTERNAL_SECRET_HEADER;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum QueueJobKind {
    Source,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct QueueJobMessage {
    pub kind: QueueJobKind,
    pub job_id: Uuid,
}

/// Outcome returned by serverless job execution handlers so queue consumers
/// know whether to ACK (`Ack`) or retry with backoff (`Retry`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobExecutionOutcome {
    Ack,
    Retry(String),
}

/// Asynchronous job queue abstraction.
/// Backed by Cloudflare Queues (`JOBS_QUEUE`) via the Worker bindings gateway in production,
/// or an explicit local channel in standalone development.
#[async_trait]
pub trait JobQueue: Send + Sync {
    async fn enqueue(&self, message: QueueJobMessage) -> AppResult<()>;
}

/// Cloudflare Queues producer client talking to the Worker's `BindingsGateway`
/// outbound intercept (`http://bindings.internal/queues/jobs`).
#[derive(Clone)]
pub struct WorkerJobQueue {
    client: reqwest::Client,
    endpoint: String,
    internal_secret: String,
}

impl WorkerJobQueue {
    pub fn new(config: &AppConfig) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()?;

        Ok(Self {
            client,
            endpoint: format!("{}/queues/jobs", config.bindings_url.trim_end_matches('/')),
            internal_secret: config.internal_secret.clone(),
        })
    }
}

#[async_trait]
impl JobQueue for WorkerJobQueue {
    async fn enqueue(&self, message: QueueJobMessage) -> AppResult<()> {
        let resp = self
            .client
            .post(&self.endpoint)
            .header(INTERNAL_SECRET_HEADER, &self.internal_secret)
            .json(&message)
            .send()
            .await
            .map_err(|e| {
                AppError::Internal(anyhow::anyhow!(
                    "Failed to enqueue {:?} job {}: {e}",
                    message.kind,
                    message.job_id
                ))
            })?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "Queue gateway rejected {:?} job {} with HTTP {status}: {body}",
                message.kind,
                message.job_id
            )));
        }

        Ok(())
    }
}

/// Local in-process queue channel used ONLY when running `cargo run` standalone
/// outside Cloudflare Workers/Containers.
#[derive(Clone)]
pub struct LocalChannelJobQueue {
    tx: mpsc::UnboundedSender<QueueJobMessage>,
}

impl LocalChannelJobQueue {
    pub fn channel() -> (Self, mpsc::UnboundedReceiver<QueueJobMessage>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Self { tx }, rx)
    }
}

#[async_trait]
impl JobQueue for LocalChannelJobQueue {
    async fn enqueue(&self, message: QueueJobMessage) -> AppResult<()> {
        self.tx.send(message).map_err(|e| {
            AppError::Internal(anyhow::anyhow!("Local job queue receiver closed: {e}"))
        })
    }
}
