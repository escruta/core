use crate::auth::AppPath;
use crate::error::{AppError, AppResult};
use crate::services::queue::JobExecutionOutcome;
use crate::services::realtime::constant_time_secret_eq;
use crate::services::storage::INTERNAL_SECRET_HEADER;
use crate::state::AppState;
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{json, Value};
use uuid::Uuid;

const JOB_ATTEMPT_HEADER: &str = "x-escruta-job-attempt";
const JOB_MAX_ATTEMPTS_HEADER: &str = "x-escruta-job-max-attempts";

/// Internal serverless job execution routes invoked exclusively by the
/// Cloudflare Queue consumer Worker (blocked from public traffic at the Worker edge
/// and authenticated with `x-escruta-internal-secret`).
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/internal/jobs/source/{jobId}", post(process_source_job))
        .route("/internal/jobs/tool/{jobId}", post(process_tool_job))
}

struct InternalAuth;

impl FromRequestParts<AppState> for InternalAuth {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let provided = parts
            .headers
            .get(INTERNAL_SECRET_HEADER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AppError::Unauthorized(Some("Missing internal authorization header".to_string()))
            })?;

        if !constant_time_secret_eq(&state.config.internal_secret, provided) {
            return Err(AppError::Unauthorized(Some(
                "Invalid internal authorization header".to_string(),
            )));
        }

        Ok(Self)
    }
}

async fn process_source_job(
    _auth: InternalAuth,
    State(state): State<AppState>,
    AppPath(job_id): AppPath<Uuid>,
    headers: HeaderMap,
) -> AppResult<(StatusCode, Json<Value>)> {
    let is_final = is_final_attempt(&headers);
    match state.source_jobs.process_job(job_id, is_final).await {
        JobExecutionOutcome::Ack => Ok((StatusCode::OK, Json(json!({ "status": "ack" })))),
        JobExecutionOutcome::Retry(reason) => Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "retry", "reason": reason })),
        )),
    }
}

async fn process_tool_job(
    _auth: InternalAuth,
    State(state): State<AppState>,
    AppPath(job_id): AppPath<Uuid>,
    headers: HeaderMap,
) -> AppResult<(StatusCode, Json<Value>)> {
    let is_final = is_final_attempt(&headers);
    match state.tools_generation.process_job(job_id, is_final).await {
        JobExecutionOutcome::Ack => Ok((StatusCode::OK, Json(json!({ "status": "ack" })))),
        JobExecutionOutcome::Retry(reason) => Ok((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "retry", "reason": reason })),
        )),
    }
}

fn is_final_attempt(headers: &HeaderMap) -> bool {
    let attempt = headers
        .get(JOB_ATTEMPT_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok());
    let max_attempts = headers
        .get(JOB_MAX_ATTEMPTS_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u32>().ok());

    match (attempt, max_attempts) {
        (Some(a), Some(max)) => a >= max,
        _ => true,
    }
}
