use crate::auth::{AuthUser, ClientMeta};
use crate::error::{AppError, AppResult};
use crate::routes::sources::is_supported_source_url;
use crate::services::web_search::WebSearchResult;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};

const MAX_WEB_SEARCH_QUERY_LENGTH: usize = 1_000;
const MAX_WEB_SEARCH_LIMIT: usize = 10;

pub fn router() -> Router<AppState> {
    Router::new().route("/web-search", get(search_web))
}

#[derive(Debug, Deserialize)]
struct WebSearchQuery {
    query: String,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct WebSearchResponse {
    results: Vec<WebSearchResult>,
}

async fn search_web(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    Query(params): Query<WebSearchQuery>,
) -> AppResult<Json<WebSearchResponse>> {
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let query = params.query.trim();
    if query.is_empty() {
        return Err(AppError::validation(&[("query", "must not be blank")]));
    }
    if query.chars().count() > MAX_WEB_SEARCH_QUERY_LENGTH {
        return Err(AppError::validation(&[(
            "query",
            "must be at most 1000 characters",
        )]));
    }

    let Some(service) = state.web_search.as_ref() else {
        return Err(AppError::status(
            StatusCode::SERVICE_UNAVAILABLE,
            "Web search is not configured for this deployment.",
        ));
    };

    let limit = params
        .limit
        .unwrap_or(MAX_WEB_SEARCH_LIMIT as i64)
        .clamp(1, MAX_WEB_SEARCH_LIMIT as i64);

    let results = service
        .search(query, limit as usize, None)
        .await
        .map_err(|err| {
            tracing::warn!("Web search request failed: {err}");
            AppError::status(StatusCode::BAD_GATEWAY, format!("Web search failed: {err}"))
        })?
        .into_iter()
        .filter(|result| is_supported_source_url(&result.url))
        .collect();

    Ok(Json(WebSearchResponse { results }))
}
