use crate::db;
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{json, Value};

pub fn public_router() -> Router<AppState> {
    Router::new()
        .route("/actuator/health", get(health))
        .route("/actuator/health/liveness", get(liveness))
        .route("/actuator/health/readiness", get(readiness))
        .route("/actuator/info", get(info))
}

async fn health(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    if db::health_check(&state.db).await {
        (StatusCode::OK, Json(json!({ "status": "UP" })))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "DOWN" })),
        )
    }
}

async fn liveness() -> Json<Value> {
    Json(json!({ "status": "UP" }))
}

async fn readiness(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    if db::health_check(&state.db).await {
        (StatusCode::OK, Json(json!({ "status": "UP" })))
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "DOWN" })),
        )
    }
}

async fn info() -> Json<Value> {
    Json(json!({
        "app": {
            "name": "Escruta Core",
            "version": env!("CARGO_PKG_VERSION"),
            "runtime": "serverless"
        }
    }))
}
