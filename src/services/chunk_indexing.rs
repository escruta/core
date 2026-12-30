use crate::db::{rid, Db};
use crate::error::AppResult;
use crate::models::DbSourceChunk;
use crate::services::embedding::EmbeddingProvider;
use regex::Regex;
use std::sync::LazyLock;
use surrealdb::types::{RecordId, SurrealValue};
use uuid::Uuid;

const CHUNK_SIZE: usize = 2000;
const CHUNK_OVERLAP: usize = 200;
const MAX_CHUNKS: usize = 10_000;
const BATCH_SIZE: usize = 100;
const MAX_EMBED_INPUT_CHARS: usize = 6_000;

static PARAGRAPH_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\s*\n").unwrap());

#[derive(Debug, SurrealValue)]
struct DbChunkForEmbedding {
    id: RecordId,
    title: String,
    content: String,
}

#[derive(Clone)]
pub struct ChunkIndexingService {
    db: Db,
}

impl ChunkIndexingService {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    pub async fn index_source(
        &self,
        notebook_id: Uuid,
        source_id: Uuid,
        title: Option<&str>,
        link: Option<&str>,
        content: &str,
    ) -> AppResult<()> {
        let source_rid = rid("sources", source_id);
        let notebook_rid = rid("notebooks", notebook_id);

        if content.trim().is_empty() {
            self.db
                .query("DELETE FROM source_chunks WHERE source = $source RETURN NONE")
                .bind(("source", source_rid))
                .await?
                .check()?;
            return Ok(());
        }

        let parts = split_content(content);
        let safe_title = title.unwrap_or("Untitled").to_string();
        let link_owned = link.map(ToString::to_string);

        self.db
            .query("DELETE FROM source_chunks WHERE source = $source RETURN NONE")
            .bind(("source", source_rid.clone()))
            .await?
            .check()?;

        // Insert in bounded per-batch queries so large documents (e.g. 700+ page textbooks
        // with BM25 fulltext indexing) never exceed SurrealDB's single-transaction timeout
        // or HTTP RPC payload limits.
        for (batch_idx, batch) in parts.chunks(BATCH_SIZE).enumerate() {
            let base_index = batch_idx * BATCH_SIZE;
            let docs: Vec<DbSourceChunk> = batch
                .iter()
                .enumerate()
                .map(|(offset, text)| DbSourceChunk {
                    id: rid("source_chunks", Uuid::now_v7()),
                    source: source_rid.clone(),
                    notebook: notebook_rid.clone(),
                    chunk_index: (base_index + offset) as i32,
                    title: safe_title.clone(),
                    link: link_owned.clone(),
                    content: text.clone(),
                })
                .collect();

            self.db
                .query("INSERT INTO source_chunks $docs RETURN NONE")
                .bind(("docs", docs))
                .await?
                .check()?;
        }

        Ok(())
    }

