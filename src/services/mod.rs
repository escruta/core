pub mod agent_tools;
pub mod agent_trace;
pub mod ai;
pub mod auth_code;
pub mod chat_message;
pub mod chunk_indexing;
pub mod email;
pub mod embedding;
pub mod example_questions;
pub mod extractor;
pub mod graph_rag;
pub mod learning_memory;
pub mod math_eval;
pub mod notebook_context;
pub mod queue;
pub mod rate_limit;
pub mod realtime;
pub mod retrieval;
mod service_http;
pub mod source_jobs;
pub mod think_parser;
pub mod token;
pub mod tools_generation;
pub mod web_search;

use crate::db::{Db, rid};
use surrealdb::types::RecordId;
use uuid::Uuid;

pub const INTERNAL_SECRET_HEADER: &str = "x-escruta-internal-secret";

/// Updates `notebooks.last_activity_at` if it is NONE or older than 2 minutes.
pub async fn touch_notebook_last_activity(
    db: &Db,
    notebook_id: Uuid,
) -> Result<u64, surrealdb::Error> {
    let mut res = db
        .query(
            r#"
            UPDATE $id SET last_activity_at = time::now()
            WHERE last_activity_at IS NONE OR last_activity_at < time::now() - 2m
            RETURN VALUE id
            "#,
        )
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let updated: Vec<RecordId> = res.take(0)?;
    Ok(updated.len() as u64)
}

/// Checks whether the user owns the specified notebook.
pub async fn is_user_notebook_owner(
    db: &Db,
    notebook_id: Uuid,
    user_id: Uuid,
) -> Result<bool, surrealdb::Error> {
    let mut res = db
        .query("SELECT VALUE id FROM ONLY $id WHERE user = $user")
        .bind(("id", rid("notebooks", notebook_id)))
        .bind(("user", rid("users", user_id)))
        .await?
        .check()?;
    let found: Option<RecordId> = res.take(0)?;
    Ok(found.is_some())
}
