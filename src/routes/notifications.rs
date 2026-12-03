use crate::auth::{extract_bearer_token, AuthUser};
use crate::error::{AppError, AppResult};
use crate::services::realtime::WsTicketResponse;
use crate::state::AppState;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/notifications/ticket", post(issue_ws_ticket))
        .route("/api/notifications/ws", get(ws_notifications))
}

/// Issues a short-lived HMAC-SHA256 signed WebSocket connection ticket.
/// In Cloudflare Serverless deployments, the Worker verifies this ticket at the edge
/// and routes `/api/notifications/ws` directly to the user's `UserRealtimeHub` Durable Object
/// (WebSocket Hibernation) without waking the container.
async fn issue_ws_ticket(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<WsTicketResponse>> {
    let user = auth.load_user(&state.db).await?;
    Ok(Json(state.realtime.issue_ws_ticket(user.id)))
}

#[derive(Debug, Deserialize)]
struct WsQuery {
    ticket: Option<String>,
}

/// Standalone local-development WebSocket endpoint.
/// When running behind the Cloudflare Worker, `/api/notifications/ws` is intercepted at the
/// Worker edge and served by `UserRealtimeHub` (Durable Object with WebSocket Hibernation).
async fn ws_notifications(
    State(state): State<AppState>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> AppResult<Response> {
    let Some(hub) = state.realtime.local_ws_hub().cloned() else {
        return Err(AppError::status(
            axum::http::StatusCode::NOT_IMPLEMENTED,
            "WebSocket connections must terminate at the Cloudflare Worker Durable Object edge.",
        ));
    };

    let user_id: Uuid = if let Some(ticket) = query.ticket.as_deref() {
        state
            .realtime
            .verify_ws_ticket(ticket)
            .ok_or_else(|| AppError::Unauthorized(Some("Invalid or expired ticket".to_string())))?
    } else if let Some(bearer) = extract_bearer_token(&headers) {
        let access = state
            .token_service
            .validate_token(&bearer)
            .await
            .ok_or_else(|| AppError::Unauthorized(Some("Invalid or expired token".to_string())))?;
        access.user_id
    } else {
        return Err(AppError::Unauthorized(Some(
            "Missing WebSocket ticket".to_string(),
        )));
    };

    Ok(ws.on_upgrade(move |socket| handle_local_ws(socket, hub, user_id)))
}

async fn handle_local_ws(
    socket: WebSocket,
    hub: crate::services::realtime::LocalWsRealtimeHub,
    user_id: Uuid,
) {
    let (conn_id, mut rx) = hub.subscribe(user_id);
    let (mut ws_tx, mut ws_rx) = socket.split();

    loop {
        tokio::select! {
            maybe_payload = rx.recv() => {
                let Some(payload) = maybe_payload else {
                    break;
                };
                if ws_tx.send(Message::Text(payload.into())).await.is_err() {
                    break;
                }
            }
            maybe_incoming = ws_rx.next() => {
                match maybe_incoming {
                    Some(Ok(Message::Text(text))) if text.as_str() == "ping" => {
                        if ws_tx.send(Message::Text("pong".into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(bytes))) => {
                        if ws_tx.send(Message::Pong(bytes)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    hub.unsubscribe(user_id, conn_id);
}
