use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser, ClientMeta};
use crate::error::{AppError, AppResult};
use crate::models::{
    GenerationJobResponse, GenerationJobUpdateDTO, GenerationOptions, GenerationRequest,
    JobStartedResponse, JobType,
};
use crate::services::tools_generation::ToolsGenerationService;
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/notebooks/{notebookId}/tools/generate", post(start_generation))
        .route("/notebooks/{notebookId}/tools/jobs", get(get_all_jobs))
        .route(
            "/notebooks/{notebookId}/tools/jobs/latest/{type}",
            get(get_latest_job),
        )
        .route(
            "/notebooks/{notebookId}/tools/jobs/{jobId}",
            get(get_job_status).patch(rename_job).delete(delete_job),
        )
        .route(
            "/notebooks/{notebookId}/tools/jobs/{jobId}/retry",
            post(retry_job),
        )
}

async fn start_generation(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(req): AppJson<GenerationRequest>,
) -> AppResult<(StatusCode, Json<JobStartedResponse>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;
    state
        .rate_limit
        .check_chat_request(Some(user.id), &client.ip_address)
        .await?;

    let mut errs = Vec::new();
    if let Some(ref title) = req.title
        && title.chars().count() > 255 {
            errs.push(("title", "size must be between 0 and 255"));
        }
    if let Some(ref opts) = req.options
        && let Some(ref ft) = opts.focus_topic
            && ft.chars().count() > 500 {
                errs.push(("options.focusTopic", "size must be between 0 and 500"));
            }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    let job = state
        .tools_generation
        .create_and_dispatch_job(notebook_id, user.id, &req)
        .await?;
    let job_resp = ToolsGenerationService::to_response(&job);

    Ok((
        StatusCode::ACCEPTED,
        Json(JobStartedResponse {
            job_id: job.id,
            message: "Generation started. It will be published via SSE when ready.".to_string(),
            job: Some(job_resp),
        }),
    ))
}

async fn retry_job(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath((notebook_id, job_id)): AppPath<(Uuid, Uuid)>,
    body: Bytes,
) -> AppResult<(StatusCode, Json<GenerationJobResponse>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;
    state
        .rate_limit
        .check_chat_request(Some(user.id), &client.ip_address)
        .await?;

    let options: Option<GenerationOptions> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        let parsed: GenerationOptions =
            serde_json::from_slice(&body).map_err(|e| AppError::BadRequest(e.to_string()))?;
        if let Some(ref ft) = parsed.focus_topic
            && ft.chars().count() > 500 {
                return Err(AppError::validation(&[(
                    "focusTopic",
                    "size must be between 0 and 500",
                )]));
            }
        Some(parsed)
    };

    let job = state
        .tools_generation
        .retry_job(notebook_id, job_id, user.id, options.as_ref())
        .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(ToolsGenerationService::to_response(&job)),
    ))
}

async fn get_job_status(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, job_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Result<Json<GenerationJobResponse>, StatusCode>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;

    match state
        .tools_generation
        .get_job(notebook_id, job_id, user.id)
        .await?
    {
        Some(job) => Ok(Ok(Json(ToolsGenerationService::to_response(&job)))),
        None => Ok(Err(StatusCode::NOT_FOUND)),
    }
}

async fn rename_job(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, job_id)): AppPath<(Uuid, Uuid)>,
    AppJson(dto): AppJson<GenerationJobUpdateDTO>,
) -> AppResult<Result<Json<GenerationJobResponse>, StatusCode>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;

    let mut errs = Vec::new();
    if dto.title.trim().is_empty() {
        errs.push(("title", "must not be blank"));
    } else if dto.title.chars().count() > 255 {
        errs.push(("title", "size must be between 0 and 255"));
    }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    match state
        .tools_generation
        .rename_job(notebook_id, job_id, user.id, &dto.title)
        .await?
    {
        Some(job) => Ok(Ok(Json(ToolsGenerationService::to_response(&job)))),
        None => Ok(Err(StatusCode::NOT_FOUND)),
    }
}

async fn delete_job(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, job_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;

    if state
        .tools_generation
        .delete_job(notebook_id, job_id, user.id)
        .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}

#[derive(Debug, Deserialize)]
struct JobsQuery {
    #[serde(rename = "type")]
    job_type: Option<JobType>,
    search: Option<String>,
    sort: Option<String>,
    limit: Option<i64>,
    offset: Option<i64>,
}

async fn get_all_jobs(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    Query(query): Query<JobsQuery>,
) -> AppResult<Json<Vec<GenerationJobResponse>>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;

    let jobs = state
        .tools_generation
        .get_jobs_for_notebook(
            notebook_id,
            user.id,
            query.job_type,
            query.search.as_deref(),
            query.sort.as_deref().unwrap_or("Newest"),
            query.limit.unwrap_or(50),
            query.offset.unwrap_or(0),
        )
        .await?;

    Ok(Json(
        jobs.iter()
            .map(ToolsGenerationService::to_response)
            .collect(),
    ))
}

async fn get_latest_job(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, job_type_str)): AppPath<(Uuid, String)>,
) -> AppResult<Response> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let user = auth.load_user(&state.pool).await?;

    let job_type = JobType::from_db_str(&job_type_str)
        .ok_or_else(|| AppError::BadRequest(format!("Invalid job type: {job_type_str}")))?;

    let active = state
        .tools_generation
        .get_active_jobs(notebook_id, user.id, job_type)
        .await?;
    if let Some(first) = active.first() {
        return Ok(Json(ToolsGenerationService::to_response(first)).into_response());
    }

    match state
        .tools_generation
        .get_latest_completed_job(notebook_id, user.id, job_type)
        .await?
    {
        Some(job) => Ok(Json(ToolsGenerationService::to_response(&job)).into_response()),
        None => Ok(StatusCode::OK.into_response()),
    }
}
