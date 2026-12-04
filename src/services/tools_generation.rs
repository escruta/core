use crate::db::{json_to_surreal_value, record_id_to_uuid, rid, take_count, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    DbGenerationJob, DbSource, DbSourceChunk, DetailLevel, Difficulty, FlashcardsResponse,
    GenerationJobResponse, GenerationJobRow, GenerationOptions, GenerationRequest, JobStatus,
    JobType, MindMapBranch, MindMapResponse, QuestionnaireResponse, SourceChunkRow, SourceRow,
    StudyGuideResponse, VALID_QUESTION_TYPES, VALID_STUDY_GUIDE_SECTIONS,
};
use crate::services::ai::{complete_structured, AiProvider};
use crate::services::is_user_notebook_owner;
use crate::services::learning_memory::LearningMemoryService;
use crate::services::notebook_context::{NotebookContextService, DEFAULT_QUERY};
use crate::services::queue::{JobExecutionOutcome, JobQueue, QueueJobKind, QueueJobMessage};
use crate::services::realtime::RealtimeService;
use crate::services::retrieval::RetrievalService;
use crate::services::source_jobs::is_retryable_job_error;
use crate::services::touch_notebook_last_activity;
use axum::http::StatusCode;
use chrono::{Duration as ChronoDuration, Utc};
use regex::Regex;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use surrealdb::types::{RecordId, SurrealValue};
use uuid::Uuid;

const MAX_ACTIVE_JOBS_PER_NOTEBOOK: i64 = 8;
const MAX_CONTEXT_CHARS: usize = 60_000;
const STALE_JOB_MINUTES: i64 = 15;

static SURROUNDING_QUOTES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^["']|["']$"#).unwrap());
static MULTI_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

const STUDY_GUIDE_SCHEMA: &str = r#"{
  "title": "string",
  "overview": "string",
  "keyConcepts": [{"term": "string", "definition": "string"}],
  "importantDetails": ["string"],
  "connections": ["string"],
  "reviewQuestions": ["string"]
}"#;

const FLASHCARDS_SCHEMA: &str = r#"{
  "title": "string",
  "flashcards": [{"front": "string", "back": "string"}]
}"#;

const QUESTIONNAIRE_SCHEMA: &str = r#"{
  "title": "string",
  "questions": [{
    "type": "multiple_choice | true_false | short_answer",
    "question": "string",
    "options": ["string", "string", "string", "string"] | null,
    "correctAnswerIndex": 0 | null,
    "correctAnswerBoolean": true | null,
    "sampleAnswer": "string" | null,
    "explanation": "string"
  }]
}"#;

const MIND_MAP_SCHEMA: &str = r#"{
  "central": "string",
  "description": "string",
  "branches": [{
    "label": "string",
    "description": "string",
    "children": []
  }]
}"#;

struct GeneratedArtifact {
    json_result: String,
    suggested_title: Option<String>,
}

#[derive(Clone)]
pub struct ToolsGenerationService {
    db: Db,
    job_queue: Arc<dyn JobQueue>,
    retrieval: RetrievalService,
    notebook_context: NotebookContextService,
    learning_memory: LearningMemoryService,
    realtime: RealtimeService,
    ai: Arc<dyn AiProvider>,
}

