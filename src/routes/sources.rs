use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser, ClientMeta};
use crate::error::{AppError, AppResult};
use crate::models::{
    is_valid_https_url, JobStartedResponse, SourceCreationDTO, SourceResponseDTO, SourceRow,
    SourceStatus, SourceSummaryRow, SourceTextCreationDTO, SourceType, SourceUpdateDTO,
    SourceWithContentDTO, SummaryResponse,
};
use crate::services::extractor::is_supported_file_type;
use crate::services::touch_notebook_last_activity;
use crate::state::AppState;
use axum::extract::{Multipart, Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde::Deserialize;
use std::sync::LazyLock;
use uuid::Uuid;

static YOUTUBE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(https?://)?([a-z0-9-]+\.)?(youtube\.com/(watch\?.*v=|embed/|v/|shorts/|live/)|youtu\.be/)[a-zA-Z0-9_-]{11}.*$",
    )
    .unwrap()
});

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/notebooks/{notebookId}/sources",
            get(get_sources)
                .post(create_source_url)
                .put(update_source),
        )
        .route("/notebooks/{notebookId}/sources/upload", post(upload_source))
        .route("/notebooks/{notebookId}/sources/text", post(create_source_text))
        .route(
            "/notebooks/{notebookId}/sources/{sourceId}",
            get(get_source).delete(delete_source),
        )
        .route(
            "/notebooks/{notebookId}/sources/{sourceId}/summary",
            get(get_source_summary)
                .post(generate_source_summary)
                .delete(delete_source_summary),
        )
}

#[derive(Debug, Deserialize)]
struct SourcesQuery {
    #[serde(rename = "groupId")]
    group_id: Option<Uuid>,
}

async fn get_sources(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    Query(query): Query<SourcesQuery>,
) -> AppResult<Json<Vec<SourceResponseDTO>>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let rows: Vec<SourceSummaryRow> = if let Some(gid) = query.group_id {
        sqlx::query_as(
            r#"
            SELECT id, notebook_id, source_group_id, icon, title, is_converted_by_ai,
                   link, status, type, created_at, updated_at
            FROM sources
            WHERE notebook_id = ? AND source_group_id = ?
            ORDER BY created_at DESC
            "#,
        )
        .bind(notebook_id)
        .bind(gid)
        .fetch_all(&state.pool)
        .await?
    } else {
        sqlx::query_as(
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
        .await?
    };

    Ok(Json(rows.iter().map(SourceResponseDTO::from).collect()))
}

async fn get_source(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Result<Json<SourceWithContentDTO>, StatusCode>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let row: Option<SourceRow> = sqlx::query_as(
        r#"
        SELECT id, notebook_id, source_group_id, icon, title, content,
               is_converted_by_ai, summary, status, type, link, created_at, updated_at
        FROM sources
        WHERE id = ? AND notebook_id = ?
        "#,
    )
    .bind(source_id)
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

    match row {
        Some(s) => Ok(Ok(Json(SourceWithContentDTO::from(&s)))),
        None => Ok(Err(StatusCode::NOT_FOUND)),
    }
}

