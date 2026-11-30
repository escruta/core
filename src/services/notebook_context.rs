use crate::models::SourceChunkRow;
use crate::services::retrieval::{RetrievalService, RetrievedDocument};
use moka::future::Cache;
use sqlx::MySqlPool;
use std::time::Duration;
use uuid::Uuid;

pub const DEFAULT_QUERY: &str = "core concepts key ideas summary main topic definitions overview";
const MAX_CONTEXT_CHARS: usize = 60_000;

#[derive(Clone)]
pub struct NotebookContextService {
    pool: MySqlPool,
    retrieval: RetrievalService,
    docs_cache: Cache<String, Vec<RetrievedDocument>>,
    text_cache: Cache<String, String>,
    example_questions_cache: Cache<String, Vec<String>>,
}

impl NotebookContextService {
    pub fn new(pool: MySqlPool, retrieval: RetrievalService) -> Self {
        let docs_cache = Cache::builder()
            .max_capacity(2_000)
            .time_to_live(Duration::from_secs(10 * 60))
            .build();
        let text_cache = Cache::builder()
            .max_capacity(2_000)
            .time_to_live(Duration::from_secs(10 * 60))
            .build();
        let example_questions_cache = Cache::builder()
            .max_capacity(5_000)
            .time_to_live(Duration::from_secs(6 * 3600))
            .build();

        Self {
            pool,
            retrieval,
            docs_cache,
            text_cache,
            example_questions_cache,
        }
    }

    pub async fn get_documents(&self, notebook_id: Uuid, limit: usize) -> Vec<RetrievedDocument> {
        let key = format!("{notebook_id}:{limit}");
        if let Some(cached) = self.docs_cache.get(&key).await {
            return cached;
        }

        let has_sources: (i64,) =
            sqlx::query_as("SELECT COUNT(*) FROM sources WHERE notebook_id = ? LIMIT 1")
                .bind(notebook_id)
                .fetch_one(&self.pool)
                .await
                .unwrap_or((0,));

        if has_sources.0 == 0 {
            let empty = Vec::new();
            self.docs_cache.insert(key, empty.clone()).await;
            return empty;
        }

        let mut docs = self
            .retrieval
            .get_documents_for_notebook(notebook_id, DEFAULT_QUERY, limit)
            .await;

        if docs.is_empty() {
            let ordered: Vec<SourceChunkRow> = sqlx::query_as(
                r#"
                SELECT id, source_id, notebook_id, chunk_index, title, link, content
                FROM source_chunks
                WHERE notebook_id = ?
                ORDER BY chunk_index ASC
                LIMIT ?
                "#,
            )
            .bind(notebook_id)
            .bind(limit as i64)
            .fetch_all(&self.pool)
            .await
            .unwrap_or_default();
            docs = ordered.into_iter().map(RetrievedDocument::from).collect();
        }

        self.docs_cache.insert(key, docs.clone()).await;
        docs
    }

    pub async fn get_context(&self, notebook_id: Uuid, limit: usize) -> String {
        let key = format!("{notebook_id}:text:{limit}");
        if let Some(cached) = self.text_cache.get(&key).await {
            return cached;
        }

        let docs = self.get_documents(notebook_id, limit).await;
        let joined: String = docs
            .into_iter()
            .map(|d| d.text)
            .filter(|t| !t.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        let context = if joined.chars().count() > MAX_CONTEXT_CHARS {
            joined.chars().take(MAX_CONTEXT_CHARS).collect()
        } else {
            joined
        };

        self.text_cache.insert(key, context.clone()).await;
        context
    }

    pub async fn get_cached_example_questions(&self, notebook_id: Uuid) -> Option<Vec<String>> {
        self.example_questions_cache
            .get(&notebook_id.to_string())
            .await
    }

    pub async fn put_cached_example_questions(&self, notebook_id: Uuid, questions: Vec<String>) {
        self.example_questions_cache
            .insert(notebook_id.to_string(), questions)
            .await;
    }

    pub fn evict(&self) {
        self.docs_cache.invalidate_all();
        self.text_cache.invalidate_all();
        self.example_questions_cache.invalidate_all();
    }
}
