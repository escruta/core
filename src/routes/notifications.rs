use crate::auth::AuthUser;
use crate::error::AppResult;
use crate::services::realtime::WsTicketResponse;
use crate::state::AppState;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};

pub fn router() -> Router<AppState> {
    Router::new().route("/api/notifications/ticket", post(issue_ws_ticket))
}

async fn issue_ws_ticket(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<WsTicketResponse>> {
    let user = auth.load_user(&state.db).await?;
    Ok(Json(state.realtime.issue_ws_ticket(user.id).await?))
}
