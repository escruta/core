pub mod actuator;
pub mod auth;
pub mod chat;
pub mod conversations;
pub mod folders;
pub mod index;
pub mod learning_memory;
pub mod note_groups;
pub mod notebooks;
pub mod notes;
pub mod notifications;
pub mod search;
pub mod sessions;
pub mod source_groups;
pub mod sources;
pub mod tools;
pub mod users;

use crate::error::AppError;
use crate::metrics::http_metrics_middleware;
use crate::state::AppState;
use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::Router;
use tower_http::compression::predicate::{NotForContentType, Predicate, SizeAbove};
use tower_http::compression::CompressionLayer;
use tower_http::trace::TraceLayer;

const MAX_BODY_SIZE_BYTES: usize = 50 * 1024 * 1024; // 50MB matching Spring multipart config

pub fn build_router(state: AppState) -> Router {
    let compression_predicate =
        SizeAbove::new(1024).and(NotForContentType::new("text/event-stream"));

    Router::new()
        .merge(index::router())
        .merge(actuator::public_router())
        .merge(actuator::protected_router())
        .merge(auth::router())
        .merge(users::router())
        .merge(sessions::router())
        .merge(folders::router())
        .merge(notebooks::router())
        .merge(notes::router())
        .merge(note_groups::router())
        .merge(source_groups::router())
        .merge(sources::router())
        .merge(conversations::router())
        .merge(chat::router())
        .merge(tools::router())
        .merge(learning_memory::router())
        .merge(search::router())
        .merge(notifications::router())
        .fallback(|| async { AppError::NotFound(None) })
        .layer(middleware::from_fn(http_metrics_middleware))
        .layer(CompressionLayer::new().compress_when(compression_predicate))
        .layer(DefaultBodyLimit::max(MAX_BODY_SIZE_BYTES))
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}