impl ToolsGenerationService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Db,
        job_queue: Arc<dyn JobQueue>,
        retrieval: RetrievalService,
        notebook_context: NotebookContextService,
        learning_memory: LearningMemoryService,
        realtime: RealtimeService,
        ai: Arc<dyn AiProvider>,
    ) -> Self {
        Self {
            db,
            job_queue,
            retrieval,
            notebook_context,
            learning_memory,
            realtime,
            ai,
        }
    }

    pub async fn create_and_dispatch_job(
        &self,
        notebook_id: Uuid,
        user_id: Uuid,
        request: &GenerationRequest,
    ) -> AppResult<GenerationJobRow> {
        if !is_user_notebook_owner(&self.db, notebook_id, user_id).await? {
            return Err(AppError::status(StatusCode::NOT_FOUND, "Notebook not found"));
        }

        let ready_source_ids = self.find_ready_source_ids(notebook_id).await?;
        if ready_source_ids.is_empty() {
            return Err(AppError::status(
                StatusCode::BAD_REQUEST,
                "No ready sources available in this notebook",
            ));
        }

        let mut active_res = self
            .db
            .query(
                r#"
                SELECT count() FROM generation_jobs
                WHERE notebook = $notebook
                  AND user = $user
                  AND status IN ['PENDING', 'PROCESSING']
                GROUP ALL
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("user", rid("users", user_id)))
            .await?
            .check()?;
        let active_count = take_count(&mut active_res, 0)?;

        if active_count >= MAX_ACTIVE_JOBS_PER_NOTEBOOK {
            return Err(AppError::status(
                StatusCode::CONFLICT,
                "Too many tool generations are currently running in this notebook",
            ));
        }

        let normalized_options = GenerationOptions::normalize_for(
            request.job_type,
            request.options.as_ref(),
            &ready_source_ids,
        )?;

        let has_custom_title = request
            .title
            .as_deref()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false);
        let initial_title = if has_custom_title {
            normalize_title(request.title.as_deref(), request.job_type.default_title())
        } else {
            build_initial_title(request.job_type, &normalized_options)
        };

        let options_val = serde_json::to_value(&normalized_options)
            .ok()
            .map(json_to_surreal_value);
        let job_id = Uuid::now_v7();
        let now = Utc::now();

        let mut create_res = self
            .db
            .query(
                r#"
                CREATE ONLY $id CONTENT {
                    notebook: $notebook,
                    user: $user,
                    job_type: $job_type,
                    title: $title,
                    has_custom_title: $has_custom_title,
                    status: 'PENDING',
                    options: $options,
                    version: 0,
                    created_at: $now,
                    updated_at: $now
                } RETURN AFTER
                "#,
            )
            .bind(("id", rid("generation_jobs", job_id)))
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("user", rid("users", user_id)))
            .bind(("job_type", request.job_type.as_db_str().to_string()))
            .bind(("title", initial_title))
            .bind(("has_custom_title", has_custom_title))
            .bind(("options", options_val))
            .bind(("now", now))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&self.db, notebook_id).await;

        let saved = create_res
            .take::<Option<DbGenerationJob>>(0)?
            .map(GenerationJobRow::try_from)
            .transpose()?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Failed to load created job")))?;

        self.publish_event(&saved, user_id, notebook_id).await;
        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Tool,
                job_id,
            })
            .await?;
        Ok(saved)
    }

    pub async fn retry_job(
        &self,
        notebook_id: Uuid,
        job_id: Uuid,
        user_id: Uuid,
        override_options: Option<&GenerationOptions>,
    ) -> AppResult<GenerationJobRow> {
        let job = self
            .get_job(notebook_id, job_id, user_id)
            .await?
            .ok_or_else(|| AppError::status(StatusCode::NOT_FOUND, "Generation job not found"))?;

        let status = JobStatus::from_db_str(&job.status);
        if status == JobStatus::Pending || status == JobStatus::Processing {
            return Err(AppError::status(
                StatusCode::CONFLICT,
                "This generation is already in progress",
            ));
        }

        let ready_source_ids = self.find_ready_source_ids(notebook_id).await?;
        if ready_source_ids.is_empty() {
            return Err(AppError::status(
                StatusCode::BAD_REQUEST,
                "No ready sources available in this notebook",
            ));
        }

        let job_type = JobType::from_db_str(&job.r#type).unwrap_or(JobType::StudyGuide);
        let existing_opts = deserialize_options(job.options.as_deref());
        let base_opts = override_options.or(existing_opts.as_ref());
        let normalized = GenerationOptions::normalize_for(job_type, base_opts, &ready_source_ids)?;
        let options_val = serde_json::to_value(&normalized)
            .ok()
            .map(json_to_surreal_value);
        let now = Utc::now();

        let mut res = self
            .db
            .query(
                r#"
                UPDATE ONLY $id
                SET status = 'PENDING',
                    result = NONE,
                    error_message = NONE,
                    completed_at = NONE,
                    options = $options,
                    updated_at = $now,
                    version = version + 1
                RETURN AFTER
                "#,
            )
            .bind(("id", rid("generation_jobs", job_id)))
            .bind(("options", options_val))
            .bind(("now", now))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&self.db, notebook_id).await;

        let saved = res
            .take::<Option<DbGenerationJob>>(0)?
            .map(GenerationJobRow::try_from)
            .transpose()?
            .ok_or_else(|| AppError::status(StatusCode::NOT_FOUND, "Generation job not found"))?;

        self.publish_event(&saved, user_id, notebook_id).await;
        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Tool,
                job_id,
            })
            .await?;
        Ok(saved)
    }

    pub async fn rename_job(
        &self,
        notebook_id: Uuid,
        job_id: Uuid,
        user_id: Uuid,
        title: &str,
    ) -> AppResult<Option<GenerationJobRow>> {
        let Some(job) = self.get_job(notebook_id, job_id, user_id).await? else {
            return Ok(None);
        };
        let job_type = JobType::from_db_str(&job.r#type).unwrap_or(JobType::StudyGuide);
        let normalized = normalize_title(Some(title), job_type.default_title());
        let now = Utc::now();

        let mut res = self
            .db
            .query(
                r#"
                UPDATE ONLY $id
                SET title = $title,
                    has_custom_title = true,
                    updated_at = $now,
                    version = version + 1
                RETURN AFTER
                "#,
            )
            .bind(("id", rid("generation_jobs", job_id)))
            .bind(("title", normalized))
            .bind(("now", now))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&self.db, notebook_id).await;

        let saved = res
            .take::<Option<DbGenerationJob>>(0)?
            .map(GenerationJobRow::try_from)
            .transpose()?;
        if let Some(ref s) = saved {
            self.publish_event(s, user_id, notebook_id).await;
        }
        Ok(saved)
    }

    pub async fn delete_job(
        &self,
        notebook_id: Uuid,
        job_id: Uuid,
        user_id: Uuid,
    ) -> AppResult<bool> {
        let Some(job) = self.get_job(notebook_id, job_id, user_id).await? else {
            return Ok(false);
        };
        self.db
            .query("DELETE $id RETURN NONE")
            .bind(("id", rid("generation_jobs", job_id)))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&self.db, notebook_id).await;
        self.publish_deleted_event(job_id, &job.r#type, user_id, notebook_id)
            .await;
        Ok(true)
    }

    pub async fn get_job(
        &self,
        notebook_id: Uuid,
        job_id: Uuid,
        user_id: Uuid,
    ) -> AppResult<Option<GenerationJobRow>> {
        let mut res = self
            .db
            .query("SELECT * FROM ONLY $id WHERE notebook = $notebook AND user = $user")
            .bind(("id", rid("generation_jobs", job_id)))
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("user", rid("users", user_id)))
            .await?
            .check()?;
        let row: Option<DbGenerationJob> = res.take(0)?;
        row.map(GenerationJobRow::try_from).transpose()
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_jobs_for_notebook(
        &self,
        notebook_id: Uuid,
        user_id: Uuid,
        job_type: Option<JobType>,
        search: Option<&str>,
        sort: &str,
        limit: i64,
        offset: i64,
    ) -> AppResult<Vec<GenerationJobRow>> {
        let bounded_limit = limit.clamp(1, 100);
        let bounded_offset = offset.max(0);
        let term = search.map(str::trim).filter(|s| !s.is_empty());

        let order_clause = match sort {
            "Oldest" => "created_at ASC",
            "Alphabetical" => "title ASC",
            "Reverse Alphabetical" => "title DESC",
            _ => "created_at DESC",
        };

        let mut where_parts = vec!["notebook = $notebook", "user = $user"];
        if job_type.is_some() {
            where_parts.push("job_type = $job_type");
        }
        if term.is_some() {
            where_parts.push("string::contains(string::lowercase(title), $lower_term)");
        }

        let sql = format!(
            "SELECT * FROM generation_jobs WHERE {} ORDER BY {} LIMIT $limit START $offset",
            where_parts.join(" AND "),
            order_clause
        );

        let mut q = self
            .db
            .query(sql)
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("user", rid("users", user_id)))
            .bind(("limit", bounded_limit))
            .bind(("offset", bounded_offset));
        if let Some(jt) = job_type {
            q = q.bind(("job_type", jt.as_db_str().to_string()));
        }
        if let Some(t) = term {
            q = q.bind(("lower_term", t.to_lowercase()));
        }

        let mut res = q.await?.check()?;
        let rows: Vec<DbGenerationJob> = res.take(0)?;
        rows.into_iter().map(GenerationJobRow::try_from).collect()
    }

    pub async fn get_active_jobs(
        &self,
        notebook_id: Uuid,
        user_id: Uuid,
        job_type: JobType,
    ) -> AppResult<Vec<GenerationJobRow>> {
        let mut res = self
            .db
            .query(
                r#"
                SELECT * FROM generation_jobs
                WHERE notebook = $notebook
                  AND user = $user
                  AND job_type = $job_type
                  AND status IN ['PENDING', 'PROCESSING']
                ORDER BY created_at DESC
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("user", rid("users", user_id)))
            .bind(("job_type", job_type.as_db_str().to_string()))
            .await?
            .check()?;
        let rows: Vec<DbGenerationJob> = res.take(0)?;
        rows.into_iter().map(GenerationJobRow::try_from).collect()
    }

    pub async fn get_latest_completed_job(
        &self,
        notebook_id: Uuid,
        user_id: Uuid,
        job_type: JobType,
    ) -> AppResult<Option<GenerationJobRow>> {
        let mut res = self
            .db
            .query(
                r#"
                SELECT * FROM generation_jobs
                WHERE notebook = $notebook
                  AND user = $user
                  AND job_type = $job_type
                  AND status = 'COMPLETED'
                ORDER BY created_at DESC
                LIMIT 1
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .bind(("user", rid("users", user_id)))
            .bind(("job_type", job_type.as_db_str().to_string()))
            .await?
            .check()?;
        let rows: Vec<DbGenerationJob> = res.take(0)?;
        rows.into_iter()
            .next()
            .map(GenerationJobRow::try_from)
            .transpose()
    }

    pub fn to_response(job: &GenerationJobRow) -> GenerationJobResponse {
        GenerationJobResponse::from_row(job, deserialize_options(job.options.as_deref()))
    }

    /// Executes a single queued tool generation job idempotently.
    /// Invoked by `POST /internal/jobs/tool/{jobId}` from the Cloudflare Queue consumer.
    pub async fn process_job(
        &self,
        job_id: Uuid,
        attempt: u32,
        is_final_attempt: bool,
    ) -> JobExecutionOutcome {
        let stale_before = Utc::now() - ChronoDuration::minutes(STALE_JOB_MINUTES);
        let claim_sql = if attempt > 1 {
            r#"
            UPDATE ONLY $id
            SET status = 'PROCESSING', updated_at = time::now()
            WHERE status IN ['PENDING', 'PROCESSING']
            RETURN AFTER
            "#
        } else {
            r#"
            UPDATE ONLY $id
            SET status = 'PROCESSING', updated_at = time::now()
            WHERE status = 'PENDING'
               OR (status = 'PROCESSING' AND updated_at < $stale_before)
            RETURN AFTER
            "#
        };
        let claim_res = self
            .db
            .query(claim_sql)
            .bind(("id", rid("generation_jobs", job_id)))
            .bind(("stale_before", stale_before))
            .await
            .and_then(|r| r.check());

        let claimed: Option<GenerationJobRow> = match claim_res {
            Ok(mut res) => res
                .take::<Option<DbGenerationJob>>(0)
                .ok()
                .flatten()
                .and_then(|r| GenerationJobRow::try_from(r).ok()),
            Err(err) => {
                tracing::warn!("Transient DB error claiming tool job {}: {}", job_id, err);
                return JobExecutionOutcome::Retry(err.to_string());
            }
        };

        let Some(mut job) = claimed else {
            let current_status = self
                .db
                .query("SELECT VALUE status FROM ONLY $id")
                .bind(("id", rid("generation_jobs", job_id)))
                .await
                .ok()
                .and_then(|r| r.check().ok())
                .and_then(|mut r| r.take::<Option<String>>(0).ok())
                .flatten();
            if current_status.as_deref() == Some("PROCESSING") {
                return JobExecutionOutcome::Retry(
                    "Tool generation job is currently being processed".to_string(),
                );
            }
            return JobExecutionOutcome::Ack;
        };

        let user_id = job.user_id;
        let notebook_id = job.notebook_id;
        self.publish_event(&job, user_id, notebook_id).await;

        match self.generate_content(&job, notebook_id).await {
            Ok(artifact) => {
                let final_title = if !job.has_custom_title {
                    if let Some(suggested) = artifact
                        .suggested_title
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                    {
                        normalize_title(Some(suggested), &job.title)
                    } else {
                        job.title.clone()
                    }
                } else {
                    job.title.clone()
                };

                let now = Utc::now();
                let result_val = serde_json::from_str::<serde_json::Value>(&artifact.json_result)
                    .ok()
                    .map(json_to_surreal_value);
                let _ = self
                    .db
                    .query(
                        r#"
                        UPDATE $id
                        SET title = $title,
                            status = 'COMPLETED',
                            result = $result,
                            error_message = NONE,
                            completed_at = $now,
                            updated_at = $now,
                            version = version + 1
                        RETURN NONE
                        "#,
                    )
                    .bind(("id", rid("generation_jobs", job.id)))
                    .bind(("title", final_title.clone()))
                    .bind(("result", result_val))
                    .bind(("now", now))
                    .await;

                job.title = final_title;
                job.status = JobStatus::Completed.as_db_str().to_string();
                job.result = Some(artifact.json_result);
                job.error_message = None;
                job.completed_at = Some(now);
                job.updated_at = Some(now);

                let _ = touch_notebook_last_activity(&self.db, notebook_id).await;
                self.publish_event(&job, user_id, notebook_id).await;
                JobExecutionOutcome::Ack
            }
            Err(err) if !is_final_attempt && is_retryable_job_error(&err) => {
                let msg = err.to_string();
                tracing::warn!(
                    "Retryable error in tool job {} ({}): {}; requeuing",
                    job_id,
                    job.r#type,
                    msg
                );
                let _ = self
                    .db
                    .query(
                        "UPDATE $id SET status = 'PENDING', updated_at = time::now() RETURN NONE",
                    )
                    .bind(("id", rid("generation_jobs", job.id)))
                    .await;
                JobExecutionOutcome::Retry(msg)
            }
            Err(err) => {
                let msg = err.to_string();
                let msg = if msg.is_empty() {
                    "Generation failed".to_string()
                } else {
                    msg
                };
                tracing::error!(
                    "Tool generation job {} ({}) failed: {}",
                    job_id,
                    job.r#type,
                    msg
                );
                self.mark_job_failed(&mut job, msg).await;
                JobExecutionOutcome::Ack
            }
        }
    }

    /// Marks a non-terminal tool generation job as FAILED when the Queue consumer
    /// exhausts retries due to container/network timeouts or crashes.
    pub async fn fail_job(&self, job_id: Uuid, reason: &str) {
        let res = self
            .db
            .query(
                r#"
                SELECT * FROM ONLY $id
                WHERE status IN ['PENDING', 'PROCESSING']
                "#,
            )
            .bind(("id", rid("generation_jobs", job_id)))
            .await
            .and_then(|r| r.check());

        let Some(mut job) = res
            .ok()
            .and_then(|mut r| r.take::<Option<DbGenerationJob>>(0).ok().flatten())
            .and_then(|r| GenerationJobRow::try_from(r).ok())
        else {
            return;
        };

        tracing::error!(
            "Finalizing failed tool job {} ({}) after exhausted queue retries: {}",
            job_id,
            job.r#type,
            reason
        );
        self.mark_job_failed(&mut job, reason.to_string()).await;
    }

    async fn mark_job_failed(&self, job: &mut GenerationJobRow, msg: String) {
        let now = Utc::now();
        let _ = self
            .db
            .query(
                r#"
                UPDATE $id
                SET status = 'FAILED',
                    error_message = $err,
                    completed_at = $now,
                    updated_at = $now,
                    version = version + 1
                RETURN NONE
                "#,
            )
            .bind(("id", rid("generation_jobs", job.id)))
            .bind(("err", msg.clone()))
            .bind(("now", now))
            .await;

        job.status = JobStatus::Failed.as_db_str().to_string();
        job.error_message = Some(msg);
        job.completed_at = Some(now);
        job.updated_at = Some(now);

        let _ = touch_notebook_last_activity(&self.db, job.notebook_id).await;
        self.publish_event(job, job.user_id, job.notebook_id).await;
    }

    async fn generate_content(
        &self,
        job: &GenerationJobRow,
        notebook_id: Uuid,
    ) -> AppResult<GeneratedArtifact> {
        let job_type = JobType::from_db_str(&job.r#type).unwrap_or(JobType::StudyGuide);
        let options = match deserialize_options(job.options.as_deref()) {
            Some(o) => o,
            None => {
                let ready = self.find_ready_source_ids(notebook_id).await?;
                GenerationOptions::normalize_for(job_type, None, &ready)?
            }
        };

        let context = self.resolve_context(notebook_id, &options).await?;
        if context.trim().is_empty() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "No sources available or content not yet indexed"
            )));
        }

        let learner_context = self
            .learning_memory
            .build_tool_generation_context(notebook_id)
            .await;

        match job_type {
            JobType::StudyGuide => {
                self.generate_study_guide(&context, &options, &learner_context)
                    .await
            }
            JobType::Flashcards => {
                self.generate_flashcards(&context, &options, &learner_context)
                    .await
            }
            JobType::Questionnaire => {
                self.generate_questionnaire(&context, &options, &learner_context)
                    .await
            }
            JobType::MindMap => {
                self.generate_mind_map(&context, &options, &learner_context)
                    .await
            }
        }
    }

    async fn resolve_context(
        &self,
        notebook_id: Uuid,
        options: &GenerationOptions,
    ) -> AppResult<String> {
        let detail = options.detail_level.unwrap_or(DetailLevel::Standard);
        let chunk_limit = match detail {
            DetailLevel::Concise => 20,
            DetailLevel::Standard => 30,
            DetailLevel::Detailed => 45,
        };

        let selected_ids = options.selected_source_ids.as_deref();
        let has_subset = selected_ids.is_some_and(|s| !s.is_empty());
        let focus_topic = options
            .focus_topic
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if !has_subset && focus_topic.is_none() {
            let cached = self
                .notebook_context
                .get_context(notebook_id, chunk_limit)
                .await;
            if !cached.trim().is_empty() {
                return Ok(cached);
            }
        }

        let search_query = match focus_topic {
            Some(ft) => format!("{ft} {DEFAULT_QUERY}"),
            None => DEFAULT_QUERY.to_string(),
        };

        let search_docs = self
            .retrieval
            .search(
                notebook_id,
                if has_subset { selected_ids } else { None },
                &search_query,
                chunk_limit,
            )
            .await;

        let mut context: String = search_docs
            .into_iter()
            .map(|d| d.text)
            .filter(|t| !t.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");

        if context.trim().is_empty() {
            let ordered_chunks: Vec<SourceChunkRow> = if let Some(ids) =
                selected_ids.filter(|s| !s.is_empty())
            {
                let source_rids: Vec<RecordId> = ids.iter().map(|id| rid("sources", *id)).collect();
                match self
                    .db
                    .query(
                        r#"
                        SELECT id, source, notebook, chunk_index, title, link, content
                        FROM source_chunks
                        WHERE notebook = $notebook AND source IN $sources
                        ORDER BY chunk_index ASC
                        LIMIT $limit
                        "#,
                    )
                    .bind(("notebook", rid("notebooks", notebook_id)))
                    .bind(("sources", source_rids))
                    .bind(("limit", chunk_limit as i64))
                    .await
                    .and_then(|r| r.check())
                {
                    Ok(mut res) => res
                        .take::<Vec<DbSourceChunk>>(0)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|r| SourceChunkRow::try_from(r).ok())
                        .collect(),
                    Err(_) => Vec::new(),
                }
            } else {
                match self
                    .db
                    .query(
                        r#"
                        SELECT id, source, notebook, chunk_index, title, link, content
                        FROM source_chunks
                        WHERE notebook = $notebook
                        ORDER BY chunk_index ASC
                        LIMIT $limit
                        "#,
                    )
                    .bind(("notebook", rid("notebooks", notebook_id)))
                    .bind(("limit", chunk_limit as i64))
                    .await
                    .and_then(|r| r.check())
                {
                    Ok(mut res) => res
                        .take::<Vec<DbSourceChunk>>(0)
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|r| SourceChunkRow::try_from(r).ok())
                        .collect(),
                    Err(_) => Vec::new(),
                }
            };

            context = ordered_chunks
                .into_iter()
                .map(|c| c.content)
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
        }

        if context.trim().is_empty() {
            let allowed: HashSet<Uuid> = selected_ids
                .map(|ids| ids.iter().copied().collect())
                .unwrap_or_default();
            let mut res = self
                .db
                .query(
                    r#"
                    SELECT * FROM sources
                    WHERE notebook = $notebook AND status = 'READY'
                    ORDER BY created_at DESC
                    "#,
                )
                .bind(("notebook", rid("notebooks", notebook_id)))
                .await?
                .check()?;
            let db_sources: Vec<DbSource> = res.take(0)?;
            let ready_sources: Vec<SourceRow> = db_sources
                .into_iter()
                .map(SourceRow::try_from)
                .collect::<AppResult<Vec<_>>>()?;

            context = ready_sources
                .into_iter()
                .filter(|s| allowed.is_empty() || allowed.contains(&s.id))
                .map(|s| s.content)
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n");
        }

        if context.chars().count() > MAX_CONTEXT_CHARS {
            Ok(context.chars().take(MAX_CONTEXT_CHARS).collect())
        } else {
            Ok(context)
        }
    }

    async fn generate_study_guide(
        &self,
        context: &str,
        options: &GenerationOptions,
        learner_context: &str,
    ) -> AppResult<GeneratedArtifact> {
        let difficulty = options.difficulty.unwrap_or(Difficulty::Medium);
        let detail = options.detail_level.unwrap_or(DetailLevel::Standard);
        let active_sections: HashSet<String> = options
            .sections
            .as_ref()
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                VALID_STUDY_GUIDE_SECTIONS
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            })
            .into_iter()
            .collect();

        let audience_directive = match difficulty {
            Difficulty::Easy => "Target an INTRODUCTORY audience: use clear, accessible language, relatable analogies, and explain technical terms gently.",
            Difficulty::Medium => "Target an INTERMEDIATE audience: balance clarity with accurate domain terminology and conceptual depth.",
            Difficulty::Hard => "Target an ADVANCED audience: use rigorous terminology, highlight subtle nuances, trade-offs, and critical analysis.",
        };

        let density_directive = match detail {
            DetailLevel::Concise => "Keep the guide CONCISE: write a tight 2-3 sentence overview, 4-6 key concepts, 4-5 important details, 3 connections, and 3 review questions.",
            DetailLevel::Standard => "Provide a BALANCED guide: write a clear 3-4 sentence overview, 8-12 key concepts, 6-8 important details, 4-6 connections, and 5-7 review questions.",
            DetailLevel::Detailed => "Provide an IN-DEPTH, exhaustive guide: write a thorough 4-6 sentence overview, 12-18 key concepts with rich definitions, 10-14 important details with concrete examples, 6-8 deep connections, and 8-10 challenging review questions.",
        };

        let sections_directive = build_study_guide_sections_directive(&active_sections);
        let focus_directive =
            build_customization_tail(options.focus_topic.as_deref(), learner_context);

        let system_prompt = format!(
            r#"You are an expert educator creating a structured study guide strictly grounded in the provided materials.
Write in the same language as the provided materials unless the focus instructions request a specific language.

STRUCTURE:
- title: A concise, descriptive title (3-8 words) capturing the central subject of this study guide
- overview: A clear introduction to the central theme
{sections_directive}

METRICS & CUSTOMIZATION:
- {audience_directive}
- {density_directive}
{focus_directive}"#
        );

        let response: StudyGuideResponse = complete_structured(
            self.ai.as_ref(),
            Some(&system_prompt),
            &format!("Create a customized study guide from these materials:\n\n{context}"),
            STUDY_GUIDE_SCHEMA,
        )
        .await?;

        let sanitized = StudyGuideResponse {
            title: response.title,
            overview: response.overview,
            key_concepts: if active_sections.contains("keyConcepts") {
                response.key_concepts
            } else {
                Vec::new()
            },
            important_details: if active_sections.contains("importantDetails") {
                response.important_details
            } else {
                Vec::new()
            },
            connections: if active_sections.contains("connections") {
                response.connections
            } else {
                Vec::new()
            },
            review_questions: if active_sections.contains("reviewQuestions") {
                response.review_questions
            } else {
                Vec::new()
            },
        };

        let suggested_title = Some(sanitized.title.clone());
        let json_result = serde_json::to_string(&sanitized)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        Ok(GeneratedArtifact {
            json_result,
            suggested_title,
        })
    }

    async fn generate_flashcards(
        &self,
        context: &str,
        options: &GenerationOptions,
        learner_context: &str,
    ) -> AppResult<GeneratedArtifact> {
        let card_count = options.item_count.unwrap_or(15).clamp(5, 30) as usize;
        let difficulty = options.difficulty.unwrap_or(Difficulty::Medium);
        let detail = options.detail_level.unwrap_or(DetailLevel::Standard);

        let difficulty_directive = match difficulty {
            Difficulty::Easy => "Difficulty: EASY — Focus on foundational definitions, primary vocabulary, and direct recall.",
            Difficulty::Medium => "Difficulty: MEDIUM — Focus on conceptual understanding, relationships, and cause-and-effect.",
            Difficulty::Hard => "Difficulty: HARD — Focus on subtle distinctions, multi-step application, synthesis, and non-obvious insights.",
        };

        let detail_directive = match detail {
            DetailLevel::Concise => "Answer style: CONCISE — Keep each 'back' crisp and punchy (1 short sentence, ~15-25 words) for rapid spaced repetition.",
            DetailLevel::Standard => "Answer style: STANDARD — Keep each 'back' clear and self-contained (1-2 sentences).",
            DetailLevel::Detailed => "Answer style: DETAILED — Provide a thorough answer (2-4 sentences) including context or a concrete example.",
        };

        let focus_directive =
            build_customization_tail(options.focus_topic.as_deref(), learner_context);

        let system_prompt = format!(
            r#"You are an expert educator designing flashcards strictly grounded in the provided materials.
Write in the same language as the provided materials unless the focus instructions request a specific language.

STRUCTURE:
- title: A concise, descriptive deck title (3-7 words) reflecting the topic
- flashcards: Create EXACTLY {card_count} high-quality flashcards, each with:
  - front: A clear question, prompt, or key term
  - back: An accurate answer or explanation

METRICS & CUSTOMIZATION:
- Card count: Exactly {card_count} cards
- {difficulty_directive}
- {detail_directive}
{focus_directive}"#
        );

        let response: FlashcardsResponse = complete_structured(
            self.ai.as_ref(),
            Some(&system_prompt),
            &format!("Create {card_count} customized flashcards from these materials:\n\n{context}"),
            FLASHCARDS_SCHEMA,
        )
        .await?;

        let cards = response.flashcards.into_iter().take(card_count).collect();
        let sanitized = FlashcardsResponse {
            title: response.title,
            flashcards: cards,
        };

        let suggested_title = Some(sanitized.title.clone());
        let json_result = serde_json::to_string(&sanitized)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        Ok(GeneratedArtifact {
            json_result,
            suggested_title,
        })
    }

    async fn generate_questionnaire(
        &self,
        context: &str,
        options: &GenerationOptions,
        learner_context: &str,
    ) -> AppResult<GeneratedArtifact> {
        let question_count = options.item_count.unwrap_or(10).clamp(3, 25) as usize;
        let difficulty = options.difficulty.unwrap_or(Difficulty::Medium);
        let detail = options.detail_level.unwrap_or(DetailLevel::Standard);
        let allowed_types: Vec<String> = options
            .question_types
            .as_ref()
            .filter(|q| !q.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                VALID_QUESTION_TYPES
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect()
            });

        let difficulty_directive = match difficulty {
            Difficulty::Easy => "Difficulty: EASY — Test foundational comprehension, core facts, and main definitions.",
            Difficulty::Medium => "Difficulty: MEDIUM — Test conceptual relationships, reasoning, and interpretation of the materials.",
            Difficulty::Hard => "Difficulty: HARD — Test deep critical thinking, synthesis across concepts, edge cases, and plausible distractors.",
        };

        let explanation_directive = match detail {
            DetailLevel::Concise => "Explanation depth: CONCISE — Provide a brief 1-sentence explanation for each answer.",
            DetailLevel::Standard => "Explanation depth: STANDARD — Provide a clear 2-sentence explanation connecting the answer to the core concepts.",
            DetailLevel::Detailed => "Explanation depth: DETAILED — Provide an in-depth explanation covering why the correct answer holds and why common misconceptions fail.",
        };

        let allowed_joined = allowed_types.join(", ");
        let focus_directive =
            build_customization_tail(options.focus_topic.as_deref(), learner_context);

        let system_prompt = format!(
            r#"You are an expert educator creating an interactive questionnaire strictly grounded in the provided materials.
Write in the same language as the provided materials unless the focus instructions request a specific language.

STRUCTURE:
- title: A concise, descriptive title (3-8 words) reflecting the questionnaire subject
- questions: Create EXACTLY {question_count} questions using ONLY the allowed type(s): [{allowed_joined}]
  Each question has:
  - type: MUST be one of [{allowed_joined}]
  - question: The question text
  - options: List of 4 options (ONLY when type is "multiple_choice", use null otherwise)
  - correctAnswerIndex: 0-based index of the correct option (ONLY when type is "multiple_choice", use null otherwise)
  - correctAnswerBoolean: true or false (ONLY when type is "true_false", use null otherwise)
  - sampleAnswer: Expected model answer (ONLY when type is "short_answer", use null otherwise)
  - explanation: Rationale for the correct answer

METRICS & CUSTOMIZATION:
- Question count: Exactly {question_count} questions
- Allowed question types: ONLY [{allowed_joined}] (distribute evenly if multiple types are allowed; NEVER output a disallowed type)
- {difficulty_directive}
- {explanation_directive}
{focus_directive}"#
        );

        let response: QuestionnaireResponse = complete_structured(
            self.ai.as_ref(),
            Some(&system_prompt),
            &format!("Create a {question_count}-question customized questionnaire from these materials:\n\n{context}"),
            QUESTIONNAIRE_SCHEMA,
        )
        .await?;

        let allowed_set: HashSet<String> = allowed_types.into_iter().collect();
        let filtered: Vec<_> = response
            .questions
            .iter()
            .filter(|q| allowed_set.contains(&q.question_type))
            .take(question_count)
            .cloned()
            .collect();

        let final_questions = if filtered.is_empty() {
            response
                .questions
                .into_iter()
                .take(question_count)
                .collect()
        } else {
            filtered
        };

        let sanitized = QuestionnaireResponse {
            title: response.title,
            questions: final_questions,
        };

        let suggested_title = Some(sanitized.title.clone());
        let json_result = serde_json::to_string(&sanitized)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        Ok(GeneratedArtifact {
            json_result,
            suggested_title,
        })
    }

    async fn generate_mind_map(
        &self,
        context: &str,
        options: &GenerationOptions,
        learner_context: &str,
    ) -> AppResult<GeneratedArtifact> {
        let difficulty = options.difficulty.unwrap_or(Difficulty::Medium);
        let detail = options.detail_level.unwrap_or(DetailLevel::Standard);
        let branch_count = options.branch_count.unwrap_or(6).clamp(3, 10) as usize;
        let max_depth = options.max_depth.unwrap_or(3).clamp(2, 4) as usize;

        let difficulty_directive = match difficulty {
            Difficulty::Easy => "Conceptual level: INTRODUCTORY — Organize around high-level, approachable themes and clear labels.",
            Difficulty::Medium => "Conceptual level: INTERMEDIATE — Organize around core domain concepts and their structural relationships.",
            Difficulty::Hard => "Conceptual level: ADVANCED — Organize around mechanisms, architectural/theoretical trade-offs, and technical sub-components.",
        };

        let detail_directive = match detail {
            DetailLevel::Concise => "Node style: COMPACT — Keep branch labels crisp (1-3 words), write a brief 1-sentence description per node, and include 2-3 sub-branches per node.",
            DetailLevel::Standard => "Node style: BALANCED — Use clear branch labels (2-5 words), write a concise 1-2 sentence description per node, and include 2-4 sub-branches per node.",
            DetailLevel::Detailed => "Node style: EXPANDED — Use descriptive labels (2-6 words), write an informative 2-sentence description per node with key context, and include 3-5 sub-branches per node.",
        };

        let focus_directive =
            build_customization_tail(options.focus_topic.as_deref(), learner_context);

        let system_prompt = format!(
            r#"You are an expert at synthesizing knowledge into hierarchical mind maps strictly grounded in the provided materials.
Write in the same language as the provided materials unless the focus instructions request a specific language.

STRUCTURE:
- central: The central concept or theme (concise 2-6 words)
- description: A brief, clear explanation (1-2 sentences) summarizing the central concept based on the materials
- branches: Create {branch_count} main branches, each with:
  - label: Branch label
  - description: A brief, clear explanation (1-2 sentences) of this specific node and how it relates to its parent concept
  - children: Nested sub-branches up to {max_depth} hierarchy levels deep from the central topic (every child node must also include its own label, description, and children; use empty list [] at leaf nodes)

METRICS & CUSTOMIZATION:
- Main branches: Approximately {branch_count} primary branches
- Maximum hierarchy depth: {max_depth} levels (Level 1 = main branches, Level {max_depth} = deepest leaf nodes)
- {difficulty_directive}
- {detail_directive}
{focus_directive}"#
        );

        let response: MindMapResponse = complete_structured(
            self.ai.as_ref(),
            Some(&system_prompt),
            &format!("Create a hierarchical mind map with brief node explanations from these materials:\n\n{context}"),
            MIND_MAP_SCHEMA,
        )
        .await?;

        let trimmed_branches: Vec<MindMapBranch> = response
            .branches
            .into_iter()
            .take(branch_count + 2)
            .map(|b| trim_branch_depth(b, 1, max_depth))
            .collect();

        let sanitized = MindMapResponse {
            central: response.central,
            description: response.description,
            branches: trimmed_branches,
        };

        let suggested_title = Some(sanitized.central.clone());
        let json_result = serde_json::to_string(&sanitized)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        Ok(GeneratedArtifact {
            json_result,
            suggested_title,
        })
    }

    async fn find_ready_source_ids(&self, notebook_id: Uuid) -> AppResult<Vec<Uuid>> {
        #[derive(SurrealValue)]
        struct ReadySourcesRow {
            ready_sources: Vec<RecordId>,
        }

        let mut res = self
            .db
            .query("SELECT ready_sources FROM ONLY $notebook")
            .bind(("notebook", rid("notebooks", notebook_id)))
            .await?
            .check()?;
        let row: Option<ReadySourcesRow> = res.take(0)?;
        row.map(|r| r.ready_sources)
            .unwrap_or_default()
            .iter()
            .map(|r| record_id_to_uuid(r).map_err(Into::into))
            .collect()
    }

    async fn publish_event(&self, job: &GenerationJobRow, user_id: Uuid, notebook_id: Uuid) {
        let payload = json!({
            "notebookId": notebook_id.to_string(),
            "jobId": job.id.to_string(),
            "type": job.r#type,
            "title": job.title,
            "status": job.status,
            "options": deserialize_options(job.options.as_deref()),
            "result": job.result.as_deref().unwrap_or(""),
            "errorMessage": job.error_message.as_deref().unwrap_or(""),
            "createdAt": job.created_at.map(|t| t.to_rfc3339()),
            "updatedAt": job.updated_at.map(|t| t.to_rfc3339()),
            "completedAt": job.completed_at.map(|t| t.to_rfc3339()),
        });
        self.realtime
            .publish(user_id, "tool.updated", &payload)
            .await;
    }

    async fn publish_deleted_event(
        &self,
        job_id: Uuid,
        job_type: &str,
        user_id: Uuid,
        notebook_id: Uuid,
    ) {
        let payload = json!({
            "notebookId": notebook_id.to_string(),
            "jobId": job_id.to_string(),
            "type": job_type,
        });
        self.realtime
            .publish(user_id, "tool.deleted", &payload)
            .await;
    }
}

