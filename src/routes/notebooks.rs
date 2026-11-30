use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser};
use crate::error::{AppError, AppResult};
use crate::models::{
    naive_to_utc, BasicUser, NoteResponseDTO, NoteRow, NotebookCreationDTO, NotebookResponseDTO,
    NotebookUpdateDTO, NotebookWithDetailsDTO, NotebookWithUserRow, NotebooksPageResponse,
    SourceResponseDTO, SourceSummaryRow,
};
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use sqlx::{MySql, QueryBuilder};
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
    let rows: Vec<NotebookWithUserRow> = sqlx::query_as(
        r#"
        SELECT n.id, u.id AS user_id, u.name AS user_name, u.email AS user_email,
               u.created_at AS user_created_at, u.updated_at AS user_updated_at,
               n.folder_id, n.icon, n.title, n.created_at, n.updated_at, n.last_activity_at
        FROM notebooks n
        JOIN users u ON n.user_id = u.id
        WHERE u.id = ?
        "#,
    )
    .bind(auth.user_id)
    .fetch_all(&state.pool)
    .await?;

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
        "Oldest" => "n.created_at ASC",
        "Alphabetical" => "n.title ASC",
        "Reverse Alphabetical" => "n.title DESC",
        _ => "n.created_at DESC",
    };

    let mut qb: QueryBuilder<MySql> = QueryBuilder::new(
        r#"
        SELECT n.id, u.id AS user_id, u.name AS user_name, u.email AS user_email,
               u.created_at AS user_created_at, u.updated_at AS user_updated_at,
               n.folder_id, n.icon, n.title, n.created_at, n.updated_at, n.last_activity_at
        FROM notebooks n
        JOIN users u ON n.user_id = u.id
        WHERE u.id = 
        "#,
    );
    qb.push_bind(auth.user_id);

    let total: i64 = if let Some(t) = term {
        let like = format!("%{t}%");
        qb.push(" AND LOWER(n.title) LIKE LOWER(");
        qb.push_bind(like.clone());
        qb.push(")");

        sqlx::query_scalar(
            "SELECT COUNT(*) FROM notebooks WHERE user_id = ? AND LOWER(title) LIKE LOWER(?)",
        )
        .bind(auth.user_id)
        .bind(like)
        .fetch_one(&state.pool)
        .await?
    } else {
        sqlx::query_scalar("SELECT COUNT(*) FROM notebooks WHERE user_id = ?")
            .bind(auth.user_id)
            .fetch_one(&state.pool)
            .await?
    };

    qb.push(" ORDER BY ");
    qb.push(order_clause);
    qb.push(" LIMIT ");
    qb.push_bind(bounded_limit);
    qb.push(" OFFSET ");
    qb.push_bind(bounded_offset);

    let rows = qb
        .build_query_as::<NotebookWithUserRow>()
        .fetch_all(&state.pool)
        .await?;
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
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let nb: Option<NotebookWithUserRow> = sqlx::query_as(
        r#"
        SELECT n.id, u.id AS user_id, u.name AS user_name, u.email AS user_email,
               u.created_at AS user_created_at, u.updated_at AS user_updated_at,
               n.folder_id, n.icon, n.title, n.created_at, n.updated_at, n.last_activity_at
        FROM notebooks n
        JOIN users u ON n.user_id = u.id
        WHERE n.id = ?
        "#,
    )
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(nb) = nb else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let note_rows: Vec<NoteRow> = sqlx::query_as(
        r#"
        SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
        FROM notes n
        JOIN notebooks nb ON n.notebook_id = nb.id
        WHERE n.notebook_id = ? AND nb.user_id = ?
        "#,
    )
    .bind(notebook_id)
    .bind(auth.user_id)
    .fetch_all(&state.pool)
    .await?;

    let source_rows: Vec<SourceSummaryRow> = sqlx::query_as(
        r#"
        SELECT id, notebook_id, source_group_id, icon, title, is_converted_by_ai,
               link, status, type, created_at, updated_at
        FROM sources
        WHERE notebook_id = ?
        ORDER BY created_at DESC
        "#,
    )
    .bind(notebook_id)
    .fetch_all(&state.pool)
    .await?;

    let details = NotebookWithDetailsDTO {
        id: nb.id,
        user: BasicUser {
            id: nb.user_id,
            name: nb.user_name,
            email: nb.user_email,
            created_at: naive_to_utc(nb.user_created_at),
            updated_at: naive_to_utc(nb.user_updated_at),
        },
        icon: nb.icon,
        title: nb.title,
        created_at: naive_to_utc(nb.created_at),
        updated_at: naive_to_utc(nb.updated_at),
        last_activity_at: naive_to_utc(nb.last_activity_at),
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
    let user = auth.load_user(&state.pool).await?;

    let folder_id = if let Some(fid) = dto.folder_id {
        let valid: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM folders WHERE id = ? AND user_id = ?")
                .bind(fid)
                .bind(user.id)
                .fetch_optional(&state.pool)
                .await?;
        valid.map(|(id,)| id)
    } else {
        None
    };

    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();
    sqlx::query(
        r#"
        INSERT INTO notebooks (id, user_id, folder_id, icon, title, version, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, 0, ?, ?)
        "#,
    )
    .bind(id)
    .bind(user.id)
    .bind(folder_id)
    .bind(&dto.icon)
    .bind(&dto.title)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let resp = NotebookResponseDTO {
        id,
        user: BasicUser::from(&user),
        icon: dto.icon,
        title: dto.title,
        folder_id,
        created_at: Some(now.and_utc()),
        updated_at: Some(now.and_utc()),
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

    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let existing: Option<NotebookWithUserRow> = sqlx::query_as(
        r#"
        SELECT n.id, u.id AS user_id, u.name AS user_name, u.email AS user_email,
               u.created_at AS user_created_at, u.updated_at AS user_updated_at,
               n.folder_id, n.icon, n.title, n.created_at, n.updated_at, n.last_activity_at
        FROM notebooks n
        JOIN users u ON n.user_id = u.id
        WHERE n.id = ?
        "#,
    )
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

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
        let valid: Option<(Uuid,)> =
            sqlx::query_as("SELECT id FROM folders WHERE id = ? AND user_id = ?")
                .bind(fid)
                .bind(auth.user_id)
                .fetch_optional(&state.pool)
                .await?;
        if let Some((valid_id,)) = valid {
            nb.folder_id = Some(valid_id);
        }
    }

    let now = Utc::now().naive_utc();
    sqlx::query(
        r#"
        UPDATE notebooks
        SET icon = ?, title = ?, folder_id = ?, updated_at = ?, version = version + 1
        WHERE id = ?
        "#,
    )
    .bind(&nb.icon)
    .bind(&nb.title)
    .bind(nb.folder_id)
    .bind(now)
    .bind(notebook_id)
    .execute(&state.pool)
    .await?;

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

    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let existing: Option<NotebookWithUserRow> = sqlx::query_as(
        r#"
        SELECT n.id, u.id AS user_id, u.name AS user_name, u.email AS user_email,
               u.created_at AS user_created_at, u.updated_at AS user_updated_at,
               n.folder_id, n.icon, n.title, n.created_at, n.updated_at, n.last_activity_at
        FROM notebooks n
        JOIN users u ON n.user_id = u.id
        WHERE n.id = ?
        "#,
    )
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(nb) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    sqlx::query("DELETE FROM notebooks WHERE id = ?")
        .bind(notebook_id)
        .execute(&state.pool)
        .await?;

    Ok(Ok(Json(NotebookResponseDTO::from(&nb))))
}
