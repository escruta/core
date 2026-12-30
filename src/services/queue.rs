use crate::error::{AppError, AppResult};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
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

#[async_trait]
pub trait JobQueue: Send + Sync {
    async fn enqueue(&self, message: QueueJobMessage) -> AppResult<()>;
}

#[derive(Clone)]
pub struct WorkerQueueJobQueue {
    env: worker::Env,
}

impl WorkerQueueJobQueue {
    pub fn new(env: worker::Env) -> Self {
        Self { env }
    }
}

#[async_trait]
impl JobQueue for WorkerQueueJobQueue {
    async fn enqueue(&self, message: QueueJobMessage) -> AppResult<()> {
        let env = self.env.clone();
        worker::send::SendFuture::new(async move {
            let queue = env
                .queue("JOBS_QUEUE")
                .map_err(|e| AppError::Internal(anyhow::anyhow!("JOBS_QUEUE binding unavailable: {e}")))?;
            queue.send(message.clone()).await.map_err(|e| {
                AppError::Internal(anyhow::anyhow!(
                    "Failed to enqueue {:?} job {}: {e}",
                    message.kind,
                    message.job_id
                ))
            })
        })
        .await
    }
}
