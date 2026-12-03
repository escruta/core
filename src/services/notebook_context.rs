use crate::db::{rid, take_count, Db};
use crate::models::{DbSourceChunk, SourceChunkRow};
use crate::services::retrieval::{RetrievalService, RetrievedDocument};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use surrealdb::types::SurrealValue;
use uuid::Uuid;

pub const DEFAULT_QUERY: &str = "core concepts key ideas summary main topic definitions overview";
const MAX_CONTEXT_CHARS: usize = 60_000;
const EXAMPLE_QUESTIONS_TTL_HOURS: i64 = 6;

#[derive(Debug, SurrealValue)]
struct DbExampleQuestionsCache {
    example_questions: Option<String>,
    example_questions_updated_at: Option<DateTime<Utc>>,
}

/// Stateless notebook context and SurrealDB-backed example-questions cache.
/// Eliminates in-memory caches so every serverless container instance serves
/// consistent context across scale-to-zero boundaries.
#[derive(Clone)]
pub struct NotebookContextService {
    db: Db,
    retrieval: RetrievalService,
}

impl NotebookContextService {
    pub fn new(db: Db, retrieval: RetrievalService) -> Self {
        Self { db, retrieval }
    }

    pub async fn get_documents(&self, notebook_id: Uuid, limit: usize) -> Vec<RetrievedDocument> {
        let has_sources = match self
            .db
            .query("SELECT count() FROM sources WHERE notebook = $notebook GROUP ALL")
            .bind(("notebook", rid("notebooks", notebook_id)))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => take_count(&mut res, 0).unwrap_or(0),
            Err(_) => 0,
        };

        if has_sources == 0 {
            return Vec::new();
        }

        let mut docs = self
            .retrieval
            .get_documents_for_notebook(notebook_id, DEFAULT_QUERY, limit)
            .await;

        if docs.is_empty() {
            let ordered: Vec<SourceChunkRow> = match self
                .db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content
                    FROM source_chunks
                    WHERE notebook = $notebook
                    ORDER BY chunk_index ASC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", notebook_id)))
                .bind(("limit", limit as i64))
                .await
                .and_then(|r| r.check())
            {
                Ok(mut res) => res
                    .take::<Vec<DbSourceChunk>>(0)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|r| SourceChunkRow::try_from(r).ok())
                    .collect(),
                Err(_) => Vec::new(),
            };
            docs = ordered.into_iter().map(RetrievedDocument::from).collect();
        }

        docs
    }

    pub async fn get_context(&self, notebook_id: Uuid, limit: usize) -> String {
        let docs = self.get_documents(notebook_id, limit).await;
        let joined: String = docs
            .into_iter()
            .map(|d| d.text)
            .filter(|t| !t.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        if joined.chars().count() > MAX_CONTEXT_CHARS {
            joined.chars().take(MAX_CONTEXT_CHARS).collect()
        } else {
            joined
        }
    }

    pub async fn get_cached_example_questions(&self, notebook_id: Uuid) -> Option<Vec<String>> {
        let res = self
            .db
            .query(
                "SELECT example_questions, example_questions_updated_at FROM ONLY $id",
            )
            .bind(("id", rid("notebooks", notebook_id)))
            .await
            .ok()?
            .check()
            .ok()?;

        let mut res = res;
        let row: Option<DbExampleQuestionsCache> = res.take(0).ok()?;
        let row = row?;
        let updated_at = row.example_questions_updated_at?;
        if Utc::now() - updated_at > ChronoDuration::hours(EXAMPLE_QUESTIONS_TTL_HOURS) {
            return None;
        }
        let raw = row.example_questions?;
        serde_json::from_str::<Vec<String>>(&raw).ok()
    }

    pub async fn put_cached_example_questions(&self, notebook_id: Uuid, questions: Vec<String>) {
        let Ok(serialized) = serde_json::to_string(&questions) else {
            return;
        };
        let _ = self
            .db
            .query(
                r#"
                UPDATE $id
                SET example_questions = $questions,
                    example_questions_updated_at = $now
                RETURN NONE
                "#,
            )
            .bind(("id", rid("notebooks", notebook_id)))
            .bind(("questions", serialized))
            .bind(("now", Utc::now()))
            .await;
    }

    pub async fn evict(&self, notebook_id: Uuid) {
        let _ = self
            .db
            .query(
                r#"
                UPDATE $id
                SET example_questions = NONE,
                    example_questions_updated_at = NONE
                RETURN NONE
                "#,
            )
            .bind(("id", rid("notebooks", notebook_id)))
            .await;
    }
}
