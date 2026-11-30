use crate::auth::AuthUser;
use crate::error::AppResult;
use crate::sse::SseStreamResponse;
use crate::state::AppState;
use axum::extract::State;
use axum::routing::get;
use axum::Router;

pub fn router() -> Router<AppState> {
    Router::new().route("/api/notifications/stream", get(stream_notifications))
}

async fn stream_notifications(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<SseStreamResponse> {
    let user = auth.load_user(&state.pool).await?;
    Ok(state.sse_notifications.register(user.id))
}
