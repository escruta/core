use crate::error::{AppError, AppResult};
use async_trait::async_trait;
use bytes::Bytes;

pub const INTERNAL_SECRET_HEADER: &str = "x-escruta-internal-secret";

#[async_trait]
pub trait BlobStorage: Send + Sync {
    async fn put(&self, key: &str, data: Bytes, content_type: Option<&str>) -> AppResult<()>;
    async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>>;
    async fn delete(&self, key: &str) -> AppResult<()>;
}

#[derive(Clone)]
pub struct WorkerR2BlobStorage {
    env: worker::Env,
}

impl WorkerR2BlobStorage {
    pub fn new(env: worker::Env) -> Self {
        Self { env }
    }
}

fn worker_err(context: &str) -> impl Fn(worker::Error) -> AppError + Send + Sync + 'static {
    let context = context.to_string();
    move |err| AppError::Internal(anyhow::anyhow!("{context}: {err}"))
}

#[async_trait]
impl BlobStorage for WorkerR2BlobStorage {
    async fn put(&self, key: &str, data: Bytes, content_type: Option<&str>) -> AppResult<()> {
        let env = self.env.clone();
        let key = key.to_string();
        let data = data.to_vec();
        let content_type = content_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        worker::send::SendFuture::new(async move {
            let bucket = env.bucket("UPLOADS").map_err(worker_err("R2 binding unavailable"))?;
            let mut builder = bucket.put(key.clone(), data);
            if let Some(content_type) = content_type {
                builder = builder.http_metadata(worker::HttpMetadata {
                    content_type: Some(content_type),
                    ..Default::default()
                });
            }
            builder
                .execute()
                .await
                .map_err(worker_err(&format!("R2 put failed for '{key}'")))?;
            Ok(())
        })
        .await
    }

    async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>> {
        let env = self.env.clone();
        let key = key.to_string();

        worker::send::SendFuture::new(async move {
            let bucket = env.bucket("UPLOADS").map_err(worker_err("R2 binding unavailable"))?;
            let Some(object) = bucket
                .get(key.clone())
                .execute()
                .await
                .map_err(worker_err(&format!("R2 get failed for '{key}'")))?
            else {
                return Ok(None);
            };
            let Some(body) = object.body() else {
                return Ok(Some(Vec::new()));
            };
            let bytes = body
                .bytes()
                .await
                .map_err(worker_err(&format!("Failed reading R2 body for '{key}'")))?;
            Ok(Some(bytes))
        })
        .await
    }

    async fn delete(&self, key: &str) -> AppResult<()> {
        let env = self.env.clone();
        let key = key.to_string();

        worker::send::SendFuture::new(async move {
            let bucket = env.bucket("UPLOADS").map_err(worker_err("R2 binding unavailable"))?;
            bucket
                .delete(key.clone())
                .await
                .map_err(worker_err(&format!("R2 delete failed for '{key}'")))?;
            Ok(())
        })
        .await
    }
}