async fn create_source_url(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(dto): AppJson<SourceCreationDTO>,
) -> AppResult<(StatusCode, Json<SourceWithContentDTO>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    if dto.link.trim().is_empty() || !is_valid_https_url(&dto.link) {
        return Err(AppError::validation(&[("link", "must be a valid HTTPS URL")]));
    }

    if YOUTUBE_URL.is_match(dto.link.trim()) {
        return Err(AppError::validation(&[(
            "link",
            "YouTube URLs are not supported",
        )]));
    }

    let source_type = SourceType::Website;
    let group_id = resolve_source_group(&state.pool, notebook_id, dto.group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();

    sqlx::query(
        r#"
        INSERT INTO sources (
            id, notebook_id, source_group_id, icon, title, content,
            is_converted_by_ai, status, type, link, created_at, updated_at
        ) VALUES (?, ?, ?, NULL, ?, '', false, 'PENDING', ?, ?, ?, ?)
        "#,
    )
    .bind(id)
    .bind(notebook_id)
    .bind(group_id)
    .bind(&dto.link)
    .bind(source_type.as_db_str())
    .bind(&dto.link)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
    state.notebook_context.evict();

    state
        .source_jobs
        .start_extract_job(id, notebook_id, None, None)
        .await?;

    let row = SourceRow {
        id,
        notebook_id,
        source_group_id: group_id,
        icon: None,
        title: dto.link.clone(),
        content: String::new(),
        is_converted_by_ai: false,
        summary: None,
        status: SourceStatus::Pending.as_db_str().to_string(),
        r#type: Some(source_type.as_db_str().to_string()),
        link: Some(dto.link),
        created_at: Some(now),
        updated_at: Some(now),
    };
    Ok((StatusCode::CREATED, Json(SourceWithContentDTO::from(&row))))
}

async fn upload_source(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    mut multipart: Multipart,
) -> AppResult<(StatusCode, Json<SourceWithContentDTO>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name: Option<String> = None;
    let mut content_type: Option<String> = None;
    let mut title: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut group_id: Option<Uuid> = None;

    while let Some(field) = multipart.next_field().await.map_err(|e| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            AppError::PayloadTooLarge
        } else {
            AppError::BadRequest(format!("Invalid multipart request: {e}"))
        }
    })? {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                file_name = field.file_name().map(ToString::to_string);
                content_type = field.content_type().map(ToString::to_string);
                let data = field.bytes().await.map_err(|e| {
                    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
                        AppError::PayloadTooLarge
                    } else {
                        AppError::BadRequest(format!("Failed to read uploaded file: {e}"))
                    }
                })?;
                file_bytes = Some(data.to_vec());
            }
            "title" => {
                title = Some(
                    field
                        .text()
                        .await
                        .map_err(|e| AppError::BadRequest(e.to_string()))?,
                );
            }
            "icon" => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                if !text.trim().is_empty() {
                    icon = Some(text);
                }
            }
            "groupId" => {
                let text = field
                    .text()
                    .await
                    .map_err(|e| AppError::BadRequest(e.to_string()))?;
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    group_id = Some(
                        Uuid::parse_str(trimmed)
                            .map_err(|_| AppError::BadRequest("Invalid groupId UUID".to_string()))?,
                    );
                }
            }
            _ => {}
        }
    }

    let bytes = file_bytes
        .filter(|b| !b.is_empty())
        .ok_or_else(|| AppError::BadRequest("File cannot be empty".to_string()))?;

    let clean_title = title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(ToString::to_string)
        .ok_or_else(|| AppError::BadRequest("Title cannot be empty".to_string()))?;

    if !is_supported_file_type(content_type.as_deref(), file_name.as_deref()) {
        return Err(AppError::BadRequest(format!(
            "Unsupported file type: {}",
            file_name
                .as_deref()
                .or(content_type.as_deref())
                .unwrap_or("unknown")
        )));
    }

    tokio::fs::create_dir_all(&state.config.uploads_dir)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Failed to create upload dir: {e}")))?;

    let temp_path = state
        .config
        .uploads_dir
        .join(format!("upload-{}.bin", Uuid::new_v4()));
    tokio::fs::write(&temp_path, &bytes)
        .await
        .map_err(|e| AppError::Internal(anyhow::anyhow!("Failed to store file: {e}")))?;

    let resolved_group = resolve_source_group(&state.pool, notebook_id, group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();

    sqlx::query(
        r#"
        INSERT INTO sources (
            id, notebook_id, source_group_id, icon, title, content,
            is_converted_by_ai, status, type, link, created_at, updated_at
        ) VALUES (?, ?, ?, ?, ?, '', false, 'PENDING', 'FILE', NULL, ?, ?)
        "#,
    )
    .bind(id)
    .bind(notebook_id)
    .bind(resolved_group)
    .bind(&icon)
    .bind(&clean_title)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
    state.notebook_context.evict();

    state
        .source_jobs
        .start_extract_job(
            id,
            notebook_id,
            Some(temp_path.to_string_lossy().to_string()),
            file_name,
        )
        .await?;

    let row = SourceRow {
        id,
        notebook_id,
        source_group_id: resolved_group,
        icon,
        title: clean_title,
        content: String::new(),
        is_converted_by_ai: false,
        summary: None,
        status: SourceStatus::Pending.as_db_str().to_string(),
        r#type: Some(SourceType::File.as_db_str().to_string()),
        link: None,
        created_at: Some(now),
        updated_at: Some(now),
    };
    Ok((StatusCode::CREATED, Json(SourceWithContentDTO::from(&row))))
}

