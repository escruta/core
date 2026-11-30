use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser};
use crate::error::{AppError, AppResult};
use crate::models::{LearningMemoryDTO, LearningMemoryUpdateDTO, LearningSignalRequest};
use crate::state::AppState;
use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/notebooks/{notebookId}/learning-memory",
            get(get_learning_memory)
                .put(update_learning_memory)
                .delete(reset_learning_memory),
        )
        .route(
            "/notebooks/{notebookId}/learning-memory/signals",
            post(record_signal),
        )
}

async fn get_learning_memory(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Json<LearningMemoryDTO>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let dto = state.learning_memory.get_memory(notebook_id).await?;
    Ok(Json(dto))
}

async fn update_learning_memory(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(req): AppJson<LearningMemoryUpdateDTO>,
) -> AppResult<Json<LearningMemoryDTO>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let mut errs = Vec::new();
    if let Some(ref goal) = req.learning_goal
        && goal.chars().count() > 500 {
            errs.push(("learningGoal", "size must be between 0 and 500"));
        }
    if let Some(ref mastered) = req.mastered_concepts
        && mastered.len() > 30 {
            errs.push(("masteredConcepts", "size must be between 0 and 30"));
        }
    if let Some(ref struggling) = req.struggling_concepts
        && struggling.len() > 30 {
            errs.push(("strugglingConcepts", "size must be between 0 and 30"));
        }
    if let Some(ref notes) = req.study_notes
        && notes.chars().count() > 1500 {
            errs.push(("studyNotes", "size must be between 0 and 1500"));
        }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    let dto = state
        .learning_memory
        .update_memory(notebook_id, &req)
        .await?;
    Ok(Json(dto))
}

async fn record_signal(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(req): AppJson<LearningSignalRequest>,
) -> AppResult<Json<LearningMemoryDTO>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let mut errs = Vec::new();
    if req.topic.trim().is_empty() {
        errs.push(("topic", "must not be blank"));
    } else if req.topic.chars().count() > 400 {
        errs.push(("topic", "size must be between 0 and 400"));
    }
    if let Some(ref detail) = req.detail
        && detail.chars().count() > 500 {
            errs.push(("detail", "size must be between 0 and 500"));
        }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    let dto = state
        .learning_memory
        .record_practice_signal(notebook_id, &req)
        .await?;
    Ok(Json(dto))
}

async fn reset_learning_memory(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Json<LearningMemoryDTO>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    let dto = state.learning_memory.reset_memory(notebook_id).await?;
    Ok(Json(dto))
}
