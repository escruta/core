use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser};
use crate::db::{record_id_to_uuid, rid, take_count};
use crate::error::{AppError, AppResult};
use crate::models::{
    BasicUser, DbNote, DbNotebookWithUser, DbSourceSummary, NoteResponseDTO, NoteRow,
    NotebookCreationDTO, NotebookResponseDTO, NotebookUpdateDTO, NotebookWithDetailsDTO,
    NotebookWithUserRow, NotebooksPageResponse, SourceResponseDTO, SourceSummaryRow,
};
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use surrealdb::types::RecordId;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/notebooks",
            get(get_user_notebooks)
                .post(create_notebook)
                .put(update_notebook)
                .delete(delete_notebook),
        )
        .route("/notebooks/page", get(get_user_notebooks_paginated))
        .route("/notebooks/{notebookId}", get(get_user_notebook))
}

async fn get_user_notebooks(
    auth: AuthUser,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<NotebookResponseDTO>>> {
    let mut res = state
        .db
        .query("SELECT * FROM notebooks WHERE user = $user ORDER BY created_at DESC FETCH user")
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let db_rows: Vec<DbNotebookWithUser> = res.take(0)?;
    let rows: Vec<NotebookWithUserRow> = db_rows
        .into_iter()
        .map(NotebookWithUserRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

    Ok(Json(rows.iter().map(NotebookResponseDTO::from).collect()))
}

#[derive(Debug, Deserialize)]
struct NotebooksPageQuery {
    limit: Option<i64>,
    offset: Option<i64>,
    search: Option<String>,
    sort: Option<String>,
}

async fn get_user_notebooks_paginated(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(params): Query<NotebooksPageQuery>,
) -> AppResult<Json<NotebooksPageResponse>> {
    let bounded_limit = params.limit.unwrap_or(20).clamp(1, 100);
    let bounded_offset = params.offset.unwrap_or(0).max(0);
    let sort = params.sort.as_deref().unwrap_or("Newest");
    let term = params
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let order_clause = match sort {
        "Oldest" => "created_at ASC",
        "Alphabetical" => "title ASC",
        "Reverse Alphabetical" => "title DESC",
        _ => "created_at DESC",
    };

    let user_rid = rid("users", auth.user_id);

    let (total, db_rows): (i64, Vec<DbNotebookWithUser>) = if let Some(t) = term {
        let lower_term = t.to_lowercase();
        let sql = format!(
            r#"
            SELECT count() FROM notebooks
            WHERE user = $user AND string::contains(string::lowercase(title), $lower_term)
            GROUP ALL;
            SELECT * FROM notebooks
            WHERE user = $user AND string::contains(string::lowercase(title), $lower_term)
            ORDER BY {order_clause}
            LIMIT $limit START $offset
            FETCH user;
            "#
        );
        let mut res = state
            .db
            .query(sql)
            .bind(("user", user_rid))
            .bind(("lower_term", lower_term))
            .bind(("limit", bounded_limit))
            .bind(("offset", bounded_offset))
            .await?
            .check()?;
        let total = take_count(&mut res, 0)?;
        let rows: Vec<DbNotebookWithUser> = res.take(1)?;
        (total, rows)
    } else {
        let sql = format!(
            r#"
            SELECT count() FROM notebooks WHERE user = $user GROUP ALL;
            SELECT * FROM notebooks WHERE user = $user
            ORDER BY {order_clause}
            LIMIT $limit START $offset
            FETCH user;
            "#
        );
        let mut res = state
            .db
            .query(sql)
            .bind(("user", user_rid))
            .bind(("limit", bounded_limit))
            .bind(("offset", bounded_offset))
            .await?
            .check()?;
        let total = take_count(&mut res, 0)?;
        let rows: Vec<DbNotebookWithUser> = res.take(1)?;
        (total, rows)
    };

    let rows: Vec<NotebookWithUserRow> = db_rows
        .into_iter()
        .map(NotebookWithUserRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;
    let notebooks: Vec<NotebookResponseDTO> = rows.iter().map(NotebookResponseDTO::from).collect();
    let has_more = (bounded_offset + notebooks.len() as i64) < total;

    Ok(Json(NotebooksPageResponse {
        notebooks,
        total,
        has_more,
    }))
}

async fn get_user_notebook(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Result<Json<NotebookWithDetailsDTO>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let nb_rid = rid("notebooks", notebook_id);
    let mut res = state
        .db
        .query(
            r#"
            SELECT * FROM ONLY $notebook FETCH user;
            SELECT * FROM notes WHERE notebook = $notebook ORDER BY created_at DESC;
            SELECT id, notebook, source_group, icon, title, is_converted_by_ai,
                   link, status, source_type, created_at, updated_at
            FROM sources
            WHERE notebook = $notebook
            ORDER BY created_at DESC;
            "#,
        )
        .bind(("notebook", nb_rid))
        .await?
        .check()?;

    let nb = res
        .take::<Option<DbNotebookWithUser>>(0)?
        .map(NotebookWithUserRow::try_from)
        .transpose()?;

    let Some(nb) = nb else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let db_notes: Vec<DbNote> = res.take(1)?;
    let note_rows: Vec<NoteRow> = db_notes
        .into_iter()
        .map(NoteRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

    let db_sources: Vec<DbSourceSummary> = res.take(2)?;
    let source_rows: Vec<SourceSummaryRow> = db_sources
        .into_iter()
        .map(SourceSummaryRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

    let details = NotebookWithDetailsDTO {
        id: nb.id,
        user: BasicUser {
            id: nb.user_id,
            name: nb.user_name,
            email: nb.user_email,
            created_at: nb.user_created_at,
            updated_at: nb.user_updated_at,
        },
        icon: nb.icon,
        title: nb.title,
        created_at: nb.created_at,
        updated_at: nb.updated_at,
        last_activity_at: nb.last_activity_at,
        notes: note_rows.iter().map(NoteResponseDTO::from).collect(),
        sources: source_rows.iter().map(SourceResponseDTO::from).collect(),
    };

    Ok(Ok(Json(details)))
}

async fn create_notebook(
    auth: AuthUser,
    State(state): State<AppState>,
    AppJson(dto): AppJson<NotebookCreationDTO>,
) -> AppResult<(StatusCode, Json<NotebookResponseDTO>)> {
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }
    let user = auth.load_user(&state.db).await?;

    let folder_id = if let Some(fid) = dto.folder_id {
        let mut res = state
            .db
            .query("SELECT VALUE id FROM ONLY $id WHERE user = $user")
            .bind(("id", rid("folders", fid)))
            .bind(("user", rid("users", user.id)))
            .await?
            .check()?;
        let valid: Option<RecordId> = res.take(0)?;
        valid.as_ref().map(record_id_to_uuid).transpose()?
    } else {
        None
    };

    let id = Uuid::now_v7();
    let now = Utc::now();
    state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                user: $user,
                folder: $folder,
                icon: $icon,
                title: $title,
                version: 0,
                created_at: $now,
                updated_at: $now
            } RETURN NONE
            "#,
        )
        .bind(("id", rid("notebooks", id)))
        .bind(("user", rid("users", user.id)))
        .bind(("folder", folder_id.map(|f| rid("folders", f))))
        .bind(("icon", dto.icon.clone()))
        .bind(("title", dto.title.clone()))
        .bind(("now", now))
        .await?
        .check()?;

    let resp = NotebookResponseDTO {
        id,
        user: BasicUser::from(&user),
        icon: dto.icon,
        title: dto.title,
        folder_id,
        created_at: Some(now),
        updated_at: Some(now),
        last_activity_at: None,
    };
    Ok((StatusCode::CREATED, Json(resp)))
}

async fn update_notebook(
    auth: AuthUser,
    State(state): State<AppState>,
    AppJson(dto): AppJson<NotebookUpdateDTO>,
) -> AppResult<Result<Json<NotebookResponseDTO>, StatusCode>> {
    let notebook_id = Uuid::parse_str(&dto.id)
        .map_err(|_| AppError::validation(&[("id", "must be a valid UUID")]))?;

    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id FETCH user")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbNotebookWithUser>>(0)?
        .map(NotebookWithUserRow::try_from)
        .transpose()?;

    let Some(mut nb) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    if let Some(icon) = dto.icon {
        nb.icon = Some(icon);
    }
    if let Some(title) = dto.title {
        nb.title = title;
    }
    if dto.remove_folder == Some(true) {
        nb.folder_id = None;
    } else if let Some(fid) = dto.folder_id {
        let mut f_res = state
            .db
            .query("SELECT VALUE id FROM ONLY $id WHERE user = $user")
            .bind(("id", rid("folders", fid)))
            .bind(("user", rid("users", auth.user_id)))
            .await?
            .check()?;
        let valid: Option<RecordId> = f_res.take(0)?;
        if let Some(valid_rid) = valid {
            nb.folder_id = Some(record_id_to_uuid(&valid_rid)?);
        }
    }

    let now = Utc::now();
    state
        .db
        .query(
            r#"
            UPDATE $id
            SET icon = $icon,
                title = $title,
                folder = $folder,
                updated_at = $now,
                version = version + 1
            RETURN NONE
            "#,
        )
        .bind(("id", rid("notebooks", notebook_id)))
        .bind(("icon", nb.icon.clone()))
        .bind(("title", nb.title.clone()))
        .bind(("folder", nb.folder_id.map(|f| rid("folders", f))))
        .bind(("now", now))
        .await?
        .check()?;

    nb.updated_at = Some(now);
    Ok(Ok(Json(NotebookResponseDTO::from(&nb))))
}

async fn delete_notebook(
    auth: AuthUser,
    State(state): State<AppState>,
    AppJson(dto): AppJson<NotebookUpdateDTO>,
) -> AppResult<Result<Json<NotebookResponseDTO>, StatusCode>> {
    let notebook_id = Uuid::parse_str(&dto.id)
        .map_err(|_| AppError::validation(&[("id", "must be a valid UUID")]))?;

    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id FETCH user")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbNotebookWithUser>>(0)?
        .map(NotebookWithUserRow::try_from)
        .transpose()?;

    let Some(nb) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    state
        .db
        .query("DELETE $id RETURN NONE")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;

    Ok(Ok(Json(NotebookResponseDTO::from(&nb))))
}
