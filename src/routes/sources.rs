use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser, ClientMeta};
use crate::db::{record_id_to_uuid, rid, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    is_valid_http_url, DbSource, DbSourceSummary, JobStartedResponse, SourceCreationDTO,
    SourceResponseDTO, SourceRow, SourceStatus, SourceSummaryRow, SourceTextCreationDTO,
    SourceType, SourceUpdateDTO, SourceWithContentDTO, SummaryResponse,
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
use surrealdb::types::RecordId;
use uuid::Uuid;

static YOUTUBE_URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^(https?://)?([a-z0-9-]+\.)?(youtube\.com/(watch\?.*v=|embed/|v/|shorts/|live/)|youtu\.be/)[a-zA-Z0-9_-]{11}.*$",
    )
    .unwrap()
});

pub(crate) fn is_supported_source_url(link: &str) -> bool {
    let trimmed = link.trim();
    is_valid_http_url(trimmed) && !YOUTUBE_URL.is_match(trimmed)
}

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = if let Some(gid) = query.group_id {
        state
            .db
            .query(
                r#"
                SELECT id, notebook, source_group, icon, title, is_converted_by_ai,
                       link, status, source_type, created_at, updated_at
                FROM sources
                WHERE notebook = $notebook AND source_group = $group
                ORDER BY created_at DESC
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("group", rid("source_groups", gid)))
            .await?
            .check()?
    } else {
        state
            .db
            .query(
                r#"
                SELECT id, notebook, source_group, icon, title, is_converted_by_ai,
                       link, status, source_type, created_at, updated_at
                FROM sources
                WHERE notebook = $notebook
                ORDER BY created_at DESC
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .await?
            .check()?
    };

    let db_rows: Vec<DbSourceSummary> = res.take(0)?;
    let rows: Vec<SourceSummaryRow> = db_rows
        .into_iter()
        .map(SourceSummaryRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

    Ok(Json(rows.iter().map(SourceResponseDTO::from).collect()))
}

async fn get_source(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Result<Json<SourceWithContentDTO>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("sources", source_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let row = res
        .take::<Option<DbSource>>(0)?
        .map(SourceRow::try_from)
        .transpose()?;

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let link = dto.link.trim().to_string();
    if link.is_empty() || !is_valid_http_url(&link) {
        return Err(AppError::validation(&[("link", "must be a valid web URL")]));
    }

    if YOUTUBE_URL.is_match(&link) {
        return Err(AppError::validation(&[(
            "link",
            "YouTube URLs are not supported",
        )]));
    }

    let source_type = SourceType::Website;
    let group_id = resolve_source_group(&state.db, notebook_id, dto.group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now();

    state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                notebook: $notebook,
                source_group: $source_group,
                icon: NONE,
                title: $title,
                content: '',
                is_converted_by_ai: false,
                status: 'PENDING',
                source_type: $source_type,
                link: $link,
                created_at: $now,
                updated_at: $now
            } RETURN NONE
            "#,
        )
        .bind(("id", rid("sources", id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .bind(("source_group", group_id.map(|g| rid("source_groups", g))))
        .bind(("title", link.clone()))
        .bind(("source_type", Some(source_type.as_db_str().to_string())))
        .bind(("link", Some(link.clone())))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
    state.notebook_context.evict(notebook_id).await;

    if let Err(err) = state
        .source_jobs
        .start_extract_job(id, notebook_id, None, None)
        .await
    {
        let _ = state
            .db
            .query("DELETE $id RETURN NONE")
            .bind(("id", rid("sources", id)))
            .await;
        return Err(err);
    }

    let row = SourceRow {
        id,
        notebook_id,
        source_group_id: group_id,
        icon: None,
        title: link.clone(),
        content: String::new(),
        is_converted_by_ai: false,
        summary: None,
        status: SourceStatus::Pending.as_db_str().to_string(),
        r#type: Some(source_type.as_db_str().to_string()),
        link: Some(link),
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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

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

    let resolved_group = resolve_source_group(&state.db, notebook_id, group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now();
    let storage_key = format!("uploads/{notebook_id}/{id}/{}.bin", Uuid::new_v4());

    state
        .blob_storage
        .put(
            &storage_key,
            bytes::Bytes::from(bytes),
            content_type.as_deref(),
        )
        .await?;

    let create_and_enqueue: AppResult<()> = async {
        state
            .db
            .query(
                r#"
                CREATE $id CONTENT {
                    notebook: $notebook,
                    source_group: $source_group,
                    icon: $icon,
                    title: $title,
                    content: '',
                    is_converted_by_ai: false,
                    status: 'PENDING',
                    source_type: 'FILE',
                    link: NONE,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("sources", id)))
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind((
                "source_group",
                resolved_group.map(|g| rid("source_groups", g)),
            ))
            .bind(("icon", icon.clone()))
            .bind(("title", clean_title.clone()))
            .bind(("now", now))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
        state.notebook_context.evict(notebook_id).await;

        state
            .source_jobs
            .start_extract_job(id, notebook_id, Some(storage_key.clone()), file_name)
            .await?;
        Ok(())
    }
    .await;

    if let Err(err) = create_and_enqueue {
        let _ = state.blob_storage.delete(&storage_key).await;
        let _ = state
            .db
            .query("DELETE $id RETURN NONE")
            .bind(("id", rid("sources", id)))
            .await;
        return Err(err);
    }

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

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

    let resolved_group = resolve_source_group(&state.db, notebook_id, dto.group_id).await?;
    let id = Uuid::now_v7();
    let now = Utc::now();

    state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                notebook: $notebook,
                source_group: $source_group,
                icon: $icon,
                title: $title,
                content: $content,
                is_converted_by_ai: false,
                status: 'PENDING',
                source_type: 'TEXT',
                link: NONE,
                created_at: $now,
                updated_at: $now
            } RETURN NONE
            "#,
        )
        .bind(("id", rid("sources", id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .bind((
            "source_group",
            resolved_group.map(|g| rid("source_groups", g)),
        ))
        .bind(("icon", dto.icon.clone()))
        .bind(("title", dto.title.clone()))
        .bind(("content", dto.content.clone()))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
    state.notebook_context.evict(notebook_id).await;

    if let Err(err) = state
        .source_jobs
        .start_extract_job(id, notebook_id, None, None)
        .await
    {
        let _ = state
            .db
            .query("DELETE $id RETURN NONE")
            .bind(("id", rid("sources", id)))
            .await;
        return Err(err);
    }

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
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let source_id = Uuid::parse_str(&dto.id)
        .map_err(|_| AppError::validation(&[("id", "must be a valid UUID")]))?;

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("sources", source_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbSource>>(0)?
        .map(SourceRow::try_from)
        .transpose()?;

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
        source.source_group_id = resolve_source_group(&state.db, notebook_id, Some(gid)).await?;
    }

    let now = Utc::now();
    state
        .db
        .query(
            r#"
            UPDATE $id
            SET icon = $icon,
                title = $title,
                source_group = $source_group,
                updated_at = $now
            RETURN NONE
            "#,
        )
        .bind(("id", rid("sources", source_id)))
        .bind(("icon", source.icon.clone()))
        .bind(("title", source.title.clone()))
        .bind((
            "source_group",
            source.source_group_id.map(|g| rid("source_groups", g)),
        ))
        .bind(("now", now))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
    source.updated_at = Some(now);
    Ok(Json(SourceResponseDTO::from(&source)))
}

async fn delete_source(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Json<SourceResponseDTO>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query(
            r#"
            SELECT id, notebook, source_group, icon, title, is_converted_by_ai,
                   link, status, source_type, created_at, updated_at
            FROM ONLY $id
            WHERE notebook = $notebook
            "#,
        )
        .bind(("id", rid("sources", source_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let existing = res
        .take::<Option<DbSourceSummary>>(0)?
        .map(SourceSummaryRow::try_from)
        .transpose()?;

    let Some(source) = existing else {
        return Err(AppError::Forbidden(Some(
            "User cannot delete this source.".to_string(),
        )));
    };

    state
        .db
        .query("DELETE $id RETURN NONE")
        .bind(("id", rid("sources", source_id)))
        .await?
        .check()?;

    if let Err(err) = state.graph_rag.cleanup_orphaned_entities(notebook_id).await {
        tracing::warn!(
            "Failed to clean up orphaned KG entities after deleting source {}: {}",
            source_id,
            err
        );
    }

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
    state.notebook_context.evict(notebook_id).await;

    Ok(Json(SourceResponseDTO::from(&source)))
}

async fn generate_source_summary(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<(StatusCode, Json<JobStartedResponse>)> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let mut check_res = state
        .db
        .query("SELECT VALUE id FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("sources", source_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let found: Option<RecordId> = check_res.take(0)?;

    if found.is_none() {
        return Err(AppError::NotFound(Some(format!(
            "Source not found with id: {source_id}"
        ))));
    }

    state
        .db
        .query("UPDATE $id SET summary = NONE, updated_at = time::now() RETURN NONE")
        .bind(("id", rid("sources", source_id)))
        .await?
        .check()?;

    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
    let job_id = state
        .source_jobs
        .start_source_summary_job(source_id, notebook_id)
        .await?;

    Ok((
        StatusCode::ACCEPTED,
        Json(JobStartedResponse::simple(
            job_id,
            "Summary generation started. It will be published in real time when ready.",
        )),
    ))
}

async fn get_source_summary(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<Json<SummaryResponse>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("SELECT VALUE summary FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("sources", source_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let summary: Option<String> = res.take(0)?;

    Ok(Json(SummaryResponse {
        summary: summary.unwrap_or_default(),
    }))
}

async fn delete_source_summary(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath((notebook_id, source_id)): AppPath<(Uuid, Uuid)>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query(
            "UPDATE $id SET summary = NONE, updated_at = time::now() WHERE notebook = $notebook RETURN VALUE id",
        )
        .bind(("id", rid("sources", source_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let updated: Vec<RecordId> = res.take(0)?;

    if updated.is_empty() {
        Ok(StatusCode::NOT_FOUND)
    } else {
        let _ = touch_notebook_last_activity(&state.db, notebook_id).await;
        Ok(StatusCode::NO_CONTENT)
    }
}

async fn resolve_source_group(
    db: &Db,
    notebook_id: Uuid,
    group_id: Option<Uuid>,
) -> AppResult<Option<Uuid>> {
    let Some(gid) = group_id else {
        return Ok(None);
    };
    let mut res = db
        .query("SELECT VALUE id FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid("source_groups", gid)))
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
