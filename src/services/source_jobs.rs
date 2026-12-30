use crate::config::AppConfig;
use crate::db::{record_id_to_uuid, rid, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    DbSource, DbSourceJob, JobStatus, NotebookSummaryDTO, SourceJobRow, SourceJobType, SourceRow,
    SourceStatus, SummaryResponse,
};
use crate::services::ai::{complete_structured, AiCompletionRequest, AiMessage, AiProvider};
use crate::services::chunk_indexing::ChunkIndexingService;
use crate::services::embedding::EmbeddingProvider;
use crate::services::extractor::ContentExtractor;
use crate::services::graph_rag::GraphRagService;
use crate::services::notebook_context::NotebookContextService;
use crate::services::queue::{JobExecutionOutcome, JobQueue, QueueJobKind, QueueJobMessage};
use crate::services::realtime::RealtimeService;
use crate::services::storage::BlobStorage;
use crate::runtime::Instant;
use crate::services::touch_notebook_last_activity;
use axum::http::StatusCode;
use chrono::{Duration as ChronoDuration, Utc};
use futures::stream::{self, StreamExt};
use serde_json::json;
use std::sync::Arc;
use surrealdb::types::RecordId;
use uuid::Uuid;

const SUMMARY_CHUNK_SIZE: usize = 50_000;
const STALE_JOB_MINUTES: i64 = 15;

const SOURCE_SUMMARY_SYSTEM_PROMPT: &str = r#"You are an expert at distilling complex information into clear, concise summaries.
Your task is to create a summary of the provided content that captures its essential information and main points.

RULES:
- Write a concise paragraph of 2-3 sentences.
- Focus on the **key concepts**, **findings**, or **conclusions**.
- Use **bold** for key terms and *italic* for emphasis (sparingly).
- Start directly with the subject matter.
- Do NOT use introductory phrases like "This content discusses..." or "The author says..."."#;

const NOTEBOOK_SUMMARY_SYSTEM_PROMPT: &str = r#"You are an expert at identifying the core essence and central themes of a set of study materials.
Your task is to write a comprehensive summary paragraph of 4-6 lines about the central subject matter of this notebook.

RULES:
- Focus on the **CENTRAL THEME** and **UNIFYING CONCEPTS** of all provided sources
- Identify the main subject and its most significant aspects
- Use **bold** for key terms and *italic* for emphasis (sparingly)
- Write as if explaining the topic directly to a student, providing a clear bird's-eye view
- Do NOT start with phrases like "The articles...", "The sources...", "This content..." or similar
- Start directly with the core subject matter (e.g., "Quantum computing is a field that...")
- Ensure the summary provides a cohesive understanding of how the various pieces of information relate to each other"#;

const NOTEBOOK_SUMMARY_TOPICS_SYSTEM_PROMPT: &str = r#"You are an expert at identifying the core essence and central themes of a set of study materials.
Your task is to write a comprehensive summary paragraph of 4-6 lines about the central subject matter of this notebook.

RULES:
- Focus on the **CENTRAL THEME** and **UNIFYING CONCEPTS** of all provided sources
- Identify the main subject and its most significant aspects
- Use **bold** for key terms and *italic* for emphasis (sparingly)
- Write as if explaining the topic directly to a student, providing a clear bird's-eye view
- Do NOT start with phrases like "The articles...", "The sources...", "This content..." or similar
- Start directly with the core subject matter (e.g., "Quantum computing is a field that...")
- Ensure the summary provides a cohesive understanding of how the various pieces of information relate to each other
- Additionally, extract a list of 5 to 8 "topics": short labels (1-3 words) naming the most important concepts, themes or entities covered
- Each topic must be a concise noun phrase, not a full sentence
- Do NOT repeat the summary text as a topic, and do NOT use generic words like "introduction" or "overview"
- Order topics from most to least important"#;

const SUMMARY_SCHEMA: &str = r#"{"summary": "string"}"#;
const NOTEBOOK_SUMMARY_SCHEMA: &str = r#"{"summary": "string", "topics": ["string"]}"#;

