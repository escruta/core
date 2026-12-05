use crate::db::{rid, Db};
use crate::models::{DbSourceChunk, SourceChunkRow};
use crate::services::embedding::EmbeddingProvider;
use std::collections::HashSet;
use std::sync::Arc;
use surrealdb::types::RecordId;
use uuid::Uuid;

const FALLBACK_SCAN_SIZE: i64 = 200;
const HYBRID_RRF_K: i64 = 60;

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
    db: Db,
    embedding: Arc<dyn EmbeddingProvider>,
}

impl RetrievalService {
    pub fn new(db: Db, embedding: Arc<dyn EmbeddingProvider>) -> Self {
        Self { db, embedding }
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

        if self.embedding.is_enabled() {
            match self.embedding.embed_one(query).await {
                Ok(qvec) => {
                    match self
                        .hybrid_search(notebook_id, selected_source_ids, query, &qvec, limit)
                        .await
                    {
                        Ok(chunks) if !chunks.is_empty() => {
                            return chunks.into_iter().map(RetrievedDocument::from).collect();
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!(
                                "SurrealDB hybrid search failed, falling back to BM25: {}",
                                e
                            );
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("Query embedding failed, falling back to BM25: {}", e);
                }
            }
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

    async fn hybrid_search(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        query_vector: &[f32],
        limit: usize,
    ) -> Result<Vec<SourceChunkRow>, surrealdb::Error> {
        let limit_i64 = limit as i64;
        let candidate_limit = ((limit * 4).clamp(20, 100)) as i64;
        let notebook_rid = rid("notebooks", notebook_id);
        let qvec = query_vector.to_vec();
        let qdim = qvec.len() as i64;

        let mut res = if let Some(ids) = selected_source_ids.filter(|s| !s.is_empty()) {
            let source_rids: Vec<RecordId> = ids.iter().map(|id| rid("sources", *id)).collect();
            self.db
                .query(
                    r#"
                    LET $vs = (
                        SELECT id, vector::distance::cosine(embedding, $qvec) AS _dist
                        FROM source_chunks
                        WHERE notebook = $notebook
                          AND source IN $sources
                          AND embedding IS NOT NONE
                          AND array::len(embedding) = $qdim
                        ORDER BY _dist ASC
                        LIMIT $candidate_limit
                    );
                    LET $ft = (
                        SELECT id, search::score(1) AS _score
                        FROM source_chunks
                        WHERE notebook = $notebook
                          AND source IN $sources
                          AND content @1,OR@ $q
                        ORDER BY _score DESC
                        LIMIT $candidate_limit
                    );
                    LET $fused = search::rrf([$vs, $ft], $limit, $rrf_k);
                    SELECT
                        id.id AS id,
                        id.source AS source,
                        id.notebook AS notebook,
                        id.chunk_index AS chunk_index,
                        id.title AS title,
                        id.link AS link,
                        id.content AS content
                    FROM $fused;
                    "#,
                )
                .bind(("notebook", notebook_rid))
                .bind(("sources", source_rids))
                .bind(("q", query.to_string()))
                .bind(("qvec", qvec))
                .bind(("qdim", qdim))
                .bind(("candidate_limit", candidate_limit))
                .bind(("limit", limit_i64))
                .bind(("rrf_k", HYBRID_RRF_K))
                .await?
                .check()?
        } else {
            self.db
                .query(
                    r#"
                    LET $vs = (
                        SELECT id, vector::distance::cosine(embedding, $qvec) AS _dist
                        FROM source_chunks
                        WHERE notebook = $notebook
                          AND embedding IS NOT NONE
                          AND array::len(embedding) = $qdim
                        ORDER BY _dist ASC
                        LIMIT $candidate_limit
                    );
                    LET $ft = (
                        SELECT id, search::score(1) AS _score
                        FROM source_chunks
                        WHERE notebook = $notebook
                          AND content @1,OR@ $q
                        ORDER BY _score DESC
                        LIMIT $candidate_limit
                    );
                    LET $fused = search::rrf([$vs, $ft], $limit, $rrf_k);
                    SELECT
                        id.id AS id,
                        id.source AS source,
                        id.notebook AS notebook,
                        id.chunk_index AS chunk_index,
                        id.title AS title,
                        id.link AS link,
                        id.content AS content
                    FROM $fused;
                    "#,
                )
                .bind(("notebook", notebook_rid))
                .bind(("q", query.to_string()))
                .bind(("qvec", qvec))
                .bind(("qdim", qdim))
                .bind(("candidate_limit", candidate_limit))
                .bind(("limit", limit_i64))
                .bind(("rrf_k", HYBRID_RRF_K))
                .await?
                .check()?
        };

        let db_rows: Vec<DbSourceChunk> = res.take(3)?;
        Ok(db_rows
            .into_iter()
            .filter_map(|r| SourceChunkRow::try_from(r).ok())
            .collect())
    }

    async fn fulltext_search(
        &self,
        notebook_id: Uuid,
        selected_source_ids: Option<&[Uuid]>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<SourceChunkRow>, surrealdb::Error> {
        let limit_i64 = limit as i64;
        let notebook_rid = rid("notebooks", notebook_id);

        let mut res = if let Some(ids) = selected_source_ids.filter(|s| !s.is_empty()) {
            let source_rids: Vec<RecordId> = ids.iter().map(|id| rid("sources", *id)).collect();
            self.db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content,
                           search::score(1) AS _score
                    FROM source_chunks
                    WHERE notebook = $notebook
                      AND source IN $sources
                      AND content @1,OR@ $q
                    ORDER BY _score DESC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", notebook_rid))
                .bind(("sources", source_rids))
                .bind(("q", query.to_string()))
                .bind(("limit", limit_i64))
                .await?
                .check()?
        } else {
            self.db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content,
                           search::score(1) AS _score
                    FROM source_chunks
                    WHERE notebook = $notebook
                      AND content @1,OR@ $q
                    ORDER BY _score DESC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", notebook_rid))
                .bind(("q", query.to_string()))
                .bind(("limit", limit_i64))
                .await?
                .check()?
        };

        let db_rows: Vec<DbSourceChunk> = res.take(0)?;
        Ok(db_rows
            .into_iter()
            .filter_map(|r| SourceChunkRow::try_from(r).ok())
            .collect())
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

        let candidates: Vec<SourceChunkRow> = match self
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
            .bind(("limit", FALLBACK_SCAN_SIZE))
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
