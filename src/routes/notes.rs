use crate::auth::{AppJson, AppPath, AuthUser};
use crate::error::{AppError, AppResult};
use crate::models::{NoteCreationDTO, NoteResponseDTO, NoteRow, NoteUpdateDTO, NoteWithContentDTO};
use crate::services::touch_notebook_last_activity;
use crate::state::AppState;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use chrono::Utc;
use serde::Deserialize;
use uuid::Uuid;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/notes", get(get_notes).post(create_note).put(update_note))
        .route("/notes/{noteId}", get(get_note).delete(delete_note))
}

#[derive(Debug, Deserialize)]
struct NotesQuery {
    #[serde(rename = "notebookId")]
    notebook_id: Option<Uuid>,
    #[serde(rename = "groupId")]
    group_id: Option<Uuid>,
}

async fn get_notes(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<NotesQuery>,
) -> AppResult<Json<Vec<NoteResponseDTO>>> {
    let rows: Vec<NoteRow> = match (query.notebook_id, query.group_id) {
        (Some(nb_id), Some(gid)) => {
            sqlx::query_as(
                r#"
                SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
                FROM notes n
                JOIN notebooks nb ON n.notebook_id = nb.id
                WHERE n.notebook_id = ? AND n.note_group_id = ? AND nb.user_id = ?
                "#,
            )
            .bind(nb_id)
            .bind(gid)
            .bind(auth.user_id)
            .fetch_all(&state.pool)
            .await?
        }
        (Some(nb_id), None) => {
            sqlx::query_as(
                r#"
                SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
                FROM notes n
                JOIN notebooks nb ON n.notebook_id = nb.id
                WHERE n.notebook_id = ? AND nb.user_id = ?
                "#,
            )
            .bind(nb_id)
            .bind(auth.user_id)
            .fetch_all(&state.pool)
            .await?
        }
        (None, _) => {
            sqlx::query_as(
                r#"
                SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
                FROM notes n
                JOIN notebooks nb ON n.notebook_id = nb.id
                WHERE nb.user_id = ?
                "#,
            )
            .bind(auth.user_id)
            .fetch_all(&state.pool)
            .await?
        }
    };

    Ok(Json(rows.iter().map(NoteResponseDTO::from).collect()))
}

async fn get_note(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(note_id): AppPath<Uuid>,
) -> AppResult<Result<Json<NoteWithContentDTO>, StatusCode>> {
    let row: Option<NoteRow> = sqlx::query_as(
        r#"
        SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
        FROM notes n
        JOIN notebooks nb ON n.notebook_id = nb.id
        WHERE n.id = ? AND nb.user_id = ?
        "#,
    )
    .bind(note_id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await?;

    match row {
        Some(n) => Ok(Ok(Json(NoteWithContentDTO::from(&n)))),
        None => Ok(Err(StatusCode::NOT_FOUND)),
    }
}

async fn create_note(
    auth: AuthUser,
    State(state): State<AppState>,
    AppJson(dto): AppJson<NoteCreationDTO>,
) -> AppResult<Result<(StatusCode, Json<NoteResponseDTO>), StatusCode>> {
    if dto.title.trim().is_empty() {
        return Err(AppError::validation(&[("title", "must not be blank")]));
    }

    let owns: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM notebooks WHERE id = ? AND user_id = ?")
            .bind(dto.notebook_id)
            .bind(auth.user_id)
            .fetch_one(&state.pool)
            .await?;
    if owns.0 == 0 {
        return Ok(Err(StatusCode::BAD_REQUEST));
    }

    let resolved_group = resolve_note_group(&state.pool, dto.notebook_id, dto.group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();

    sqlx::query(
        r#"
        INSERT INTO notes (id, notebook_id, note_group_id, title, content, created_at, updated_at)
        VALUES (?, ?, ?, ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(dto.notebook_id)
    .bind(resolved_group)
    .bind(&dto.title)
    .bind(&dto.content)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, dto.notebook_id).await;

    let row = NoteRow {
        id,
        notebook_id: dto.notebook_id,
        note_group_id: resolved_group,
        title: dto.title,
        content: dto.content,
        created_at: Some(now),
        updated_at: Some(now),
    };
    Ok(Ok((StatusCode::CREATED, Json(NoteResponseDTO::from(&row)))))
}

async fn update_note(
    auth: AuthUser,
    State(state): State<AppState>,
    AppJson(dto): AppJson<NoteUpdateDTO>,
) -> AppResult<Result<Json<NoteResponseDTO>, StatusCode>> {
    let note_id = Uuid::parse_str(&dto.id)
        .map_err(|_| AppError::validation(&[("id", "must be a valid UUID")]))?;

    let existing: Option<NoteRow> = sqlx::query_as(
        r#"
        SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
        FROM notes n
        JOIN notebooks nb ON n.notebook_id = nb.id
        WHERE n.id = ? AND nb.user_id = ?
        "#,
    )
    .bind(note_id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(mut note) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    if let Some(title) = dto.title {
        note.title = title;
    }
    if let Some(content) = dto.content {
        note.content = Some(content);
    }
    if dto.remove_group == Some(true) {
        note.note_group_id = None;
    } else if let Some(gid) = dto.group_id {
        note.note_group_id = resolve_note_group(&state.pool, note.notebook_id, Some(gid)).await?;
    }

    let now = Utc::now().naive_utc();
    sqlx::query(
        r#"
        UPDATE notes
        SET title = ?, content = ?, note_group_id = ?, updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(&note.title)
    .bind(&note.content)
    .bind(note.note_group_id)
    .bind(now)
    .bind(note_id)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, note.notebook_id).await;
    note.updated_at = Some(now);
    Ok(Ok(Json(NoteResponseDTO::from(&note))))
}

async fn delete_note(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(note_id): AppPath<Uuid>,
) -> AppResult<Result<Json<NoteResponseDTO>, StatusCode>> {
    let existing: Option<NoteRow> = sqlx::query_as(
        r#"
        SELECT n.id, n.notebook_id, n.note_group_id, n.title, n.content, n.created_at, n.updated_at
        FROM notes n
        JOIN notebooks nb ON n.notebook_id = nb.id
        WHERE n.id = ? AND nb.user_id = ?
        "#,
    )
    .bind(note_id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(note) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    sqlx::query("DELETE FROM notes WHERE id = ?")
        .bind(note_id)
        .execute(&state.pool)
        .await?;

    let _ = touch_notebook_last_activity(&state.pool, note.notebook_id).await;
    Ok(Ok(Json(NoteResponseDTO::from(&note))))
}

async fn resolve_note_group(
    pool: &sqlx::MySqlPool,
    notebook_id: Uuid,
    group_id: Option<Uuid>,
) -> AppResult<Option<Uuid>> {
    let Some(gid) = group_id else {
        return Ok(None);
    };
    let found: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM note_groups WHERE id = ? AND notebook_id = ?")
            .bind(gid)
            .bind(notebook_id)
            .fetch_optional(pool)
            .await?;
    Ok(found.map(|(id,)| id))
}