async fn create_source_text(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(dto): AppJson<SourceTextCreationDTO>,
) -> AppResult<(StatusCode, Json<SourceWithContentDTO>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let mut errs = Vec::new();
    if dto.title.trim().is_empty() {
        errs.push(("title", "must not be blank"));
    }
    if dto.content.trim().is_empty() {
        errs.push(("content", "must not be blank"));
    }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    let resolved_group = resolve_source_group(&state.pool, notebook_id, dto.group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now().naive_utc();

    sqlx::query(
        r#"
        INSERT INTO sources (
            id, notebook_id, source_group_id, icon, title, content,
            is_converted_by_ai, status, type, link, created_at, updated_at
        ) VALUES (?, ?, ?, ?, ?, ?, false, 'PENDING', 'TEXT', NULL, ?, ?)
        "#,
    )
    .bind(id)
    .bind(notebook_id)
    .bind(resolved_group)
    .bind(&dto.icon)
    .bind(&dto.title)
    .bind(&dto.content)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
    state.notebook_context.evict();

    state
        .source_jobs
        .start_extract_job(id, notebook_id, None, None)
        .await?;

    let row = SourceRow {
        id,
        notebook_id,
        source_group_id: resolved_group,
        icon: dto.icon,
        title: dto.title,
        content: dto.content,
        is_converted_by_ai: false,
        summary: None,
        status: SourceStatus::Pending.as_db_str().to_string(),
        r#type: Some(SourceType::Text.as_db_str().to_string()),
        link: None,
        created_at: Some(now),
        updated_at: Some(now),
    };
    Ok((StatusCode::CREATED, Json(SourceWithContentDTO::from(&row))))
}

async fn update_source(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(dto): AppJson<SourceUpdateDTO>,
) -> AppResult<Json<SourceResponseDTO>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let source_id = Uuid::parse_str(&dto.id)
        .map_err(|_| AppError::validation(&[("id", "must be a valid UUID")]))?;

    let existing: Option<SourceRow> = sqlx::query_as(
        r#"
        SELECT id, notebook_id, source_group_id, icon, title, content,
               is_converted_by_ai, summary, status, type, link, created_at, updated_at
        FROM sources
        WHERE id = ? AND notebook_id = ?
        "#,
    )
    .bind(source_id)
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(mut source) = existing else {
        return Err(AppError::Forbidden(Some(
            "User cannot update this source.".to_string(),
        )));
    };

    if let Some(icon) = dto.icon {
        source.icon = Some(icon);
    }
    if let Some(title) = dto.title {
        source.title = title;
    }
    if dto.remove_group == Some(true) {
        source.source_group_id = None;
    } else if let Some(gid) = dto.group_id {
        source.source_group_id = resolve_source_group(&state.pool, notebook_id, Some(gid)).await?;
    }

    let now = Utc::now().naive_utc();
    sqlx::query(
        r#"
        UPDATE sources
        SET icon = ?, title = ?, source_group_id = ?, updated_at = ?
        WHERE id = ?
        "#,
    )
    .bind(&source.icon)
    .bind(&source.title)
    .bind(source.source_group_id)
    .bind(now)
    .bind(source_id)
    .execute(&state.pool)
    .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
    source.updated_at = Some(now);
    Ok(Json(SourceResponseDTO::from(&source)))
}

async fn delete_source(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Json<SourceResponseDTO>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let existing: Option<SourceSummaryRow> = sqlx::query_as(
        r#"
        SELECT id, notebook_id, source_group_id, icon, title, is_converted_by_ai,
               link, status, type, created_at, updated_at
        FROM sources
        WHERE id = ? AND notebook_id = ?
        "#,
    )
    .bind(source_id)
    .bind(notebook_id)
    .fetch_optional(&state.pool)
    .await?;

    let Some(source) = existing else {
        return Err(AppError::Forbidden(Some(
            "User cannot delete this source.".to_string(),
        )));
    };

    sqlx::query("DELETE FROM sources WHERE id = ?")
        .bind(source_id)
        .execute(&state.pool)
        .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
    state.notebook_context.evict();

    Ok(Json(SourceResponseDTO::from(&source)))
}

async fn generate_source_summary(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<(StatusCode, Json<JobStartedResponse>)> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let exists: (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM sources WHERE id = ? AND notebook_id = ?")
            .bind(source_id)
            .bind(notebook_id)
            .fetch_one(&state.pool)
            .await?;

    if exists.0 == 0 {
        return Err(AppError::NotFound(Some(format!(
            "Source not found with id: {source_id}"
        ))));
    }

    sqlx::query("UPDATE sources SET summary = NULL, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(source_id)
        .execute(&state.pool)
        .await?;

    let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
    let job_id = state
        .source_jobs
        .start_source_summary_job(source_id, notebook_id)
        .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(JobStartedResponse::simple(
            job_id,
            "Summary generation started. It will be published via SSE when ready.",
        )),
    ))
}

async fn get_source_summary(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Json<SummaryResponse>> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let summary: Option<(Option<String>,)> =
        sqlx::query_as("SELECT summary FROM sources WHERE id = ? AND notebook_id = ?")
            .bind(source_id)
            .bind(notebook_id)
            .fetch_optional(&state.pool)
            .await?;

    Ok(Json(SummaryResponse {
        summary: summary.and_then(|(s,)| s).unwrap_or_default(),
    }))
}

async fn delete_source_summary(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.pool, notebook_id, auth.user_id).await?;

    let res = sqlx::query(
        "UPDATE sources SET summary = NULL, updated_at = CURRENT_TIMESTAMP WHERE id = ? AND notebook_id = ?",
    )
    .bind(source_id)
    .bind(notebook_id)
    .execute(&state.pool)
    .await?;

    if res.rows_affected() == 0 {
        Ok(StatusCode::NOT_FOUND)
    } else {
        let _ = touch_notebook_last_activity(&state.pool, notebook_id).await;
        Ok(StatusCode::NO_CONTENT)
    }
}

async fn resolve_source_group(
    pool: &sqlx::MySqlPool,
    notebook_id: Uuid,
    group_id: Option<Uuid>,
) -> AppResult<Option<Uuid>> {
    let Some(gid) = group_id else {
        return Ok(None);
    };
    let found: Option<(Uuid,)> =
        sqlx::query_as("SELECT id FROM source_groups WHERE id = ? AND notebook_id = ?")
            .bind(gid)
            .bind(notebook_id)
            .fetch_optional(pool)
            .await?;
    Ok(found.map(|(id,)| id))
}
