use crate::models::SourceChunkRow;
use sqlx::{MySql, MySqlPool, QueryBuilder};
use std::collections::HashSet;
use uuid::Uuid;

const FALLBACK_SCAN_SIZE: i64 = 200;

#[derive(Debug, Clone)]
pub struct RetrievedDocument {
    pub id: String,
    pub source_id: String,
    pub notebook_id: String,
    pub title: String,
    pub link: String,
    pub chunk_index: i32,
    pub text: String,
}

impl From<SourceChunkRow> for RetrievedDocument {
    fn from(chunk: SourceChunkRow) -> Self {
        let title = if chunk.title.trim().is_empty() {
            "Untitled".to_string()
        } else {
            chunk.title
        };
        Self {
            id: chunk.id.to_string(),
            source_id: chunk.source_id.to_string(),
            notebook_id: chunk.notebook_id.to_string(),
            title,
            link: chunk.link.unwrap_or_default(),
            chunk_index: chunk.chunk_index,
            text: chunk.content,
        }
    }
}

#[derive(Clone)]
pub struct RetrievalService {
    pool: MySqlPool,
}

impl RetrievalService {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }

    pub async fn search(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        limit: usize,
    ) -> Vec<RetrievedDocument> {
        if query.trim().is_empty() || limit == 0 {
            return Vec::new();
        }

        let mut chunks = match self
            .fulltext_search(notebook_id, selected_source_ids, query, limit)
            .await
        {
            Ok(c) => c,
            Err(e) => {
                tracing::debug!("FULLTEXT search fell back to token scan: {}", e);
                Vec::new()
            }
        };

        if chunks.is_empty() {
            chunks = self
                .fallback_search(notebook_id, selected_source_ids, query, limit)
                .await;
        }

        chunks.into_iter().map(RetrievedDocument::from).collect()
    }

    pub async fn get_documents_for_notebook(
        &self,
        notebook_id: Uuid,
        query: &str,
        limit: usize,
    ) -> Vec<RetrievedDocument> {
        let results = self.search(notebook_id, None, query, limit).await;
        let substantive: Vec<RetrievedDocument> = results
            .iter()
            .filter(|doc| doc.text.chars().count() > 100)
            .cloned()
            .collect();
        if substantive.is_empty() {
            results
        } else {
            substantive
        }
    }

    async fn fulltext_search(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SourceChunkRow>, sqlx::Error> {
        let limit_i64 = limit as i64;
        if let Some(ids) = selected_source_ids.filter(|s| !s.is_empty()) {
            let mut qb: QueryBuilder<MySql> = QueryBuilder::new(
                "SELECT id, source_id, notebook_id, chunk_index, title, link, content FROM source_chunks WHERE notebook_id = ",
            );
            qb.push_bind(notebook_id);
            qb.push(" AND source_id IN (");
            let mut sep = qb.separated(", ");
            for id in ids {
                sep.push_bind(*id);
            }
            qb.push(") AND MATCH(content) AGAINST (");
            qb.push_bind(query);
            qb.push(" IN NATURAL LANGUAGE MODE) ORDER BY MATCH(content) AGAINST (");
            qb.push_bind(query);
            qb.push(" IN NATURAL LANGUAGE MODE) DESC LIMIT ");
            qb.push_bind(limit_i64);
            qb.build_query_as::<SourceChunkRow>()
                .fetch_all(&self.pool)
                .await
        } else {
            sqlx::query_as::<_, SourceChunkRow>(
                r#"
                SELECT id, source_id, notebook_id, chunk_index, title, link, content
                FROM source_chunks
                WHERE notebook_id = ?
                  AND MATCH(content) AGAINST (? IN NATURAL LANGUAGE MODE)
                ORDER BY MATCH(content) AGAINST (? IN NATURAL LANGUAGE MODE) DESC
                LIMIT ?
                "#,
            )
            .bind(notebook_id)
            .bind(query)
            .bind(query)
            .bind(limit_i64)
            .fetch_all(&self.pool)
            .await
        }
    }

    async fn fallback_search(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        limit: usize,
    ) -> Vec<SourceChunkRow> {
        let tokens = extract_tokens(query);
        if tokens.is_empty() {
            return Vec::new();
        }

        let candidates: Vec<SourceChunkRow> = sqlx::query_as(
            r#"
            SELECT id, source_id, notebook_id, chunk_index, title, link, content
            FROM source_chunks
            WHERE notebook_id = ?
            ORDER BY chunk_index ASC
            LIMIT ?
            "#,
        )
        .bind(notebook_id)
        .bind(FALLBACK_SCAN_SIZE)
        .fetch_all(&self.pool)
        .await
        .unwrap_or_default();

        let selected: HashSet<Uuid> = selected_source_ids
            .map(|ids| ids.iter().copied().collect())
            .unwrap_or_default();

        let mut scored: Vec<(SourceChunkRow, usize)> = candidates
            .into_iter()
            .filter(|chunk| selected.is_empty() || selected.contains(&chunk.source_id))
            .filter_map(|chunk| {
                let lower = chunk.content.to_lowercase();
                let hits = tokens.iter().filter(|t| lower.contains(t.as_str())).count();
                (hits > 0).then_some((chunk, hits))
            })
            .collect();

        scored.sort_by_key(|a| std::cmp::Reverse(a.1));
        scored
            .into_iter()
            .take(limit)
            .map(|(chunk, _)| chunk)
            .collect()
    }
}

fn extract_tokens(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for raw in query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
    {
        if raw.chars().count() >= 3 && seen.insert(raw.to_string()) {
            tokens.push(raw.to_string());
            if tokens.len() >= 8 {
                break;
            }
        }
    }
    tokens
}
