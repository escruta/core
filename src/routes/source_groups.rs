use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser};
use crate::error::{AppError, AppResult};
use crate::models::{
    SourceGroupCreationDTO, SourceGroupResponseDTO, SourceGroupRow, SourceGroupUpdateDTO,
};
use crate::services::touch_notebook_last_activity;
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use chrono::Utc;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/notebooks/{notebookId}/source-groups",
            get(get_groups).post(create_group),
        )
        .route(
            "/notebooks/{notebookId}/source-groups/{groupId}",
            patch(update_group).delete(delete_group),
        )
}

async fn get_groups(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Json<Vec<SourceGroupResponseDTO>>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let rows: Vec<SourceGroupRow> = sqlx::query_as(
        r#"
        SELECT id, notebook_id, title, color, created_at, updated_at
        FROM source_groups
        WHERE notebook_id = ?
        ORDER BY created_at DESC
        "#,
    )
    .bind(notebook_id)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(
        rows.iter().map(SourceGroupResponseDTO::from).collect(),
    ))
}

async fn create_group(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(dto): AppJson<SourceGroupCreationDTO>,
) -> AppResult<(StatusCode, Json<SourceGroupResponseDTO>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();
    sqlx::query(
        r#"
        INSERT INTO source_groups (id, notebook_id, title, color, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(notebook_id)
    .bind(&dto.title)
    .bind(&dto.color)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;

    let row = SourceGroupRow {
        id,
        notebook_id,
        title: dto.title,
        color: dto.color,
        created_at: Some(now),
        updated_at: Some(now),
    };
    Ok((StatusCode::CREATED, Json(SourceGroupResponseDTO::from(&row))))
}

async fn update_group(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, group_id)): AppPath<(Uuid, Uuid)>,
    AppJson(dto): AppJson<SourceGroupUpdateDTO>,
) -> AppResult<Result<Json<SourceGroupResponseDTO>, StatusCode>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let existing: Option<SourceGroupRow> = sqlx::query_as(
        "SELECT id, notebook_id, title, color, created_at, updated_at FROM source_groups WHERE id = ? AND notebook_id = ?",
    )
    .bind(group_id)
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(mut group) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let now = Utc::now().naive_utc();
    sqlx::query("UPDATE source_groups SET title = ?, color = ?, updated_at = ? WHERE id = ?")
        .bind(&dto.title)
        .bind(&dto.color)
        .bind(now)
        .bind(group_id)
        .execute(&state.pool)
        .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;

    group.title = dto.title;
    group.color = dto.color;
    group.updated_at = Some(now);
    Ok(Ok(Json(SourceGroupResponseDTO::from(&group))))
}

async fn delete_group(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, group_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let res = sqlx::query("DELETE FROM source_groups WHERE id = ? AND notebook_id = ?")
        .bind(group_id)
        .bind(notebook_id)
        .execute(&state.pool)
        .await?;

    if res.rows_affected() > 0 {
        let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}
