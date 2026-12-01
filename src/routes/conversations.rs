use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser};
use crate::db::{rid, rid_str, take_count, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    ChatMode, ConversationMessagesResponse, ConversationResponse, ConversationRow,
    ConversationStatus, ConversationUpdateDTO, ConversationsPageResponse, DbConversation,
    MessageResponse,
};
use crate::services::chat_message::{
    deserialize_cited_sources, deserialize_selected_source_ids, deserialize_thinking_steps,
};
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/notebooks/{notebookId}/conversations", get(get_conversations))
        .route(
            "/notebooks/{notebookId}/conversations/{conversationId}",
            get(get_conversation_messages)
                .patch(rename_conversation)
                .delete(delete_conversation),
        )
        .route(
            "/notebooks/{notebookId}/conversations/{conversationId}/seen",
            patch(mark_conversation_seen),
        )
        .route(
            "/notebooks/{notebookId}/conversations/{conversationId}/messages/{messageId}/select",
            patch(select_message_version),
        )
}

#[derive(Debug, Deserialize)]
struct ConversationsQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    search: Option<String>,
    sort: Option<String>,
}

async fn get_conversations(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    Query(params): Query<ConversationsQuery>,
) -> AppResult<Json<ConversationsPageResponse>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let bounded_limit = params.limit.unwrap_or(20).clamp(1, 100);
    let bounded_offset = params.offset.unwrap_or(0).max(0);
    let sort = params.sort.as_deref().unwrap_or("Newest");
    let term = params
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let order_clause = match sort {
        "Oldest" => "updated_at ASC",
        "Alphabetical" => "title ASC",
        "Reverse Alphabetical" => "title DESC",
        _ => "updated_at DESC",
    };

    let nb_rid = rid("notebooks", notebook_id);

    let (total, db_rows): (i64, Vec<DbConversation>) = if let Some(t) = term {
        let lower_term = t.to_lowercase();
        let sql = format!(
            r#"
            SELECT count() FROM conversations
            WHERE notebook = $notebook AND string::contains(string::lowercase(title), $lower_term)
            GROUP ALL;
            SELECT * FROM conversations
            WHERE notebook = $notebook AND string::contains(string::lowercase(title), $lower_term)
            ORDER BY {order_clause}
            LIMIT $limit START $offset;
            "#
        );
        let mut res = state
            .db
            .query(sql)
            .bind(("notebook", nb_rid))
            .bind(("lower_term", lower_term))
            .bind(("limit", bounded_limit))
            .bind(("offset", bounded_offset))
            .await?
            .check()?;
        let total = take_count(&mut res, 0)?;
        let rows: Vec<DbConversation> = res.take(1)?;
        (total, rows)
    } else {
        let sql = format!(
            r#"
            SELECT count() FROM conversations WHERE notebook = $notebook GROUP ALL;
            SELECT * FROM conversations WHERE notebook = $notebook
            ORDER BY {order_clause}
            LIMIT $limit START $offset;
            "#
        );
        let mut res = state
            .db
            .query(sql)
            .bind(("notebook", nb_rid))
            .bind(("limit", bounded_limit))
            .bind(("offset", bounded_offset))
            .await?
            .check()?;
        let total = take_count(&mut res, 0)?;
        let rows: Vec<DbConversation> = res.take(1)?;
        (total, rows)
    };

    let rows: Vec<ConversationRow> = db_rows
        .into_iter()
        .map(ConversationRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;
    let conversations: Vec<ConversationResponse> =
        rows.iter().map(ConversationResponse::from).collect();
    let has_more = (bounded_offset + conversations.len() as i64) < total;

    Ok(Json(ConversationsPageResponse {
        conversations,
        total,
        has_more,
    }))
}

async fn get_conversation_messages(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id)): AppPath<(Uuid, String)>,
) -> AppResult<Result<Json<ConversationMessagesResponse>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let Some(conv) = find_conversation(&state.db, &conversation_id, notebook_id).await? else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let resp = build_conversation_messages_response(&state, &conv).await?;
    Ok(Ok(Json(resp)))
}