pub fn deserialize_options(json: Option<&str>) -> Option<GenerationOptions> {
    let s = json?.trim();
    if s.is_empty() {
        return None;
    }
    serde_json::from_str::<GenerationOptions>(s).ok()
}

fn trim_branch_depth(
    branch: MindMapBranch,
    current_depth: usize,
    max_depth: usize,
) -> MindMapBranch {
    if branch.children.is_empty() || current_depth >= max_depth {
        return MindMapBranch {
            label: branch.label,
            description: branch.description,
            children: Vec::new(),
        };
    }
    let children = branch
        .children
        .into_iter()
        .map(|c| trim_branch_depth(c, current_depth + 1, max_depth))
        .collect();
    MindMapBranch {
        label: branch.label,
        description: branch.description,
        children,
    }
}

fn build_study_guide_sections_directive(active_sections: &HashSet<String>) -> String {
    let mut lines = Vec::new();
    if active_sections.contains("keyConcepts") {
        lines.push("- keyConcepts: Essential terms and their definitions");
    } else {
        lines.push("- keyConcepts: Return an empty list []");
    }
    if active_sections.contains("importantDetails") {
        lines.push("- importantDetails: Crucial supporting facts, evidence, and examples");
    } else {
        lines.push("- importantDetails: Return an empty list []");
    }
    if active_sections.contains("connections") {
        lines.push("- connections: How different concepts relate to form the unified theme");
    } else {
        lines.push("- connections: Return an empty list []");
    }
    if active_sections.contains("reviewQuestions") {
        lines.push("- reviewQuestions: Open-ended questions testing understanding of the material");
    } else {
        lines.push("- reviewQuestions: Return an empty list []");
    }
    lines.join("\n")
}

