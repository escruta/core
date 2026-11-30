pub mod agent_tools;
pub mod agent_trace;
pub mod ai;
pub mod auth_code;
pub mod chat_message;
pub mod chunk_indexing;
pub mod email;
pub mod example_questions;
pub mod extractor;
pub mod learning_memory;
pub mod math_eval;
pub mod notebook_context;
pub mod rate_limit;
pub mod retrieval;
pub mod source_jobs;
pub mod sse_notifications;
pub mod think_parser;
pub mod token;
pub mod tools_generation;

use sqlx::MySqlPool;
use uuid::Uuid;

/// Updates `notebooks.last_activity_at` if it is NULL or older than 2 minutes,
/// matching `NotebookRepository.touchLastActivity`.
pub async fn touch_notebook_last_activity(
    pool: &MySqlPool,
    notebook_id: Uuid,
) -> Result<u64, sqlx::Error> {
    let res = sqlx::query(
        r#"
        UPDATE notebooks SET last_activity_at = CURRENT_TIMESTAMP
        WHERE id = ?
          AND (last_activity_at IS NULL
               OR last_activity_at < CURRENT_TIMESTAMP - INTERVAL 2 MINUTE)
        "#,
    )
    .bind(notebook_id)
    .execute(pool)
    .await?;
    Ok(res.rows_affected())
}

/// Checks whether the user owns the specified notebook.
pub async fn is_user_notebook_owner(
    pool: &MySqlPool,
    notebook_id: Uuid,
    user_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let count: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM notebooks WHERE id = ? AND user_id = ?")
            .bind(notebook_id)
            .bind(user_id)
            .fetch_one(pool)
            .await?;
    Ok(count.0 > 0)
}
