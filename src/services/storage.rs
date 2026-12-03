use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use async_trait::async_trait;
use bytes::Bytes;
use parking_lot::RwLock;
use reqwest::StatusCode;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const INTERNAL_SECRET_HEADER: &str = "x-escruta-internal-secret";

/// Stateless object storage abstraction for uploaded source files.
/// Backed by Cloudflare R2 via the Worker bindings gateway in production,
/// and an in-memory store for local standalone development and tests.
#[async_trait]
pub trait BlobStorage: Send + Sync {
    async fn put(&self, key: &str, data: Bytes, content_type: Option<&str>) -> AppResult<()>;
    async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>>;
    async fn delete(&self, key: &str) -> AppResult<()>;
}

/// Cloudflare R2 storage client talking to the Worker's `BindingsGateway`
/// outbound intercept (`http://bindings.internal/r2/{key}`).
#[derive(Clone)]
pub struct WorkerR2BlobStorage {
    client: reqwest::Client,
    base_url: String,
    internal_secret: String,
}

impl WorkerR2BlobStorage {
    pub fn new(config: &AppConfig) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(60))
            .build()?;

        Ok(Self {
            client,
            base_url: config.bindings_url.trim_end_matches('/').to_string(),
            internal_secret: config.internal_secret.clone(),
        })
    }

    fn object_url(&self, key: &str) -> String {
        let encoded = key
            .trim_start_matches('/')
            .split('/')
            .map(encode_path_segment)
            .collect::<Vec<_>>()
            .join("/");
        format!("{}/r2/{}", self.base_url, encoded)
    }
}

#[async_trait]
impl BlobStorage for WorkerR2BlobStorage {
    async fn put(&self, key: &str, data: Bytes, content_type: Option<&str>) -> AppResult<()> {
        let url = self.object_url(key);
        let mut req = self
            .client
            .put(&url)
            .header(INTERNAL_SECRET_HEADER, &self.internal_secret)
            .body(data);
        if let Some(ct) = content_type.filter(|s| !s.trim().is_empty()) {
            req = req.header(reqwest::header::CONTENT_TYPE, ct);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("R2 put failed for '{key}': {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "R2 put failed for '{key}' with HTTP {status}: {body}"
            )));
        }

        Ok(())
    }

    async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>> {
        let url = self.object_url(key);
        let resp = self
            .client
            .get(&url)
            .header(INTERNAL_SECRET_HEADER, &self.internal_secret)
            .send()
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("R2 get failed for '{key}': {e}")))?;

        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "R2 get failed for '{key}' with HTTP {status}: {body}"
            )));
        }

        let bytes = resp.bytes().await.map_err(|e| {
            AppError::Internal(anyhow::anyhow!("Failed reading R2 body for '{key}': {e}"))
        })?;
        Ok(Some(bytes.to_vec()))
    }

    async fn delete(&self, key: &str) -> AppResult<()> {
        let url = self.object_url(key);
        let resp = self
            .client
            .delete(&url)
            .header(INTERNAL_SECRET_HEADER, &self.internal_secret)
            .send()
            .await
            .map_err(|e| {
                AppError::Internal(anyhow::anyhow!("R2 delete failed for '{key}': {e}"))
            })?;

        if !resp.status().is_success() && resp.status() != StatusCode::NOT_FOUND {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Internal(anyhow::anyhow!(
                "R2 delete failed for '{key}' with HTTP {status}: {body}"
            )));
        }

        Ok(())
    }
}

/// Zero-disk in-memory blob storage used in standalone local development and tests.
#[derive(Clone, Default)]
pub struct MemoryBlobStorage {
    objects: Arc<RwLock<HashMap<String, Vec<u8>>>>,
}

impl MemoryBlobStorage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn contains(&self, key: &str) -> bool {
        self.objects.read().contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.objects.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.read().is_empty()
    }
}

#[async_trait]
impl BlobStorage for MemoryBlobStorage {
    async fn put(&self, key: &str, data: Bytes, _content_type: Option<&str>) -> AppResult<()> {
        self.objects.write().insert(key.to_string(), data.to_vec());
        Ok(())
    }

    async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>> {
        Ok(self.objects.read().get(key).cloned())
    }

    async fn delete(&self, key: &str) -> AppResult<()> {
        self.objects.write().remove(key);
        Ok(())
    }
}

fn encode_path_segment(seg: &str) -> String {
    url::form_urlencoded::byte_serialize(seg.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn memory_blob_storage_roundtrip() {
        let store = MemoryBlobStorage::new();
        let key = "uploads/nb/src/file.bin";
        store
            .put(key, Bytes::from_static(b"hello r2"), Some("text/plain"))
            .await
            .unwrap();
        assert!(store.contains(key));
        assert_eq!(store.get(key).await.unwrap().as_deref(), Some(&b"hello r2"[..]));
        store.delete(key).await.unwrap();
        assert!(!store.contains(key));
        assert_eq!(store.get(key).await.unwrap(), None);
    }
}
