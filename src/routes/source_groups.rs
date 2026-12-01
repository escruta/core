use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser};
use crate::db::rid;
use crate::error::{AppError, AppResult};
use crate::models::{
    DbSourceGroup, SourceGroupCreationDTO, SourceGroupResponseDTO, SourceGroupRow,
    SourceGroupUpdateDTO,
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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("SELECT * FROM source_groups WHERE notebook = $notebook ORDER BY created_at DESC")
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let db_rows: Vec<DbSourceGroup> = res.take(0)?;
    let rows: Vec<SourceGroupRow> = db_rows
        .into_iter()
        .map(SourceGroupRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let id = Uuid::now_v7();
    let now = Utc::now();
    state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                notebook: $notebook,
                title: $title,
                color: $color,
                created_at: $now,
                updated_at: $now
            } RETURN NONE
            "#,
        )
        .bind(("id", rid("source_groups", id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .bind(("title", dto.title.clone()))
        .bind(("color", dto.color.clone()))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("source_groups", group_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbSourceGroup>>(0)?
        .map(SourceGroupRow::try_from)
        .transpose()?;

    let Some(mut group) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let now = Utc::now();
    state
        .db
        .query("UPDATE $id SET title = $title, color = $color, updated_at = $now RETURN NONE")
        .bind(("id", rid("source_groups", group_id)))
        .bind(("title", dto.title.clone()))
        .bind(("color", dto.color.clone()))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("DELETE $id WHERE notebook = $notebook RETURN BEFORE")
        .bind(("id", rid("source_groups", group_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let deleted: Vec<DbSourceGroup> = res.take(0)?;

    if !deleted.is_empty() {
        let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
        Ok(StatusCode::NO_CONTENT)
    } else {
        Ok(StatusCode::NOT_FOUND)
    }
}
