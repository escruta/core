use crate::auth::{AppJson, AppPath, AuthUser};
use crate::db::rid;
use crate::error::{AppError, AppResult};
use crate::models::{DbFolder, FolderCreationDTO, FolderResponseDTO, FolderRow, FolderUpdateDTO};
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
    let mut res = state
        .db
        .query("SELECT * FROM folders WHERE user = $user ORDER BY created_at DESC")
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let db_rows: Vec<DbFolder> = res.take(0)?;
    let rows: Vec<FolderRow> = db_rows
        .into_iter()
        .map(FolderRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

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
    let _ = auth.load_user(&state.db).await?;

    let id = Uuid::now_v7();
    let now = Utc::now();
    state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                user: $user,
                title: $title,
                color: $color,
                created_at: $now,
                updated_at: $now
            } RETURN NONE
            "#,
        )
        .bind(("id", rid("folders", id)))
        .bind(("user", rid("users", auth.user_id)))
        .bind(("title", dto.title.clone()))
        .bind(("color", dto.color.clone()))
        .bind(("now", now))
        .await?
        .check()?;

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

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE user = $user")
        .bind(("id", rid("folders", id)))
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbFolder>>(0)?
        .map(FolderRow::try_from)
        .transpose()?;

    let Some(mut folder) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let now = Utc::now();
    state
        .db
        .query("UPDATE $id SET title = $title, color = $color, updated_at = $now RETURN NONE")
        .bind(("id", rid("folders", id)))
        .bind(("title", dto.title.clone()))
        .bind(("color", dto.color.clone()))
        .bind(("now", now))
        .await?
        .check()?;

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
    let mut res = state
        .db
        .query("DELETE $id WHERE user = $user RETURN BEFORE")
        .bind(("id", rid("folders", id)))
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let deleted: Vec<DbFolder> = res.take(0)?;

    if !deleted.is_empty() {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}
