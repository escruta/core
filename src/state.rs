use crate::config::AppConfig;
use crate::db::Db;
use crate::services::ai::AiProvider;
use crate::services::auth_code::AuthCodeService;
use crate::services::chat_message::ChatMessageService;
use crate::services::chunk_indexing::ChunkIndexingService;
use crate::services::email::EmailSender;
use crate::services::embedding::EmbeddingProvider;
use crate::services::example_questions::ExampleQuestionService;
use crate::services::extractor::ContentExtractor;
use crate::services::graph_rag::GraphRagService;
use crate::services::learning_memory::LearningMemoryService;
use crate::services::notebook_context::NotebookContextService;
use crate::services::queue::JobQueue;
use crate::services::rate_limit::RateLimitService;
use crate::services::realtime::{LocalWsRealtimeHub, RealtimePublisher, RealtimeService};
use crate::services::retrieval::RetrievalService;
use crate::services::source_jobs::SourceJobService;
use crate::services::storage::BlobStorage;
use crate::services::token::TokenService;
use crate::services::tools_generation::ToolsGenerationService;
use crate::services::web_search::{WebSearchService, build_web_search_service};
use std::sync::Arc;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub db: Db,
    pub blob_storage: Arc<dyn BlobStorage>,
    pub job_queue: Arc<dyn JobQueue>,
    pub ai: Arc<dyn AiProvider>,
    pub embedding: Arc<dyn EmbeddingProvider>,
    pub extractor: Arc<dyn ContentExtractor>,
    pub web_search: Option<Arc<dyn WebSearchService>>,
    pub email_sender: Arc<dyn EmailSender>,
    pub token_service: TokenService,
    pub rate_limit: RateLimitService,
    pub auth_code: AuthCodeService,
    pub realtime: RealtimeService,
    pub chunk_indexing: ChunkIndexingService,
    pub retrieval: RetrievalService,
    pub graph_rag: GraphRagService,
    pub notebook_context: NotebookContextService,
    pub example_questions: ExampleQuestionService,
    pub learning_memory: LearningMemoryService,
    pub chat_messages: ChatMessageService,
    pub source_jobs: SourceJobService,
    pub tools_generation: ToolsGenerationService,
}

impl AppState {
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        config: AppConfig,
        db: Db,
        blob_storage: Arc<dyn BlobStorage>,
        job_queue: Arc<dyn JobQueue>,
        realtime_publisher: Arc<dyn RealtimePublisher>,
        local_ws_hub: Option<LocalWsRealtimeHub>,
        ai: Arc<dyn AiProvider>,
        embedding: Arc<dyn EmbeddingProvider>,
        extractor: Arc<dyn ContentExtractor>,
        email_sender: Arc<dyn EmailSender>,
    ) -> Self {
        let token_service = TokenService::new(db.clone(), &config);
        let rate_limit = RateLimitService::new(db.clone(), &config);
        let auth_code = AuthCodeService::new(
            db.clone(),
            token_service.clone(),
            email_sender.clone(),
            rate_limit.clone(),
            &config,
        );
        let realtime = RealtimeService::new(realtime_publisher, local_ws_hub, &config);
        let chunk_indexing = ChunkIndexingService::new(db.clone());
        let retrieval = RetrievalService::new(db.clone(), embedding.clone());
        let graph_rag = GraphRagService::new(db.clone(), ai.clone(), embedding.clone(), &config);
        let notebook_context = NotebookContextService::new(db.clone(), retrieval.clone());
        let example_questions = ExampleQuestionService::new(notebook_context.clone(), ai.clone());
        let learning_memory = LearningMemoryService::new(db.clone(), realtime.clone());
        let chat_messages = ChatMessageService::new(db.clone());
        let source_jobs = SourceJobService::new(
            db.clone(),
            blob_storage.clone(),
            job_queue.clone(),
            extractor.clone(),
            chunk_indexing.clone(),
            graph_rag.clone(),
            notebook_context.clone(),
            ai.clone(),
            embedding.clone(),
            realtime.clone(),
            &config,
        );
        let tools_generation = ToolsGenerationService::new(
            db.clone(),
            job_queue.clone(),
            retrieval.clone(),
            notebook_context.clone(),
            learning_memory.clone(),
            realtime.clone(),
            ai.clone(),
        );
        let web_search = build_web_search_service(&config);

        Self {
            config: Arc::new(config),
            db,
            blob_storage,
            job_queue,
            ai,
            embedding,
            extractor,
            web_search,
            email_sender,
            token_service,
            rate_limit,
            auth_code,
            realtime,
            chunk_indexing,
            retrieval,
            graph_rag,
            notebook_context,
            example_questions,
            learning_memory,
            chat_messages,
            source_jobs,
            tools_generation,
        }
    }
}