#[derive(Clone)]
pub struct SourceJobService {
    db: Db,
    blob_storage: Arc<dyn BlobStorage>,
    job_queue: Arc<dyn JobQueue>,
    extractor: Arc<dyn ContentExtractor>,
    chunk_indexing: ChunkIndexingService,
    graph_rag: GraphRagService,
    notebook_context: NotebookContextService,
    ai: Arc<dyn AiProvider>,
    embedding: Arc<dyn EmbeddingProvider>,
    realtime: RealtimeService,
    summary_parallelism: usize,
    summary_max_chunks: usize,
    embedding_batch_size: usize,
    graph_rag_enabled: bool,
}

impl SourceJobService {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        db: Db,
        blob_storage: Arc<dyn BlobStorage>,
        job_queue: Arc<dyn JobQueue>,
        extractor: Arc<dyn ContentExtractor>,
        chunk_indexing: ChunkIndexingService,
        graph_rag: GraphRagService,
        notebook_context: NotebookContextService,
        ai: Arc<dyn AiProvider>,
        embedding: Arc<dyn EmbeddingProvider>,
        realtime: RealtimeService,
        config: &AppConfig,
    ) -> Self {
        Self {
            db,
            blob_storage,
            job_queue,
            extractor,
            chunk_indexing,
            graph_rag,
            notebook_context,
            ai,
            embedding,
            realtime,
            summary_parallelism: config.jobs_summary_parallelism.max(1),
            summary_max_chunks: config.jobs_summary_max_chunks,
            embedding_batch_size: config.embedding_batch_size,
            graph_rag_enabled: config.graph_rag_enabled,
        }
    }

    pub async fn start_extract_job(
        &self,
        source_id: Uuid,
        notebook_id: Uuid,
        storage_key: Option<String>,
        file_name: Option<String>,
    ) -> AppResult<Uuid> {
        let job_id = Uuid::now_v7();
        let now = Utc::now();
        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    source: $source,
                    notebook: $notebook,
                    job_type: 'EXTRACT',
                    status: 'PENDING',
                    storage_key: $storage_key,
                    file_name: $file_name,
                    version: 0,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("source_jobs", job_id)))
            .bind(("source", Some(rid("sources", source_id))))
            .bind(("notebook", Some(rid("notebooks", notebook_id))))
            .bind(("storage_key", storage_key))
            .bind(("file_name", file_name))
            .bind(("now", now))
            .await?
            .check()?;

        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Source,
                job_id,
            })
            .await?;
        Ok(job_id)
    }

    pub async fn start_embed_source_job(
        &self,
        source_id: Uuid,
        notebook_id: Uuid,
    ) -> AppResult<Uuid> {
        let mut res = self
            .db
            .query(
                r#"
                SELECT VALUE id FROM source_jobs
                WHERE source = $source
                  AND job_type = 'EMBED_SOURCE'
                  AND status IN ['PENDING', 'PROCESSING']
                ORDER BY created_at DESC
                LIMIT 1
                "#,
            )
            .bind(("source", rid("sources", source_id)))
            .await?
            .check()?;

        let existing: Vec<RecordId> = res.take(0)?;
        if let Some(existing_rid) = existing.first() {
            return Ok(record_id_to_uuid(existing_rid)?);
        }

        let job_id = Uuid::now_v7();
        let now = Utc::now();
        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    source: $source,
                    notebook: $notebook,
                    job_type: 'EMBED_SOURCE',
                    status: 'PENDING',
                    version: 0,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("source_jobs", job_id)))
            .bind(("source", Some(rid("sources", source_id))))
            .bind(("notebook", Some(rid("notebooks", notebook_id))))
            .bind(("now", now))
            .await?
            .check()?;

        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Source,
                job_id,
            })
            .await?;
        Ok(job_id)
    }

    pub async fn start_index_graph_job(
        &self,
        source_id: Uuid,
        notebook_id: Uuid,
    ) -> AppResult<Uuid> {
        let mut res = self
            .db
            .query(
                r#"
                SELECT VALUE id FROM source_jobs
                WHERE source = $source
                  AND job_type = 'INDEX_GRAPH'
                  AND status IN ['PENDING', 'PROCESSING']
                ORDER BY created_at DESC
                LIMIT 1
                "#,
            )
            .bind(("source", rid("sources", source_id)))
            .await?
            .check()?;

        let existing: Vec<RecordId> = res.take(0)?;
        if let Some(existing_rid) = existing.first() {
            return Ok(record_id_to_uuid(existing_rid)?);
        }

        let job_id = Uuid::now_v7();
        let now = Utc::now();
        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    source: $source,
                    notebook: $notebook,
                    job_type: 'INDEX_GRAPH',
                    status: 'PENDING',
                    version: 0,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("source_jobs", job_id)))
            .bind(("source", Some(rid("sources", source_id))))
            .bind(("notebook", Some(rid("notebooks", notebook_id))))
            .bind(("now", now))
            .await?
            .check()?;

        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Source,
                job_id,
            })
            .await?;
        Ok(job_id)
    }

    pub async fn start_source_summary_job(
        &self,
        source_id: Uuid,
        notebook_id: Uuid,
    ) -> AppResult<Uuid> {
        let mut res = self
            .db
            .query(
                r#"
                SELECT VALUE id FROM source_jobs
                WHERE source = $source
                  AND job_type = 'SOURCE_SUMMARY'
                  AND status IN ['PENDING', 'PROCESSING']
                ORDER BY created_at DESC
                LIMIT 1
                "#,
            )
            .bind(("source", rid("sources", source_id)))
            .await?
            .check()?;

        let existing: Vec<RecordId> = res.take(0)?;
        if let Some(existing_rid) = existing.first() {
            return Ok(record_id_to_uuid(existing_rid)?);
        }

        let job_id = Uuid::now_v7();
        let now = Utc::now();
        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    source: $source,
                    notebook: $notebook,
                    job_type: 'SOURCE_SUMMARY',
                    status: 'PENDING',
                    version: 0,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("source_jobs", job_id)))
            .bind(("source", Some(rid("sources", source_id))))
            .bind(("notebook", Some(rid("notebooks", notebook_id))))
            .bind(("now", now))
            .await?
            .check()?;

        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Source,
                job_id,
            })
            .await?;
        Ok(job_id)
    }

    pub async fn start_notebook_summary_job(&self, notebook_id: Uuid) -> AppResult<Uuid> {
        let mut res = self
            .db
            .query(
                r#"
                SELECT VALUE id FROM source_jobs
                WHERE notebook = $notebook
                  AND job_type = 'NOTEBOOK_SUMMARY'
                  AND status IN ['PENDING', 'PROCESSING']
                ORDER BY created_at DESC
                LIMIT 1
                "#,
            )
            .bind(("notebook", rid("notebooks", notebook_id)))
            .await?
            .check()?;

        let existing: Vec<RecordId> = res.take(0)?;
        if let Some(existing_rid) = existing.first() {
            return Ok(record_id_to_uuid(existing_rid)?);
        }

        let job_id = Uuid::now_v7();
        let now = Utc::now();
        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    source: NONE,
                    notebook: $notebook,
                    job_type: 'NOTEBOOK_SUMMARY',
                    status: 'PENDING',
                    version: 0,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("source_jobs", job_id)))
            .bind(("notebook", Some(rid("notebooks", notebook_id))))
            .bind(("now", now))
            .await?
            .check()?;

        self.job_queue
            .enqueue(QueueJobMessage {
                kind: QueueJobKind::Source,
                job_id,
            })
            .await?;
        Ok(job_id)
    }

    /// Executes a single queued source job idempotently.
    /// Invoked by `POST /internal/jobs/source/{jobId}` from the Cloudflare Queue consumer.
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
            .bind(("id", rid("source_jobs", job_id)))
            .bind(("stale_before", stale_before))
            .await
            .and_then(|r| r.check());

        let claimed: Option<SourceJobRow> = match claim_res {
            Ok(mut res) => res
                .take::<Option<DbSourceJob>>(0)
                .ok()
                .flatten()
                .and_then(|r| SourceJobRow::try_from(r).ok()),
            Err(err) => {
                tracing::warn!("Transient DB error claiming source job {}: {}", job_id, err);
                return JobExecutionOutcome::Retry(err.to_string());
            }
        };

        let Some(mut job) = claimed else {
            let current_status = self
                .db
                .query("SELECT VALUE status FROM ONLY $id")
                .bind(("id", rid("source_jobs", job_id)))
                .await
                .ok()
                .and_then(|r| r.check().ok())
                .and_then(|mut r| r.take::<Option<String>>(0).ok())
                .flatten();
            if current_status.as_deref() == Some("PROCESSING") {
                return JobExecutionOutcome::Retry(
                    "Source job is currently being processed".to_string(),
                );
            }
            return JobExecutionOutcome::Ack;
        };

        let Some(job_type) = SourceJobType::from_db_str(&job.r#type) else {
            return JobExecutionOutcome::Ack;
        };

        let run_result = match job_type {
            SourceJobType::Extract => self.process_extract(&mut job).await,
            SourceJobType::EmbedSource => self.process_embed_source(&mut job).await,
            SourceJobType::IndexGraph => self.process_index_graph(&mut job).await,
            SourceJobType::SourceSummary => self.process_source_summary(&mut job).await,
            SourceJobType::NotebookSummary => self.process_notebook_summary(&mut job).await,
        };

        match run_result {
            Ok(owner_id) => {
                let now = Utc::now();
                let _ = self
                    .db
                    .query(
                        r#"
                        UPDATE $id
                        SET status = 'COMPLETED',
                            result = $result,
                            completed_at = $now,
                            updated_at = $now,
                            version = version + 1
                        RETURN NONE
                        "#,
                    )
                    .bind(("id", rid("source_jobs", job.id)))
                    .bind(("result", job.result.clone()))
                    .bind(("now", now))
                    .await;
                if let Some(ref key) = job.storage_key {
                    let _ = self.blob_storage.delete(key).await;
                }
                job.status = JobStatus::Completed.as_db_str().to_string();
                self.publish_completion(&job, job_type, owner_id).await;
                JobExecutionOutcome::Ack
            }
            Err(err) if !is_final_attempt && is_retryable_job_error(&err) => {
                let err_msg = err.to_string();
                tracing::warn!(
                    "Retryable error in source job {} ({}): {}; requeuing",
                    job_id,
                    job.r#type,
                    err_msg
                );
                let _ = self
                    .db
                    .query(
                        "UPDATE $id SET status = 'PENDING', updated_at = time::now() RETURN NONE",
                    )
                    .bind(("id", rid("source_jobs", job.id)))
                    .await;
                JobExecutionOutcome::Retry(err_msg)
            }
            Err(err) => {
                let err_msg = err.to_string();
                tracing::error!("Source job {} ({}) failed: {}", job_id, job.r#type, err_msg);
                self.mark_job_failed(&mut job, job_type, err_msg).await;
                JobExecutionOutcome::Ack
            }
        }
    }

    /// Marks a non-terminal source job as FAILED when the Queue consumer exhausts
    /// retries due to Worker/network timeouts or crashes.
    pub async fn fail_job(&self, job_id: Uuid, reason: &str) {
        let res = self
            .db
            .query(
                r#"
                SELECT * FROM ONLY $id
                WHERE status IN ['PENDING', 'PROCESSING']
                "#,
            )
            .bind(("id", rid("source_jobs", job_id)))
            .await
            .and_then(|r| r.check());

        let Some(mut job) = res
            .ok()
            .and_then(|mut r| r.take::<Option<DbSourceJob>>(0).ok().flatten())
            .and_then(|r| SourceJobRow::try_from(r).ok())
        else {
            return;
        };

        let Some(job_type) = SourceJobType::from_db_str(&job.r#type) else {
            return;
        };

        tracing::error!(
            "Finalizing failed source job {} ({}) after exhausted queue retries: {}",
            job_id,
            job.r#type,
            reason
        );
        self.mark_job_failed(&mut job, job_type, reason.to_string())
            .await;
    }

    async fn mark_job_failed(
        &self,
        job: &mut SourceJobRow,
        job_type: SourceJobType,
        err_msg: String,
    ) {
        let now = Utc::now();
        if job_type == SourceJobType::Extract {
            if let Some(sid) = job.source_id {
                let _ = self
                    .db
                    .query(
                        r#"
                        BEGIN TRANSACTION;
                        UPDATE $job_id
                        SET status = 'FAILED',
                            error_message = $err,
                            completed_at = $now,
                            updated_at = $now,
                            version = version + 1
                        RETURN NONE;
                        UPDATE $source_id
                        SET status = 'FAILED', updated_at = time::now()
                        RETURN NONE;
                        COMMIT TRANSACTION;
                        "#,
                    )
                    .bind(("job_id", rid("source_jobs", job.id)))
                    .bind(("source_id", rid("sources", sid)))
                    .bind(("err", err_msg.clone()))
                    .bind(("now", now))
                    .await;
            } else {
                let _ = self
                    .db
                    .query(
                        r#"
                        UPDATE $job_id
                        SET status = 'FAILED',
                            error_message = $err,
                            completed_at = $now,
                            updated_at = $now,
                            version = version + 1
                        RETURN NONE
                        "#,
                    )
                    .bind(("job_id", rid("source_jobs", job.id)))
                    .bind(("err", err_msg.clone()))
                    .bind(("now", now))
                    .await;
            }
            if let Some(nb_id) = job.notebook_id {
                let _ = touch_notebook_last_activity(&self.db, nb_id).await;
            }
        } else {
            let _ = self
                .db
                .query(
                    r#"
                    UPDATE $job_id
                    SET status = 'FAILED',
                        error_message = $err,
                        completed_at = $now,
                        updated_at = $now,
                        version = version + 1
                    RETURN NONE
                    "#,
                )
                .bind(("job_id", rid("source_jobs", job.id)))
                .bind(("err", err_msg.clone()))
                .bind(("now", now))
                .await;
            if let Some(nb_id) = job.notebook_id {
                let _ = touch_notebook_last_activity(&self.db, nb_id).await;
            }
        }
        if let Some(ref key) = job.storage_key {
            let _ = self.blob_storage.delete(key).await;
        }
        job.error_message = Some(err_msg);
        job.status = JobStatus::Failed.as_db_str().to_string();
        self.publish_failure(job, job_type).await;
    }

    async fn process_extract(&self, job: &mut SourceJobRow) -> AppResult<Option<Uuid>> {
        let source_id = job
            .source_id
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing source_id on extract job")))?;

        let mut res = self
            .db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", rid("sources", source_id)))
            .await?
            .check()?;
        let source = res
            .take::<Option<DbSource>>(0)?
            .map(SourceRow::try_from)
            .transpose()?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Source no longer exists")))?;

        let (extracted_title, content) = if let Some(ref key) = job.storage_key {
            let bytes = self.blob_storage.get(key).await?.ok_or_else(|| {
                AppError::Internal(anyhow::anyhow!(
                    "Uploaded file object '{key}' no longer exists in storage"
                ))
            })?;
            let fname = job.file_name.as_deref().unwrap_or("upload.bin");
            let resp = self.extractor.extract_bytes(bytes, fname).await?;
            (None, resp.content.unwrap_or_default())
        } else if let Some(link) = source.link.as_deref().filter(|l| !l.trim().is_empty()) {
            let resp = self.extractor.extract_url(link).await?;
            (resp.title, resp.content.unwrap_or_default())
        } else {
            (Some(source.title.clone()), source.content.clone())
        };

        if content.trim().is_empty() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "No readable content could be extracted from the source"
            )));
        }

        let final_title = extracted_title.unwrap_or_else(|| source.title.clone());
        self.chunk_indexing
            .index_source(
                source.notebook_id,
                source.id,
                Some(&final_title),
                source.link.as_deref(),
                &content,
            )
            .await?;

        self.db
            .query(
                r#"
                UPDATE $id
                SET title = $title,
                    content = $content,
                    status = 'READY',
                    updated_at = time::now()
                RETURN NONE
                "#,
            )
            .bind(("id", rid("sources", source.id)))
            .bind(("title", final_title))
            .bind(("content", content))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&self.db, source.notebook_id).await;
        self.notebook_context.evict(source.notebook_id).await;

        if self.embedding.is_enabled()
            && let Err(err) = self
                .start_embed_source_job(source.id, source.notebook_id)
                .await
        {
            tracing::warn!(
                "Failed to enqueue background EMBED_SOURCE job for source {}: {}",
                source.id,
                err
            );
        }

        if self.graph_rag_enabled
            && let Err(err) = self
                .start_index_graph_job(source.id, source.notebook_id)
                .await
        {
            tracing::warn!(
                "Failed to enqueue background INDEX_GRAPH job for source {}: {}",
                source.id,
                err
            );
        }

        let owner_id = self.find_source_owner(source.id).await?;
        Ok(owner_id)
    }

    async fn process_embed_source(&self, job: &mut SourceJobRow) -> AppResult<Option<Uuid>> {
        let source_id = job
            .source_id
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing source_id on embed job")))?;

        if !self.embedding.is_enabled() {
            job.result = Some("Embeddings disabled; skipped".to_string());
            return Ok(None);
        }

        let embedded = self
            .chunk_indexing
            .embed_source_chunks(source_id, self.embedding.as_ref(), self.embedding_batch_size)
            .await?;

        tracing::info!(
            "Embedded {} chunk(s) for source {} using model {}",
            embedded,
            source_id,
            self.embedding.model_name()
        );
        job.result = Some(format!(
            "Embedded {embedded} chunk(s) with {}",
            self.embedding.model_name()
        ));
        Ok(None)
    }

    async fn process_index_graph(&self, job: &mut SourceJobRow) -> AppResult<Option<Uuid>> {
        let source_id = job
            .source_id
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing source_id on graph job")))?;
        let notebook_id = job
            .notebook_id
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing notebook_id on graph job")))?;

        if !self.graph_rag_enabled {
            job.result = Some("GraphRAG indexing disabled; skipped".to_string());
            return Ok(None);
        }

        let stats = self
            .graph_rag
            .index_source_graph(notebook_id, source_id)
            .await?;

        tracing::info!(
            "Indexed knowledge graph for source {}: {} entities, {} mentions, {} relations ({} embedded)",
            source_id,
            stats.entities_upserted,
            stats.mentions_created,
            stats.relations_created,
            stats.entities_embedded
        );
        job.result = Some(format!(
            "Indexed {} entities, {} mentions, {} relations",
            stats.entities_upserted, stats.mentions_created, stats.relations_created
        ));
        Ok(None)
    }

    async fn process_source_summary(&self, job: &mut SourceJobRow) -> AppResult<Option<Uuid>> {
        let source_id = job
            .source_id
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing source_id")))?;

        let mut res = self
            .db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", rid("sources", source_id)))
            .await?
            .check()?;
        let source = res
            .take::<Option<DbSource>>(0)?
            .map(SourceRow::try_from)
            .transpose()?
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Source no longer exists")))?;

        let summary = self.summarize_in_chunks(&source.content).await?;

        self.db
            .query("UPDATE $id SET summary = $summary, updated_at = time::now() RETURN NONE")
            .bind(("id", rid("sources", source.id)))
            .bind(("summary", summary.clone()))
            .await?
            .check()?;

        let _ = touch_notebook_last_activity(&self.db, source.notebook_id).await;
        self.notebook_context.evict(source.notebook_id).await;
        job.result = Some(summary);

        let owner_id = self.find_source_owner(source.id).await?;
        Ok(owner_id)
    }

    async fn process_notebook_summary(&self, job: &mut SourceJobRow) -> AppResult<Option<Uuid>> {
        let notebook_id = job
            .notebook_id
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing notebook_id")))?;

        let context = self.notebook_context.get_context(notebook_id, 20).await;
        if context.trim().is_empty() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "No sources available or content not yet indexed"
            )));
        }

        let summary_dto = self.summarize_notebook(&context).await?;
        let topics_opt: Option<Vec<String>> = (!summary_dto.topics.is_empty()).then_some(summary_dto.topics);

        self.db
            .query(
                r#"
                UPDATE $id
                SET summary = $summary,
                    summary_topics = $topics,
                    updated_at = time::now()
                RETURN NONE
                "#,
            )
            .bind(("id", rid("notebooks", notebook_id)))
            .bind(("summary", summary_dto.summary.clone()))
            .bind(("topics", topics_opt))
            .await?
            .check()?;

        job.result = Some(summary_dto.summary);
        self.notebook_context.evict(notebook_id).await;

        let owner_id = self.find_notebook_owner(notebook_id).await?;
        Ok(owner_id)
    }

    async fn find_source_owner(&self, source_id: Uuid) -> AppResult<Option<Uuid>> {
        let mut res = self
            .db
            .query("SELECT VALUE notebook.user FROM ONLY $id")
            .bind(("id", rid("sources", source_id)))
            .await?
            .check()?;
        let owner_rid: Option<RecordId> = res.take(0)?;
        owner_rid
            .as_ref()
            .map(record_id_to_uuid)
            .transpose()
            .map_err(Into::into)
    }

    async fn find_notebook_owner(&self, notebook_id: Uuid) -> AppResult<Option<Uuid>> {
        let mut res = self
            .db
            .query("SELECT VALUE user FROM ONLY $id")
            .bind(("id", rid("notebooks", notebook_id)))
            .await?
            .check()?;
        let owner_rid: Option<RecordId> = res.take(0)?;
        owner_rid
            .as_ref()
            .map(record_id_to_uuid)
            .transpose()
            .map_err(Into::into)
    }

    async fn summarize_in_chunks(&self, content: &str) -> AppResult<String> {
        if content.trim().is_empty() {
            return Ok(String::new());
        }

        let all_chunks = split_char_chunks(content, SUMMARY_CHUNK_SIZE);
        let chunks = select_uniform_chunks(&all_chunks, self.summary_max_chunks);
        if chunks.len() == 1 {
            return self.call_summary_chat(&chunks[0]).await;
        }

        let parallelism = self.summary_parallelism.min(chunks.len()).max(1);
        let started_at = Instant::now();
        tracing::info!(
            "Summarizing {} characters: {} chunks, {} selected, parallelism {}",
            content.chars().count(),
            all_chunks.len(),
            chunks.len(),
            parallelism
        );

        let results: Vec<AppResult<(usize, String)>> = stream::iter(chunks.into_iter().enumerate())
            .map(|(idx, chunk)| async move {
                let text = self.call_summary_chat(&chunk).await?;
                Ok((idx, text))
            })
            .buffer_unordered(parallelism)
            .collect()
            .await;

        let mut indexed = Vec::with_capacity(results.len());
        for res in results {
            indexed.push(res?);
        }
        indexed.sort_by_key(|(idx, _)| *idx);

        let intermediate: String = indexed
            .into_iter()
            .map(|(_, s)| format!("{s}\n\n"))
            .collect();

        let final_summary = self.call_summary_chat(&intermediate).await?;
        tracing::info!(
            "Source summary finished in {} ms",
            started_at.elapsed().as_millis()
        );
        Ok(final_summary)
    }

    async fn call_summary_chat(&self, user_content: &str) -> AppResult<String> {
        let resp = self
            .ai
            .complete(AiCompletionRequest {
                messages: vec![
                    AiMessage::system(SOURCE_SUMMARY_SYSTEM_PROMPT),
                    AiMessage::user(user_content),
                ],
                tools: Vec::new(),
                json_mode: false,
                reasoning_effort: None,
            })
            .await?;
        Ok(resp.content)
    }

    async fn summarize_notebook(&self, context: &str) -> AppResult<NotebookSummaryDTO> {
        let prompt_user = "Analyze the following materials and write a high-level summary that captures the central theme and core concepts of this subject matter:\n\n";
        let prompt_user_final = "Analyze the following materials (which are partial summaries) and write a single, cohesive high-level summary that captures the central theme and core concepts of the entire subject matter:\n\n";

        if context.chars().count() > SUMMARY_CHUNK_SIZE {
            let mut intermediate = String::new();
            for chunk in split_char_chunks(context, SUMMARY_CHUNK_SIZE) {
                let partial: SummaryResponse = complete_structured(
                    self.ai.as_ref(),
                    Some(NOTEBOOK_SUMMARY_SYSTEM_PROMPT),
                    &format!("{prompt_user}{chunk}"),
                    SUMMARY_SCHEMA,
                )
                .await?;
                if !partial.summary.is_empty() {
                    intermediate.push_str(&partial.summary);
                    intermediate.push_str("\n\n");
                }
            }

            return complete_structured(
                self.ai.as_ref(),
                Some(NOTEBOOK_SUMMARY_TOPICS_SYSTEM_PROMPT),
                &format!("{prompt_user_final}{intermediate}"),
                NOTEBOOK_SUMMARY_SCHEMA,
            )
            .await;
        }

        complete_structured(
            self.ai.as_ref(),
            Some(NOTEBOOK_SUMMARY_TOPICS_SYSTEM_PROMPT),
            &format!("{prompt_user}{context}"),
            NOTEBOOK_SUMMARY_SCHEMA,
        )
        .await
    }

    async fn publish_completion(
        &self,
        job: &SourceJobRow,
        job_type: SourceJobType,
        owner_id: Option<Uuid>,
    ) {
        let Some(owner_id) = owner_id else {
            return;
        };
        match job_type {
            SourceJobType::Extract | SourceJobType::SourceSummary => {
                let payload = self.source_event_payload(job, SourceStatus::Ready).await;
                self.realtime
                    .publish(owner_id, "source.updated", &payload)
                    .await;
            }
            SourceJobType::EmbedSource | SourceJobType::IndexGraph => {
                // Background semantic & knowledge-graph indexing enriches an already-READY source
                // without changing its user-visible lifecycle status.
            }
            SourceJobType::NotebookSummary => {
                if let Some(nb_id) = job.notebook_id {
                    self.realtime
                        .publish(
                            owner_id,
                            "summary.updated",
                            &json!({
                                "notebookId": nb_id.to_string(),
                                "summary": job.result.as_deref().unwrap_or("")
                            }),
                        )
                        .await;
                }
            }
        }
    }

    async fn publish_failure(&self, job: &SourceJobRow, job_type: SourceJobType) {
        if matches!(job_type, SourceJobType::EmbedSource | SourceJobType::IndexGraph) {
            // Source remains READY and searchable via BM25/hybrid even if background enrichment fails.
            return;
        }
        if job_type == SourceJobType::NotebookSummary {
            if let Some(nb_id) = job.notebook_id
                && let Ok(Some(owner_id)) = self.find_notebook_owner(nb_id).await
            {
                self.realtime
                    .publish(
                        owner_id,
                        "summary.updated",
                        &json!({
                            "notebookId": nb_id.to_string(),
                            "summary": ""
                        }),
                    )
                    .await;
            }
            return;
        }

        if let Some(source_id) = job.source_id
            && let Ok(Some(owner_id)) = self.find_source_owner(source_id).await
        {
            let payload = self.source_event_payload(job, SourceStatus::Failed).await;
            self.realtime
                .publish(owner_id, "source.updated", &payload)
                .await;
        }
    }

    async fn source_event_payload(
        &self,
        job: &SourceJobRow,
        fallback_status: SourceStatus,
    ) -> serde_json::Value {
        let status = if let Some(sid) = job.source_id {
            self.db
                .query("SELECT VALUE status FROM ONLY $id")
                .bind(("id", rid("sources", sid)))
                .await
                .ok()
                .and_then(|r| r.check().ok())
                .and_then(|mut r| r.take::<Option<String>>(0).ok())
                .flatten()
                .map(|s| SourceStatus::from_db_str(&s))
                .unwrap_or(fallback_status)
        } else {
            fallback_status
        };

        json!({
            "notebookId": job.notebook_id.map(|u| u.to_string()).unwrap_or_default(),
            "sourceId": job.source_id.map(|u| u.to_string()).unwrap_or_default(),
            "status": status.to_string(),
            "summary": job.result.as_deref().unwrap_or(""),
            "error": job.error_message.as_deref().unwrap_or(""),
        })
    }
}

