use crate::auth::{AppPath, AuthUser};
use crate::error::AppResult;
use crate::models::SessionResponseDTO;
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{delete, get};
use axum::{Json, Router};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/sessions", get(get_sessions).delete(revoke_other_sessions))
        .route("/sessions/{sessionId}", delete(revoke_session))
}

async fn get_sessions(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<SessionResponseDTO>>> {
    let mut sessions = state.token_service.list_sessions(auth.user_id).await;
    sessions.sort_by_key(|a| std::cmp::Reverse(a.created_at));

    let dtos = sessions
        .into_iter()
        .map(|s| {
            let current = s.session_id == auth.session_id;
            SessionResponseDTO {
                session_id: s.session_id,
                user_agent: s.user_agent,
                ip_address: s.ip_address,
                created_at: s.created_at,
                expires_at: s.expires_at,
                current,
            }
        })
        .collect();

    Ok(Json(dtos))
}

async fn revoke_other_sessions(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<StatusCode> {
    let sessions = state.token_service.list_sessions(auth.user_id).await;
    for s in sessions {
        if s.session_id != auth.session_id {
            state
                .token_service
                .revoke_session(auth.user_id, &s.session_id)
                .await;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn revoke_session(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(session_id): AppPath<String>,
) -> AppResult<StatusCode> {
    if state
        .token_service
        .revoke_session(auth.user_id, &session_id)
        .await
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}