    /// Generates and persists vector embeddings for all chunks of `source_id` that do not
    /// yet have an embedding produced by the active `embedding.model_name()`.
    /// Safe to retry idempotently across queue redeliveries.
    pub async fn embed_source_chunks(
        &self,
        source_id: Uuid,
        embedding: &dyn EmbeddingProvider,
        batch_size: usize,
    ) -> AppResult<usize> {
        if !embedding.is_enabled() {
            return Ok(0);
        }

        let model = embedding.model_name().to_string();
        let mut res = self
            .db
            .query(
                r#"
                SELECT id, title, content
                FROM source_chunks
                WHERE source = $source
                  AND (embedding IS NONE OR embedding_model != $model)
                ORDER BY chunk_index ASC
                "#,
            )
            .bind(("source", rid("sources", source_id)))
            .bind(("model", model.clone()))
            .await?
            .check()?;

        let pending: Vec<DbChunkForEmbedding> = res.take(0)?;
        if pending.is_empty() {
            return Ok(0);
        }

        let effective_batch = batch_size.clamp(1, 256);
        let mut embedded_count = 0usize;

        for batch in pending.chunks(effective_batch) {
            let inputs: Vec<String> = batch
                .iter()
                .map(|c| format_chunk_for_embedding(&c.title, &c.content))
                .collect();

            let vectors = embedding.embed_batch(&inputs).await?;

            let mut sql = String::from("BEGIN TRANSACTION;\n");
            for idx in 0..batch.len() {
                sql.push_str(&format!(
                    "UPDATE $id_{idx} SET embedding = $emb_{idx}, embedding_model = $model RETURN NONE;\n"
                ));
            }
            sql.push_str("COMMIT TRANSACTION;");

            let mut attempt = 0usize;
            let delays_ms = [50u64, 150, 300, 600];
            loop {
                let mut query = self.db.query(&sql).bind(("model", model.clone()));
                for (idx, (chunk, vector)) in batch.iter().zip(vectors.iter()).enumerate() {
                    query = query
                        .bind((format!("id_{idx}"), chunk.id.clone()))
                        .bind((format!("emb_{idx}"), vector.clone()));
                }
                match query.await.and_then(|r| r.check()) {
                    Ok(_) => break,
                    Err(err) if attempt < delays_ms.len() && is_retryable_tx_error(&err) => {
                        crate::runtime::sleep(std::time::Duration::from_millis(delays_ms[attempt]))
                            .await;
                        attempt += 1;
                    }
                    Err(err) => return Err(err.into()),
                }
            }
            embedded_count += batch.len();
        }

        Ok(embedded_count)
    }
}

fn is_retryable_tx_error(err: &surrealdb::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("failed transaction")
        || msg.contains("cancelled transaction")
        || msg.contains("conflict")
        || msg.contains("can be retried")
}

fn format_chunk_for_embedding(title: &str, content: &str) -> String {
    let trimmed_title = title.trim();
    let trimmed_content = content.trim();
    let combined = if !trimmed_title.is_empty() && !trimmed_title.eq_ignore_ascii_case("untitled") {
        format!("{trimmed_title}\n\n{trimmed_content}")
    } else {
        trimmed_content.to_string()
    };

    if combined.chars().count() > MAX_EMBED_INPUT_CHARS {
        combined.chars().take(MAX_EMBED_INPUT_CHARS).collect()
    } else {
        combined
    }
}

pub fn split_content(content: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_chars: usize = 0;

    for paragraph in PARAGRAPH_SPLIT.split(content) {
        let trimmed = paragraph.trim();
        if trimmed.is_empty() {
            continue;
        }
        let trimmed_chars = trimmed.chars().count();

        if current_chars + trimmed_chars + 2 > CHUNK_SIZE && !current.is_empty() {
            chunks.push(current.clone());
            if chunks.len() >= MAX_CHUNKS {
                return chunks;
            }
            let overlap = if current_chars > CHUNK_OVERLAP {
                tail_chars(&current, CHUNK_OVERLAP)
            } else {
                current.clone()
            };
            current = format!("{overlap}\n\n");
            current_chars = current.chars().count();
        }

        if trimmed_chars > CHUNK_SIZE {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
                current_chars = 0;
                if chunks.len() >= MAX_CHUNKS {
                    return chunks;
                }
            }
            let chars: Vec<char> = trimmed.chars().collect();
            let step = CHUNK_SIZE - CHUNK_OVERLAP;
            let mut start = 0;
            while start < chars.len() {
                let end = (start + CHUNK_SIZE).min(chars.len());
                chunks.push(chars[start..end].iter().collect());
                if chunks.len() >= MAX_CHUNKS {
                    return chunks;
                }
                start += step;
            }
        } else {
            if !current.is_empty() {
                current.push_str("\n\n");
                current_chars += 2;
            }
            current.push_str(trimmed);
            current_chars += trimmed_chars;
        }
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    chunks
}

fn tail_chars(s: &str, count: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= count {
        return s.to_string();
    }
    chars[chars.len() - count..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_long_text_safely_with_unicode() {
        let para = "áéíóú ".repeat(500);
        let chunks = split_content(&para);
        assert!(chunks.len() >= 2);
        for c in &chunks {
            assert!(c.chars().count() <= CHUNK_SIZE);
        }
    }
}