pub(crate) fn is_retryable_job_error(err: &AppError) -> bool {
    match err {
        AppError::AiRetryable | AppError::Database(_) => true,
        AppError::AiFatal(status) => matches!(
            *status,
            StatusCode::TOO_MANY_REQUESTS
                | StatusCode::SERVICE_UNAVAILABLE
                | StatusCode::GATEWAY_TIMEOUT
                | StatusCode::BAD_GATEWAY
        ),
        _ => false,
    }
}

fn split_char_chunks(content: &str, chunk_size: usize) -> Vec<String> {
    let chars: Vec<char> = content.chars().collect();
    chars
        .chunks(chunk_size.max(1))
        .map(|slice| slice.iter().collect())
        .collect()
}

fn select_uniform_chunks(chunks: &[String], max_chunks: usize) -> Vec<String> {
    if max_chunks == 0 || chunks.len() <= max_chunks {
        return chunks.to_vec();
    }
    if max_chunks == 1 {
        return vec![chunks[0].clone()];
    }
    let mut selected = Vec::with_capacity(max_chunks);
    for i in 0..max_chunks {
        let idx = ((i as f64) * ((chunks.len() - 1) as f64) / ((max_chunks - 1) as f64)).round()
            as usize;
        selected.push(chunks[idx.min(chunks.len() - 1)].clone());
    }
    selected
}
