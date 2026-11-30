use crate::config::AppConfig;
use crate::services::ai::AiProvider;
use crate::services::auth_code::AuthCodeService;
use crate::services::chat_message::ChatMessageService;
use crate::services::chunk_indexing::ChunkIndexingService;
use crate::services::email::EmailSender;
use crate::services::example_questions::ExampleQuestionService;
use crate::services::extractor::ContentExtractor;
use crate::services::learning_memory::LearningMemoryService;
use crate::services::notebook_context::NotebookContextService;
use crate::services::rate_limit::RateLimitService;
use crate::services::retrieval::RetrievalService;
use crate::services::source_jobs::SourceJobService;
use crate::services::sse_notifications::SseNotificationService;
use crate::services::token::TokenService;
use crate::services::tools_generation::ToolsGenerationService;
use metrics_exporter_prometheus::PrometheusHandle;
use redis::aio::ConnectionManager;
use sqlx::MySqlPool;
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub pool: MySqlPool,
    pub redis: ConnectionManager,
    pub prometheus: PrometheusHandle,
    pub ai: Arc<dyn AiProvider>,
    pub extractor: Arc<dyn ContentExtractor>,
    pub email_sender: Arc<dyn EmailSender>,
    pub token_service: TokenService,
    pub rate_limit: RateLimitService,
    pub auth_code: AuthCodeService,
    pub sse_notifications: SseNotificationService,
    pub chunk_indexing: ChunkIndexingService,
    pub retrieval: RetrievalService,
    pub notebook_context: NotebookContextService,
    pub example_questions: ExampleQuestionService,
    pub learning_memory: LearningMemoryService,
    pub chat_messages: ChatMessageService,
    pub source_jobs: SourceJobService,
    pub tools_generation: ToolsGenerationService,
}

impl AppState {
    pub fn build(
        config: AppConfig,
        pool: MySqlPool,
        redis: ConnectionManager,
        prometheus: PrometheusHandle,
        ai: Arc<dyn AiProvider>,
        extractor: Arc<dyn ContentExtractor>,
        email_sender: Arc<dyn EmailSender>,
    ) -> Self {
        let token_service = TokenService::new(redis.clone(), &config);
        let rate_limit = RateLimitService::new(redis.clone(), &config);
        let auth_code = AuthCodeService::new(
            pool.clone(),
            redis.clone(),
            token_service.clone(),
            email_sender.clone(),
            rate_limit.clone(),
            &config,
        );
        let sse_notifications = SseNotificationService::new(redis.clone());
        let chunk_indexing = ChunkIndexingService::new(pool.clone());
        let retrieval = RetrievalService::new(pool.clone());
        let notebook_context = NotebookContextService::new(pool.clone(), retrieval.clone());
        let example_questions =
            ExampleQuestionService::new(notebook_context.clone(), ai.clone());
        let learning_memory =
            LearningMemoryService::new(pool.clone(), sse_notifications.clone());
        let chat_messages = ChatMessageService::new(pool.clone());
        let source_jobs = SourceJobService::new(
            pool.clone(),
            extractor.clone(),
            chunk_indexing.clone(),
            notebook_context.clone(),
            ai.clone(),
            sse_notifications.clone(),
            &config,
        );
        let tools_generation = ToolsGenerationService::new(
            pool.clone(),
            retrieval.clone(),
            notebook_context.clone(),
            learning_memory.clone(),
            sse_notifications.clone(),
            ai.clone(),
            &config,
        );

        Self {
            config: Arc::new(config),
            pool,
            redis,
            prometheus,
            ai,
            extractor,
            email_sender,
            token_service,
            rate_limit,
            auth_code,
            sse_notifications,
            chunk_indexing,
            retrieval,
            notebook_context,
            example_questions,
            learning_memory,
            chat_messages,
            source_jobs,
            tools_generation,
        }
    }
}
