use crate::auth::{AppJson, AppPath, AuthUser};
use crate::error::{AppError, AppResult};
use crate::models::{FolderCreationDTO, FolderResponseDTO, FolderRow, FolderUpdateDTO};
use crate::state::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, patch};
use axum::{Json, Router};
use chrono::Utc;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/folders", get(get_folders).post(create_folder))
        .route("/folders/{id}", patch(update_folder).delete(delete_folder))
}

async fn get_folders(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<FolderResponseDTO>>> {
    let rows: Vec<FolderRow> = sqlx::query_as(
        r#"
        SELECT id, user_id, title, color, created_at, updated_at
        FROM folders
        WHERE user_id = ?
        ORDER BY created_at DESC
        "#,
    )
    .bind(auth.user_id)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(rows.iter().map(FolderResponseDTO::from).collect()))
}

async fn create_folder(
    auth: AuthUser,
    State(state): State<AppState>,
    AppJson(dto): AppJson<FolderCreationDTO>,
) -> AppResult<(StatusCode, Json<FolderResponseDTO>)> {
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }
    let _ = auth.load_user(&state.pool).await?;

    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();
    sqlx::query(
        r#"
        INSERT INTO folders (id, user_id, title, color, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(auth.user_id)
    .bind(&dto.title)
    .bind(&dto.color)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let row = FolderRow {
        id,
        user_id: auth.user_id,
        title: dto.title,
        color: dto.color,
        created_at: Some(now),
        updated_at: Some(now),
    };
    Ok((StatusCode::CREATED, Json(FolderResponseDTO::from(&row))))
}

async fn update_folder(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(id): AppPath<Uuid>,
    AppJson(dto): AppJson<FolderUpdateDTO>,
) -> AppResult<Result<Json<FolderResponseDTO>, StatusCode>> {
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let existing: Option<FolderRow> = sqlx::query_as(
        "SELECT id, user_id, title, color, created_at, updated_at FROM folders WHERE id = ? AND user_id = ?",
    )
    .bind(id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(mut folder) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let now = Utc::now().naive_utc();
    sqlx::query("UPDATE folders SET title = ?, color = ?, updated_at = ? WHERE id = ?")
        .bind(&dto.title)
        .bind(&dto.color)
        .bind(now)
        .bind(id)
        .execute(&state.pool)
        .await?;

    folder.title = dto.title;
    folder.color = dto.color;
    folder.updated_at = Some(now);

    Ok(Ok(Json(FolderResponseDTO::from(&folder))))
}

async fn delete_folder(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(id): AppPath<Uuid>,
) -> AppResult<StatusCode> {
    let res = sqlx::query("DELETE FROM folders WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(auth.user_id)
        .execute(&state.pool)
        .await?;

    if res.rows_affected() > 0 {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}
