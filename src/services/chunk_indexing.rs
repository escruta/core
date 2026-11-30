use crate::error::AppResult;
use regex::Regex;
use sqlx::{MySql, MySqlPool, QueryBuilder};
use std::sync::LazyLock;
use uuid::Uuid;

const CHUNK_SIZE: usize = 2000;
const CHUNK_OVERLAP: usize = 200;
const MAX_CHUNKS: usize = 10_000;
const BATCH_SIZE: usize = 500;

static PARAGRAPH_SPLIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n\s*\n").unwrap());

#[derive(Clone)]
pub struct ChunkIndexingService {
    pool: MySqlPool,
}

impl ChunkIndexingService {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }

    pub async fn index_source(
        &self,
        notebook_id: Uuid,
        source_id: Uuid,
        title: Option<&str>,
        link: Option<&str>,
        content: &str,
    ) -> AppResult<()> {
        let mut tx = self.pool.begin().await?;

        sqlx::query("DELETE FROM source_chunks WHERE source_id = ?")
            .bind(source_id)
            .execute(&mut *tx)
            .await?;

        if content.trim().is_empty() {
            tx.commit().await?;
            return Ok(());
        }

        let parts = split_content(content);
        let safe_title = title.unwrap_or("Untitled");

        for (batch_idx, batch) in parts.chunks(BATCH_SIZE).enumerate() {
            let base_index = batch_idx * BATCH_SIZE;
            let mut qb: QueryBuilder<MySql> = QueryBuilder::new(
                "INSERT INTO source_chunks (id, source_id, notebook_id, chunk_index, title, link, content) ",
            );
            qb.push_values(batch.iter().enumerate(), |mut b, (offset, text)| {
                let chunk_id = Uuid::now_v7();
                b.push_bind(chunk_id)
                    .push_bind(source_id)
                    .push_bind(notebook_id)
                    .push_bind((base_index + offset) as i32)
                    .push_bind(safe_title)
                    .push_bind(link)
                    .push_bind(text.as_str());
            });
            qb.build().execute(&mut *tx).await?;
        }

        tx.commit().await?;
        Ok(())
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