fn build_customization_tail(focus_topic: Option<&str>, learner_context: &str) -> String {
    let focus = focus_topic
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("- SPECIFIC FOCUS / INSTRUCTIONS (prioritize this angle while staying grounded in the materials): {s}"))
        .unwrap_or_default();
    let learner = learner_context.trim();
    match (focus.is_empty(), learner.is_empty()) {
        (true, true) => String::new(),
        (true, false) => learner.to_string(),
        (false, true) => focus,
        (false, false) => format!("{focus}\n{learner}"),
    }
}

fn build_initial_title(job_type: JobType, options: &GenerationOptions) -> String {
    let base = job_type.default_title();
    if let Some(ft) = options
        .focus_topic
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut focus = MULTI_WS.replace_all(ft, " ").to_string();
        if focus.chars().count() > 42 {
            let prefix: String = focus.chars().take(39).collect();
            focus = format!("{}...", prefix.trim());
        }
        return format!("{base}: {focus}");
    }
    base.to_string()
}

fn normalize_title(title: Option<&str>, fallback: &str) -> String {
    let Some(raw) = title.filter(|t| !t.trim().is_empty()) else {
        return fallback.to_string();
    };
    let s1 = SURROUNDING_QUOTES.replace_all(raw.trim(), "");
    let cleaned = MULTI_WS.replace_all(s1.trim(), " ").to_string();
    if cleaned.is_empty() {
        return fallback.to_string();
    }
    if cleaned.chars().count() > 200 {
        let prefix: String = cleaned.chars().take(197).collect();
        format!("{prefix}...")
    } else {
        cleaned
    }
}