async fn select_message_version(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id, message_id)): AppPath<(Uuid, String, i64)>,
) -> AppResult<Result<Json<ConversationMessagesResponse>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let Some(conv) = find_conversation(&state.db, &conversation_id, notebook_id).await? else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let selected = state
        .chat_messages
        .select_message_version(&conversation_id, message_id)
        .await?;
    if selected.is_none() {
        return Ok(Err(StatusCode::NOT_FOUND));
    }

    let resp = build_conversation_messages_response(&state, &conv).await?;
    Ok(Ok(Json(resp)))
}

async fn rename_conversation(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id)): AppPath<(Uuid, String)>,
    AppJson(dto): AppJson<ConversationUpdateDTO>,
) -> AppResult<Result<Json<ConversationResponse>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let trimmed = dto.title.trim();
    if trimmed.is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let Some(mut conv) = find_conversation(&state.db, &conversation_id, notebook_id).await? else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let now = Utc::now();
    state
        .db
        .query(
            "UPDATE $id SET title = $title, updated_at = $now, version = version + 1 RETURN NONE",
        )
        .bind(("id", rid_str("conversations", &conversation_id)))
        .bind(("title", trimmed.to_string()))
        .bind(("now", now))
        .await?
        .check()?;

    conv.title = trimmed.to_string();
    conv.updated_at = Some(now);
    Ok(Ok(Json(ConversationResponse::from(&conv))))
}

async fn mark_conversation_seen(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id)): AppPath<(Uuid, String)>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let Some(conv) = find_conversation(&state.db, &conversation_id, notebook_id).await? else {
        return Ok(StatusCode::NOT_FOUND);
    };

    if conv.has_unseen_reply {
        state
            .db
            .query(
                "UPDATE $id SET has_unseen_reply = false, updated_at = time::now(), version = version + 1 RETURN NONE",
            )
            .bind(("id", rid_str("conversations", &conversation_id)))
            .await?
            .check()?;
    }

    Ok(StatusCode::NO_CONTENT)
}

async fn delete_conversation(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id)): AppPath<(Uuid, String)>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let Some(_) = find_conversation(&state.db, &conversation_id, notebook_id).await? else {
        return Ok(StatusCode::NOT_FOUND);
    };

    state
        .chat_messages
        .delete_by_conversation_id(&conversation_id)
        .await?;
    state
        .db
        .query("DELETE $id WHERE notebook = $notebook RETURN NONE")
        .bind(("id", rid_str("conversations", &conversation_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;

    Ok(StatusCode::NO_CONTENT)
}

async fn find_conversation(
    db: &Db,
    conversation_id: &str,
    notebook_id: Uuid,
) -> AppResult<Option<ConversationRow>> {
    let mut res = db
        .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid_str("conversations", conversation_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let row: Option<DbConversation> = res.take(0)?;
    row.map(ConversationRow::try_from).transpose()
}

async fn build_conversation_messages_response(
    state: &AppState,
    conv: &ConversationRow,
) -> AppResult<ConversationMessagesResponse> {
    let active_branch = state.chat_messages.get_active_branch(&conv.id).await?;

    let messages = active_branch
        .into_iter()
        .map(|node| {
            let m = node.message;
            let cited_sources = deserialize_cited_sources(&m);
            let selected_sources_count = deserialize_selected_source_ids(&m).len();
            let thinking_steps = deserialize_thinking_steps(&m);
            MessageResponse {
                id: m.id,
                parent_id: m.parent_id,
                sibling_ids: node.sibling_ids,
                content: m.content,
                message_type: m.role,
                cited_sources,
                selected_sources_count,
                thinking_steps,
                thinking_duration_ms: m.thinking_duration_ms,
            }
        })
        .collect();

    Ok(ConversationMessagesResponse {
        conversation_id: conv.id.clone(),
        mode: ChatMode::from_db_str(&conv.mode),
        status: ConversationStatus::from_db_str(&conv.status),
        has_unseen_reply: conv.has_unseen_reply,
        messages,
    })
}
