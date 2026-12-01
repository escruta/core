use crate::auth::{AppJson, AppPath, AuthUser};
use crate::db::{record_id_to_uuid, rid, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    DbNote, NoteCreationDTO, NoteResponseDTO, NoteRow, NoteUpdateDTO, NoteWithContentDTO,
};
use crate::services::{is_user_notebook_owner, touch_notebook_last_activity};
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
    let mut res = match (query.notebook_id, query.group_id) {
        (Some(nb_id), Some(gid)) => {
            state
                .db
                .query(
                    r#"
                    SELECT * FROM notes
                    WHERE notebook = $notebook
                      AND note_group = $group
                      AND notebook.user = $user
                    ORDER BY created_at DESC
                    "#,
                )
                .bind(("notebook", rid("notebooks", nb_id)))
                .bind(("group", rid("note_groups", gid)))
                .bind(("user", rid("users", auth.user_id)))
                .await?
                .check()?
        }
        (Some(nb_id), None) => {
            state
                .db
                .query(
                    r#"
                    SELECT * FROM notes
                    WHERE notebook = $notebook AND notebook.user = $user
                    ORDER BY created_at DESC
                    "#,
                )
                .bind(("notebook", rid("notebooks", nb_id)))
                .bind(("user", rid("users", auth.user_id)))
                .await?
                .check()?
        }
        (None, _) => {
            state
                .db
                .query("SELECT * FROM notes WHERE notebook.user = $user ORDER BY created_at DESC")
                .bind(("user", rid("users", auth.user_id)))
                .await?
                .check()?
        }
    };

    let db_rows: Vec<DbNote> = res.take(0)?;
    let rows: Vec<NoteRow> = db_rows
        .into_iter()
        .map(NoteRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

    Ok(Json(rows.iter().map(NoteResponseDTO::from).collect()))
}

async fn get_note(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(note_id): AppPath<Uuid>,
) -> AppResult<Result<Json<NoteWithContentDTO>, StatusCode>> {
    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE notebook.user = $user")
        .bind(("id", rid("notes", note_id)))
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let row = res
        .take::<Option<DbNote>>(0)?
        .map(NoteRow::try_from)
        .transpose()?;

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

    if !is_user_notebook_owner(&state.db, dto.notebook_id, auth.user_id).await? {
        return Ok(Err(StatusCode::BAD_REQUEST));
    }

    let resolved_group = resolve_note_group(&state.db, dto.notebook_id, dto.group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now();

    state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                notebook: $notebook,
                note_group: $note_group,
                title: $title,
                content: $content,
                created_at: $now,
                updated_at: $now
            } RETURN NONE
            "#,
        )
        .bind(("id", rid("notes", id)))
        .bind(("notebook", rid("notebooks", dto.notebook_id)))
        .bind(("note_group", resolved_group.map(|g| rid("note_groups", g))))
        .bind(("title", dto.title.clone()))
        .bind(("content", dto.content.clone()))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, dto.notebook_id).await;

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

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE notebook.user = $user")
        .bind(("id", rid("notes", note_id)))
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbNote>>(0)?
        .map(NoteRow::try_from)
        .transpose()?;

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
        note.note_group_id = resolve_note_group(&state.db, note.notebook_id, Some(gid)).await?;
    }

    let now = Utc::now();
    state
        .db
        .query(
            r#"
            UPDATE $id
            SET title = $title,
                content = $content,
                note_group = $note_group,
                updated_at = $now
            RETURN NONE
            "#,
        )
        .bind(("id", rid("notes", note_id)))
        .bind(("title", note.title.clone()))
        .bind(("content", note.content.clone()))
        .bind((
            "note_group",
            note.note_group_id.map(|g| rid("note_groups", g)),
        ))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, note.notebook_id).await;
    note.updated_at = Some(now);
    Ok(Ok(Json(NoteResponseDTO::from(&note))))
}

async fn delete_note(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(note_id): AppPath<Uuid>,
) -> AppResult<Result<Json<NoteResponseDTO>, StatusCode>> {
    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE notebook.user = $user")
        .bind(("id", rid("notes", note_id)))
        .bind(("user", rid("users", auth.user_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbNote>>(0)?
        .map(NoteRow::try_from)
        .transpose()?;

    let Some(note) = existing else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    state
        .db
        .query("DELETE $id RETURN NONE")
        .bind(("id", rid("notes", note_id)))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, note.notebook_id).await;
    Ok(Ok(Json(NoteResponseDTO::from(&note))))
}

async fn resolve_note_group(
    db: &Db,
    notebook_id: Uuid,
    group_id: Option<Uuid>,
) -> AppResult<Option<Uuid>> {
    let Some(gid) = group_id else {
        return Ok(None);
    };
    let mut res = db
        .query("SELECT VALUE id FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("note_groups", gid)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let found: Option<RecordId> = res.take(0)?;
    found
        .as_ref()
        .map(record_id_to_uuid)
        .transpose()
        .map_err(Into::into)
}
