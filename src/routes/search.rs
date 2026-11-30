use crate::auth::{require_notebook_owner, AppJson, AuthUser, ClientMeta};
use crate::error::{AppError, AppResult};
use crate::models::{SearchRequest, SearchResponse};
use crate::state::AppState;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};

pub fn router() -> Router<AppState> {
    Router::new().route("/search", post(search))
}

async fn search(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppJson(req): AppJson<SearchRequest>,
) -> AppResult<Json<SearchResponse>> {
    let query = req.query.trim();
    let mut errs = Vec::new();
    if query.is_empty() {
        errs.push(("query", "must not be blank"));
    }
    if req.max_results < 1 {
        errs.push(("maxResults", "must be greater than or equal to 1"));
    } else if req.max_results > 50 {
        errs.push(("maxResults", "must be less than or equal to 50"));
    }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    require_notebook_owner(&state.pool, req.notebook_id, auth.user_id).await?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let resp = state
        .helper
        .search(query, req.max_results, req.notebook_id)
        .await?;
    Ok(Json(resp))
}
