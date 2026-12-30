use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use escruta_core::config::{AppConfig, EmbeddingIndexType};
use escruta_core::db;
use escruta_core::error::{AppError, AppResult};
use escruta_core::models::{
    DetailLevel, Difficulty, ExtractorResponse, Flashcard, FlashcardsResponse, GenerationOptions,
    JobType, MindMapBranch, MindMapResponse, Question, QuestionnaireResponse, StudyGuideResponse,
};
use escruta_core::routes::build_router;
use escruta_core::services::ai::{
    AiCompletionRequest, AiCompletionResponse, AiFunctionCall, AiProvider, AiStreamChunk,
    AiToolCall,
};
use escruta_core::services::email::EmailSender;
use escruta_core::services::embedding::{EmbeddingProvider, NoopEmbeddingProvider};
use escruta_core::services::extractor::ContentExtractor;
use escruta_core::services::queue::{JobQueue, QueueJobKind, QueueJobMessage};
use escruta_core::services::realtime::RealtimePublisher;
use escruta_core::services::storage::{BlobStorage, INTERNAL_SECRET_HEADER};
use escruta_core::services::web_search::{WebSearchResult, WebSearchService};
use escruta_core::state::AppState;
use http_body_util::BodyExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tower::ServiceExt;
use uuid::Uuid;

// ======================== Test Doubles ========================

#[derive(Default)]
struct MockEmailSender {
    codes: Mutex<HashMap<String, String>>,
}

impl MockEmailSender {
    fn last_code(&self, email: &str) -> Option<String> {
        self.codes.lock().get(&email.to_lowercase()).cloned()
    }
}

#[async_trait]
impl EmailSender for MockEmailSender {
    async fn send_verification_code(&self, email: &str, code: &str) -> AppResult<()> {
        self.codes
            .lock()
            .insert(email.to_lowercase(), code.to_string());
        Ok(())
    }
}

#[derive(Default)]
struct MockContentExtractor {
    extract_responses: Mutex<HashMap<String, ExtractorResponse>>,
}

#[async_trait]
impl ContentExtractor for MockContentExtractor {
    async fn extract_bytes(&self, _bytes: Vec<u8>, filename: &str) -> AppResult<ExtractorResponse> {
        Ok(self
            .extract_responses
            .lock()
            .get(filename)
            .cloned()
            .unwrap_or(ExtractorResponse {
                title: Some(filename.to_string()),
                content: Some(format!("Extracted content from file {filename}.")),
            }))
    }

    async fn extract_url(&self, url: &str) -> AppResult<ExtractorResponse> {
        Ok(self
            .extract_responses
            .lock()
            .get(url)
            .cloned()
            .unwrap_or(ExtractorResponse {
                title: Some("Extracted Web Title".to_string()),
                content: Some(format!("Extracted markdown content from {url}.")),
            }))
    }
}

#[derive(Default)]
struct MockWebSearchService {
    calls: Mutex<Vec<(String, usize, Option<String>)>>,
    fail: Mutex<bool>,
}

#[async_trait]
impl WebSearchService for MockWebSearchService {
    fn provider_name(&self) -> &'static str {
        "mock-search"
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        purpose: Option<&str>,
    ) -> AppResult<Vec<WebSearchResult>> {
        self.calls.lock().push((
            query.to_string(),
            limit,
            purpose.map(ToString::to_string),
        ));
        if *self.fail.lock() {
            return Err(AppError::Internal(anyhow::anyhow!(
                "provider temporarily unavailable"
            )));
        }
        Ok((0..limit)
            .map(|index| WebSearchResult {
                title: format!("Result {} for {query}", index + 1),
                url: format!("https://example.com/{index}"),
                snippet: format!("Snippet {}", index + 1),
                site_name: Some("example.com".to_string()),
                published_date: (index == 0).then(|| "2026-01-01".to_string()),
            })
            .collect())
    }
}

enum ScriptedStep {
    Complete(AiCompletionResponse),
    Stream(Vec<AiStreamChunk>),
    Error(AppError),
}

#[derive(Default)]
struct MockAiProvider {
    queue: Mutex<VecDeque<ScriptedStep>>,
    recorded_prompts: Mutex<Vec<AiCompletionRequest>>,
}

impl MockAiProvider {
    fn push_complete(&self, resp: AiCompletionResponse) {
        self.queue.lock().push_back(ScriptedStep::Complete(resp));
    }

    fn push_stream(&self, chunks: Vec<AiStreamChunk>) {
        self.queue.lock().push_back(ScriptedStep::Stream(chunks));
    }

    fn push_error(&self, err: AppError) {
        self.queue.lock().push_back(ScriptedStep::Error(err));
    }

    fn clear(&self) {
        self.queue.lock().clear();
        self.recorded_prompts.lock().clear();
    }

    fn take_prompts(&self) -> Vec<AiCompletionRequest> {
        std::mem::take(&mut *self.recorded_prompts.lock())
    }
}

#[async_trait]
impl AiProvider for MockAiProvider {
    async fn complete(&self, request: AiCompletionRequest) -> AppResult<AiCompletionResponse> {
        self.recorded_prompts.lock().push(request);
        let next = self.queue.lock().pop_front();
        match next {
            Some(ScriptedStep::Complete(resp)) => Ok(resp),
            Some(ScriptedStep::Error(err)) => Err(err),
            _ => Ok(AiCompletionResponse {
                content: "Default mock reply".to_string(),
                reasoning_content: None,
                tool_calls: Vec::new(),
            }),
        }
    }

    async fn stream(
        &self,
        request: AiCompletionRequest,
    ) -> AppResult<mpsc::UnboundedReceiver<AppResult<AiStreamChunk>>> {
        self.recorded_prompts.lock().push(request);
        let next = self.queue.lock().pop_front();
        let (tx, rx) = mpsc::unbounded_channel();
        match next {
            Some(ScriptedStep::Stream(chunks)) => {
                for chunk in chunks {
                    let _ = tx.send(Ok(chunk));
                }
            }
            Some(ScriptedStep::Complete(resp)) => {
                if let Some(r) = resp.reasoning_content {
                    let _ = tx.send(Ok(AiStreamChunk::Reasoning(r)));
                }
                if !resp.content.is_empty() {
                    let _ = tx.send(Ok(AiStreamChunk::Content(resp.content)));
                }
                if !resp.tool_calls.is_empty() {
                    let _ = tx.send(Ok(AiStreamChunk::ToolCalls(resp.tool_calls)));
                }
                let _ = tx.send(Ok(AiStreamChunk::Done));
            }
            Some(ScriptedStep::Error(err)) => {
                return Err(err);
            }
            None => {
                let _ = tx.send(Ok(AiStreamChunk::Content("Default streamed reply".to_string())));
                let _ = tx.send(Ok(AiStreamChunk::Done));
            }
        }
        Ok(rx)
    }
}

struct MockEmbeddingProvider {
    model: String,
    fail: Mutex<bool>,
    calls: Mutex<Vec<Vec<String>>>,
}

impl MockEmbeddingProvider {
    fn new(model: &str) -> Self {
        Self {
            model: model.to_string(),
            fail: Mutex::new(false),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn set_fail(&self, fail: bool) {
        *self.fail.lock() = fail;
    }

    fn call_count(&self) -> usize {
        self.calls.lock().len()
    }

    fn embed_text(text: &str) -> Vec<f32> {
        let lower = text.to_lowercase();
        let quantum = if lower.contains("photon")
            || lower.contains("bell")
            || lower.contains("cuántico")
            || lower.contains("entrelazamiento")
            || lower.contains("qubit")
        {
            1.0
        } else {
            0.05
        };
        let biology = if lower.contains("dna")
            || lower.contains("helicase")
            || lower.contains("ribosoma")
            || lower.contains("genética")
        {
            1.0
        } else {
            0.05
        };
        let databases = if lower.contains("surrealdb")
            || lower.contains("bm25")
            || lower.contains("transactional")
            || lower.contains("base de datos")
        {
            1.0
        } else {
            0.05
        };
        let history = if lower.contains("rome")
            || lower.contains("empire")
            || lower.contains("imperio")
        {
            1.0
        } else {
            0.05
        };
        vec![quantum, biology, databases, history]
    }
}

#[async_trait]
impl EmbeddingProvider for MockEmbeddingProvider {
    fn is_enabled(&self) -> bool {
        true
    }

    fn model_name(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        4
    }

    async fn embed_batch(&self, inputs: &[String]) -> AppResult<Vec<Vec<f32>>> {
        self.calls.lock().push(inputs.to_vec());
        if *self.fail.lock() {
            return Err(AppError::AiRetryable);
        }
        Ok(inputs.iter().map(|s| Self::embed_text(s)).collect())
    }
}

#[derive(Default)]
struct RecordingRealtimePublisher {
    events: Mutex<Vec<(Uuid, String, Value)>>,
}

impl RecordingRealtimePublisher {
    fn events(&self) -> Vec<(Uuid, String, Value)> {
        self.events.lock().clone()
    }
}

#[async_trait]
impl RealtimePublisher for RecordingRealtimePublisher {
    async fn publish(&self, user_id: Uuid, event_name: &str, data: Value) {
        self.events
            .lock()
            .push((user_id, event_name.to_string(), data));
    }
}

#[derive(Default)]
struct TestBlobStorage {
    objects: Mutex<HashMap<String, Vec<u8>>>,
}

impl TestBlobStorage {
    fn new() -> Self {
        Self::default()
    }

    fn len(&self) -> usize {
        self.objects.lock().len()
    }

    fn is_empty(&self) -> bool {
        self.objects.lock().is_empty()
    }
}

#[async_trait]
impl BlobStorage for TestBlobStorage {
    async fn put(
        &self,
        key: &str,
        data: bytes::Bytes,
        _content_type: Option<&str>,
    ) -> AppResult<()> {
        self.objects.lock().insert(key.to_string(), data.to_vec());
        Ok(())
    }

    async fn get(&self, key: &str) -> AppResult<Option<Vec<u8>>> {
        Ok(self.objects.lock().get(key).cloned())
    }

    async fn delete(&self, key: &str) -> AppResult<()> {
        self.objects.lock().remove(key);
        Ok(())
    }
}

struct RecordingJobQueue {
    tx: Option<mpsc::UnboundedSender<QueueJobMessage>>,
    recorded: Mutex<Vec<QueueJobMessage>>,
}

impl RecordingJobQueue {
    fn manual() -> Self {
        Self {
            tx: None,
            recorded: Mutex::new(Vec::new()),
        }
    }

    fn auto_dispatch() -> (Self, mpsc::UnboundedReceiver<QueueJobMessage>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                tx: Some(tx),
                recorded: Mutex::new(Vec::new()),
            },
            rx,
        )
    }

    fn take_messages(&self) -> Vec<QueueJobMessage> {
        std::mem::take(&mut *self.recorded.lock())
    }
}

#[async_trait]
impl JobQueue for RecordingJobQueue {
    async fn enqueue(&self, message: QueueJobMessage) -> AppResult<()> {
        self.recorded.lock().push(message.clone());
        if let Some(ref tx) = self.tx {
            let _ = tx.send(message);
        }
        Ok(())
    }
}

// ======================== Test Harness ========================

struct TestEnv {
    app: Router,
    state: AppState,
    email: Arc<MockEmailSender>,
    ai: Arc<MockAiProvider>,
    extractor: Arc<MockContentExtractor>,
    blobs: Arc<TestBlobStorage>,
    queue: Arc<RecordingJobQueue>,
    realtime: Arc<RecordingRealtimePublisher>,
}

async fn setup_test_env() -> TestEnv {
    setup_test_env_inner(false, true, Arc::new(NoopEmbeddingProvider), None, false).await
}

async fn setup_test_env_with_rate_limit(rate_limit_enabled: bool) -> TestEnv {
    setup_test_env_inner(
        rate_limit_enabled,
        true,
        Arc::new(NoopEmbeddingProvider),
        None,
        false,
    )
    .await
}

async fn setup_test_env_manual_queue() -> TestEnv {
    setup_test_env_inner(false, false, Arc::new(NoopEmbeddingProvider), None, false).await
}

async fn setup_test_env_with_embeddings(
    embedding: Arc<dyn EmbeddingProvider>,
    index_type: EmbeddingIndexType,
    auto_consume_queue: bool,
) -> TestEnv {
    setup_test_env_inner(false, auto_consume_queue, embedding, Some(index_type), false).await
}

async fn setup_test_env_with_graph_rag(
    embedding: Arc<dyn EmbeddingProvider>,
    index_type: Option<EmbeddingIndexType>,
    auto_consume_queue: bool,
) -> TestEnv {
    setup_test_env_inner(false, auto_consume_queue, embedding, index_type, true).await
}

async fn setup_test_env_inner(
    rate_limit_enabled: bool,
    auto_consume_queue: bool,
    embedding: Arc<dyn EmbeddingProvider>,
    vector_index_type: Option<EmbeddingIndexType>,
    graph_rag_enabled: bool,
) -> TestEnv {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
    let mut config = AppConfig::from_lookup(|_| None);
    let default_url = if cfg!(feature = "embedded") {
        "mem://"
    } else {
        "http://127.0.0.1:8000"
    };
    config.db_url = std::env::var("ESCRUTA_TEST_DB_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_url.to_string());
    config.db_namespace = std::env::var("ESCRUTA_TEST_DB_NAMESPACE")
        .unwrap_or_else(|_| "test".to_string());
    // Isolate every test in its own database so tests run in parallel cleanly.
    config.db_database = std::env::var("ESCRUTA_TEST_DB_DATABASE")
        .unwrap_or_else(|_| format!("escruta_test_{}", Uuid::new_v4().simple()));
    config.db_user =
        std::env::var("ESCRUTA_TEST_DB_USER").unwrap_or_else(|_| "root".to_string());
    config.db_password =
        std::env::var("ESCRUTA_TEST_DB_PASSWORD").unwrap_or_else(|_| "root".to_string());
    config.db_token = std::env::var("ESCRUTA_TEST_DB_TOKEN").unwrap_or_default();
    config.internal_secret = "test-internal-secret".to_string();
    config.rate_limit_enabled = rate_limit_enabled;
    config.rate_limit_auth = 2;
    config.rate_limit_window_seconds = 60;
    config.graph_rag_enabled = graph_rag_enabled;

    let database = db::connect(&config)
        .await
        .expect("SurrealDB 4 must be reachable for integration tests (start via `docker compose up -d` or pass `--features embedded`)");

    db::run_migrations(&database)
        .await
        .expect("SurrealDB 4 migrations should run cleanly");

    if let Some(index_type) = vector_index_type {
        config.embedding_model = embedding.model_name().to_string();
        config.embedding_dimensions = embedding.dimensions().max(1);
        config.embedding_index_type = index_type;
        db::ensure_vector_index(&database, &config)
            .await
            .expect("SurrealDB 4 vector index should provision cleanly");
    }

    let ai = Arc::new(MockAiProvider::default());
    let extractor = Arc::new(MockContentExtractor::default());
    let email = Arc::new(MockEmailSender::default());
    let blobs = Arc::new(TestBlobStorage::new());
    let realtime = Arc::new(RecordingRealtimePublisher::default());

    let (queue, maybe_rx) = if auto_consume_queue {
        let (q, rx) = RecordingJobQueue::auto_dispatch();
        (Arc::new(q), Some(rx))
    } else {
        (Arc::new(RecordingJobQueue::manual()), None)
    };

    let state = AppState::build(
        config.clone(),
        database,
        blobs.clone(),
        queue.clone(),
        realtime.clone(),
        ai.clone(),
        embedding,
        extractor.clone(),
        email.clone(),
    );
    let app = build_router(state.clone());

    if let Some(mut rx) = maybe_rx {
        let worker_app = app.clone();
        let secret = config.internal_secret.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let app_clone = worker_app.clone();
                let secret_clone = secret.clone();
                tokio::spawn(async move {
                    let uri = match msg.kind {
                        QueueJobKind::Source => format!("/internal/jobs/source/{}", msg.job_id),
                        QueueJobKind::Tool => format!("/internal/jobs/tool/{}", msg.job_id),
                    };
                    let req = Request::builder()
                        .method(Method::POST)
                        .uri(uri)
                        .header(INTERNAL_SECRET_HEADER, secret_clone)
                        .body(Body::empty())
                        .unwrap();
                    let _ = app_clone.oneshot(req).await;
                });
            }
        });
    }

    TestEnv {
        app,
        state,
        email,
        ai,
        extractor,
        blobs,
        queue,
        realtime,
    }
}

async fn send_json(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, String) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header("Authorization", format!("Bearer {t}"));
    }
    let req = if let Some(b) = body {
        builder
            .header("Content-Type", "application/json")
            .body(Body::from(serde_json::to_vec(&b).unwrap()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };

    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, text)
}

async fn register_user(env: &TestEnv, name: &str) -> (String, String) {
    let email = format!("test-{}@example.com", Uuid::new_v4());

    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/auth/request-code",
        None,
        Some(json!({ "email": email })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let code = env.email.last_code(&email).expect("OTP code should be sent");

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/auth/verify-code",
        None,
        Some(json!({ "email": email, "code": code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let verify_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(verify_json["newUser"], true);
    let verif_token = verify_json["verificationToken"].as_str().unwrap().to_string();

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/auth/complete-registration",
        None,
        Some(json!({
            "email": email,
            "verificationToken": verif_token,
            "name": name
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let reg_json: Value = serde_json::from_str(&body).unwrap();
    let token = reg_json["token"].as_str().unwrap().to_string();
    (email, token)
}

// ======================== Integration Tests ========================

#[tokio::test]
async fn user_journey_auth_sessions_and_chat_branching() {
    let env = setup_test_env().await;

    // 0. Public endpoints
    let (status, body) = send_json(&env.app, Method::GET, "/", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Hello, from the Escruta backend"));

    let (status, body) = send_json(&env.app, Method::GET, "/actuator/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("UP"));

    // Invalid email rejected with 400 ProblemDetail
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/auth/request-code",
        None,
        Some(json!({ "email": "not-an-email" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 1. Register user
    let (user_email, token) = register_user(&env, "Integration Test User").await;

    // 2. Introspect token
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/auth/introspect?token={token}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let introspect: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(introspect["active"], true);
    assert!(introspect["sub"].is_string());

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/auth/introspect?token=invalid-token",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["active"], false);

    // 3. Protected endpoint without token fails with 401
    let (status, _) = send_json(&env.app, Method::GET, "/users/me", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 4. Get profile & change name
    let (status, body) = send_json(&env.app, Method::GET, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let me: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(me["email"], user_email);
    assert_eq!(me["name"], "Integration Test User");

    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/users/change-name?newName=Updated%20Name",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = send_json(&env.app, Method::GET, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["name"], "Updated Name");

    // 5. Login existing user + wrong code fails
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/auth/request-code",
        None,
        Some(json!({ "email": user_email })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let login_code = env.email.last_code(&user_email).unwrap();

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/auth/verify-code",
        None,
        Some(json!({ "email": user_email, "code": login_code })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let login_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(login_json["newUser"], false);
    assert!(login_json["session"]["token"].is_string());

    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/auth/request-code",
        None,
        Some(json!({ "email": user_email })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/auth/verify-code",
        None,
        Some(json!({ "email": user_email, "code": "000000" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 6. List sessions & revoke other sessions
    let (status, body) = send_json(&env.app, Method::GET, "/sessions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let sessions: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert!(sessions.len() >= 2);
    assert!(sessions.iter().any(|s| s["current"] == true));

    let (status, _) = send_json(&env.app, Method::DELETE, "/sessions", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send_json(&env.app, Method::GET, "/sessions", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Vec<Value>>(&body).unwrap().len(), 1);

    // 7. Create notebook
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "icon": "📓", "title": "My First Notebook", "folderId": null })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 8. Sync chat
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: "Respuesta de prueba".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat"),
        Some(&token),
        Some(json!({ "userInput": "¿Qué es esto?" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["content"],
        "Respuesta de prueba"
    );

    // 9. Stream chat with reasoning + answer & verify Spring-exact SSE format
    env.ai.clear();
    env.ai.push_stream(vec![
        AiStreamChunk::Reasoning("Analizando las fuentes...".to_string()),
        AiStreamChunk::Content("Respuesta final".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, sse_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat/stream"),
        Some(&token),
        Some(json!({ "userInput": "Explica esto" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(sse_body.contains("event:step\ndata:"));
    assert!(sse_body.contains("event:thought\ndata:"));
    assert!(sse_body.contains("Analizando las fuentes..."));
    // Verify NO leading space after `data:` for tokens!
    assert!(sse_body.contains("event:token\ndata:Respuesta final\n\n"));

    let conv_id = extract_conversation_id_from_sse(&sse_body);
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/conversations/{conv_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let conv_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(conv_json["messages"][1]["content"], "Respuesta final");
    assert_eq!(conv_json["messages"][1]["thinkingSteps"][0]["type"], "thought");
    assert_eq!(
        conv_json["messages"][1]["thinkingSteps"][0]["detail"],
        "Analizando las fuentes..."
    );
    assert_eq!(conv_json["messages"][1]["thinkingSteps"][1]["type"], "text");
    assert_eq!(
        conv_json["messages"][1]["thinkingSteps"][1]["detail"],
        "Respuesta final"
    );

    // 10. Branching: Turn 1, Turn 2, Regenerate, Select version, Edit root message
    env.ai.clear();
    env.ai.push_stream(vec![
        AiStreamChunk::Content("Primera respuesta".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, sse1) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat/stream"),
        Some(&token),
        Some(json!({ "userInput": "Primera pregunta" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(sse1.contains("userMessageId"));
    assert!(sse1.contains("assistantMessageId"));
    let branch_conv_id = extract_conversation_id_from_sse(&sse1);

    env.ai.push_stream(vec![
        AiStreamChunk::Content("Segunda respuesta".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat/stream"),
        Some(&token),
        Some(json!({ "userInput": "Segunda pregunta", "conversationId": branch_conv_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}"),
        Some(&token),
        None,
    )
    .await;
    let conv: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(conv["messages"].as_array().unwrap().len(), 4);
    let first_user_id = conv["messages"][0]["id"].as_i64().unwrap();
    let second_assistant_id = conv["messages"][3]["id"].as_i64().unwrap();

    // Regenerate second assistant response
    env.ai.push_stream(vec![
        AiStreamChunk::Content("Segunda respuesta regenerada".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, regen_sse) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/{second_assistant_id}/regenerate/stream"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(regen_sse.contains("Segunda respuesta regenerada"));

    let (_, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}"),
        Some(&token),
        None,
    )
    .await;
    let after_regen: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after_regen["messages"][3]["content"], "Segunda respuesta regenerada");
    assert_eq!(
        after_regen["messages"][3]["siblingIds"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let regen_assistant_id = after_regen["messages"][3]["id"].as_i64().unwrap();

    // Select original version and back
    let (status, body) = send_json(
        &env.app,
        Method::PATCH,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/{second_assistant_id}/select"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["messages"][3]["content"],
        "Segunda respuesta"
    );

    let (status, body) = send_json(
        &env.app,
        Method::PATCH,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/{regen_assistant_id}/select"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["messages"][3]["content"],
        "Segunda respuesta regenerada"
    );

    // Edit first user message
    env.ai.push_stream(vec![
        AiStreamChunk::Content("Respuesta tras editar".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, edit_sse) = send_json(
        &env.app,
        Method::PUT,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/{first_user_id}/stream"),
        Some(&token),
        Some(json!({ "userInput": "Primera pregunta editada" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(edit_sse.contains("Respuesta tras editar"));

    let (_, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}"),
        Some(&token),
        None,
    )
    .await;
    let after_edit: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after_edit["messages"].as_array().unwrap().len(), 2);
    assert_eq!(after_edit["messages"][0]["content"], "Primera pregunta editada");
    assert_eq!(after_edit["messages"][0]["siblingIds"].as_array().unwrap().len(), 2);
    let assistant_after_edit_id = after_edit["messages"][1]["id"].as_i64().unwrap();

    // Selecting original root message restores 4-message branch
    let (status, body) = send_json(
        &env.app,
        Method::PATCH,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/{first_user_id}/select"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let restored: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(restored["messages"].as_array().unwrap().len(), 4);
    assert_eq!(restored["messages"][3]["content"], "Segunda respuesta regenerada");

    // Editing assistant message returns 400
    let (status, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/{assistant_after_edit_id}/stream"),
        Some(&token),
        Some(json!({ "userInput": "Intento inválido" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Regenerating non-existent message returns 404
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/conversations/{branch_conv_id}/messages/999999/regenerate/stream"),
        Some(&token),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Logout invalidates token
    let (status, _) = send_json(&env.app, Method::POST, "/logout", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = send_json(&env.app, Method::GET, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn agentic_tool_calls_and_ownership_and_groups() {
    let env = setup_test_env().await;
    let (_, token_a) = register_user(&env, "Owner A").await;
    let (_, token_b) = register_user(&env, "Intruder B").await;

    // Create notebook & folder
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/folders",
        Some(&token_a),
        Some(json!({ "title": "Physics", "color": "#3b82f6" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token_a),
        Some(json!({ "icon": "⚛️", "title": "Quantum Mechanics", "folderId": folder_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // User B is forbidden from User A's notebook endpoints
    for uri in [
        format!("/notebooks/{nb_id}"),
        format!("/notebooks/{nb_id}/sources"),
        format!("/notebooks/{nb_id}/note-groups"),
        format!("/notebooks/{nb_id}/tools/jobs"),
        format!("/notebooks/{nb_id}/learning-memory"),
    ] {
        let (status, _) = send_json(&env.app, Method::GET, &uri, Some(&token_b), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "expected 403 on {uri}");
    }

    // Create note group, add note, delete group -> note survives with groupId: null
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/note-groups"),
        Some(&token_a),
        Some(json!({ "title": "Ideas", "color": "#10b981" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let note_group_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/notes",
        Some(&token_a),
        Some(json!({
            "notebookId": nb_id,
            "title": "Grouped note",
            "content": "Note body",
            "groupId": note_group_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let note_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb_id}/note-groups/{note_group_id}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notes/{note_id}"),
        Some(&token_a),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(serde_json::from_str::<Value>(&body).unwrap()["groupId"].is_null());

    // Create a text source and wait for async extract/chunk indexing to finish
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token_a),
        Some(json!({
            "title": "Bell Theorem Lecture",
            "content": "Bell's theorem demonstrates that local hidden variables cannot reproduce quantum entanglement predictions. HTTP 429 Too Many Requests is also mentioned here."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let source_json: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(source_json["type"], "Text");
    let source_id = source_json["id"].as_str().unwrap().to_string();

    // Poll until source becomes READY
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, sbody) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb_id}/sources/{source_id}"),
            Some(&token_a),
            None,
        )
        .await;
        if serde_json::from_str::<Value>(&sbody).unwrap()["status"] == "READY" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "source did not become READY in time"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Verify YouTube URLs are rejected
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources"),
        Some(&token_a),
        Some(json!({ "link": "https://www.youtube.com/watch?v=dQw4w9WgXcQ" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Create Website URL source and verify JSON type is "Website"
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources"),
        Some(&token_a),
        Some(json!({ "link": "https://example.com/quantum-notes" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["type"],
        "Website"
    );

    // Exercise multi-round agentic tool calling in /chat (searchExactMatch + calculate)
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: String::new(),
        reasoning_content: Some("Let me search and compute".to_string()),
        tool_calls: vec![
            AiToolCall {
                id: "call_1".to_string(),
                call_type: "function".to_string(),
                function: AiFunctionCall {
                    name: "searchExactMatch".to_string(),
                    arguments: json!({
                        "phrase": "429 Too Many",
                        "rationale": "Find exact HTTP code"
                    })
                    .to_string(),
                },
            },
            AiToolCall {
                id: "call_2".to_string(),
                call_type: "function".to_string(),
                function: AiFunctionCall {
                    name: "calculate".to_string(),
                    arguments: json!({
                        "expression": "(120 + 30) / 4",
                        "rationale": "Compute average"
                    })
                    .to_string(),
                },
            },
        ],
    });
    env.ai.push_complete(AiCompletionResponse {
        content: "The exact code is 429 and the result is 37.5.".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat"),
        Some(&token_a),
        Some(json!({ "userInput": "Find 429 and compute (120+30)/4" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reply: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        reply["content"],
        "The exact code is 429 and the result is 37.5."
    );
    assert_eq!(reply["citedSources"].as_array().unwrap().len(), 1);
    let steps = reply["thinkingSteps"].as_array().unwrap();
    assert!(steps.iter().any(|s| s["type"] == "search" && s["status"] == "done"));
    assert!(steps
        .iter()
        .any(|s| s["type"] == "calculate" && s["result"] == "= 37.5"));
}

#[tokio::test]
async fn tools_generation_and_learning_memory_full_lifecycle() {
    let env = setup_test_env().await;
    let (_, token) = register_user(&env, "Studio Learner").await;

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "icon": "🧬", "title": "Molecular Biology" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id_str = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nb_id = Uuid::parse_str(&nb_id_str).unwrap();

    // 1. Learning memory starts empty without creating DB row
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/learning-memory"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mem: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(mem["enabled"], true);
    assert_eq!(mem["proficiencyLevel"], "AUTO");

    // 2. Update learning memory (dedupes & moves conflicting concepts)
    let (status, body) = send_json(
        &env.app,
        Method::PUT,
        &format!("/notebooks/{nb_id}/learning-memory"),
        Some(&token),
        Some(json!({
            "enabled": true,
            "proficiencyLevel": "INTERMEDIATE",
            "learningGoal": "Master DNA replication",
            "masteredConcepts": ["Vector spaces", "Eigenvalues"],
            "strugglingConcepts": ["- Eigenvalues"],
            "studyNotes": "Prefers visual intuition"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let updated: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(updated["proficiencyLevel"], "INTERMEDIATE");
    assert_eq!(updated["masteredConcepts"], json!(["Vector spaces"]));
    assert_eq!(updated["strugglingConcepts"], json!(["Eigenvalues"]));

    // 3. Record quiz signal moving concept from struggling -> mastered
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/learning-memory/signals"),
        Some(&token),
        Some(json!({
            "source": "QUESTIONNAIRE",
            "outcome": "MASTERED",
            "topic": "Eigenvalues"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let after_sig: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(after_sig["stats"]["quizQuestionsAnswered"], 1);
    assert_eq!(after_sig["stats"]["quizQuestionsCorrect"], 1);
    assert_eq!(after_sig["strugglingConcepts"], json!([]));
    assert_eq!(
        after_sig["masteredConcepts"],
        json!(["Vector spaces", "Eigenvalues"])
    );

    // 4. Rejects tool generation when no ready sources
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/tools/generate"),
        Some(&token),
        Some(json!({ "type": "FLASHCARDS" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Add a ready text source
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "DNA Replication",
            "content": "DNA polymerase synthesizes the leading strand continuously and lagging strand via Okazaki fragments."
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let source_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, sb) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb_id}/sources/{source_id}"),
            Some(&token),
            None,
        )
        .await;
        if serde_json::from_str::<Value>(&sb).unwrap()["status"] == "READY" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // 5. Generate Flashcards, StudyGuide (filtered sections), MindMap (depth trimmed), Questionnaire (filtered types)
    env.ai.clear();

    let deck = FlashcardsResponse {
        title: "DNA Replication Basics".to_string(),
        flashcards: vec![
            Flashcard {
                front: "What synthesizes DNA?".to_string(),
                back: "DNA polymerase".to_string(),
            },
            Flashcard {
                front: "What are lagging fragments called?".to_string(),
                back: "Okazaki fragments".to_string(),
            },
        ],
    };
    env.ai.push_complete(AiCompletionResponse {
        content: serde_json::to_string(&deck).unwrap(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/tools/generate"),
        Some(&token),
        Some(json!({
            "type": "FLASHCARDS",
            "options": {
                "difficulty": "EASY",
                "detailLevel": "CONCISE",
                "itemCount": 8,
                "focusTopic": "Okazaki fragments"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let job1_id = serde_json::from_str::<Value>(&body).unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_string();

    await_tool_job(&env, &token, &nb_id_str, &job1_id).await;

    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/tools/jobs/{job1_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let j1: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(j1["status"], "COMPLETED");
    assert_eq!(j1["title"], "DNA Replication Basics");
    assert_eq!(j1["options"]["itemCount"], 8);

    // Check learning memory was injected into tool prompt
    let prompts = env.ai.take_prompts();
    let combined_prompt = prompts[0]
        .messages
        .iter()
        .filter_map(|m| m.content.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(combined_prompt.contains("LEARNER MEMORY CONTEXT"));
    assert!(combined_prompt.contains("Master DNA replication"));

    // Mind map with maxDepth=2 trims level-3 nodes
    let deep_map = MindMapResponse {
        central: "Consensus".to_string(),
        description: Some("Distributed agreement".to_string()),
        branches: vec![MindMapBranch {
            label: "Raft".to_string(),
            description: Some("Leader based".to_string()),
            children: vec![MindMapBranch {
                label: "Election".to_string(),
                description: Some("Timeouts".to_string()),
                children: vec![MindMapBranch {
                    label: "Too Deep".to_string(),
                    description: Some("Should be trimmed".to_string()),
                    children: vec![],
                }],
            }],
        }],
    };
    env.ai.push_complete(AiCompletionResponse {
        content: serde_json::to_string(&deep_map).unwrap(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });

    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/tools/generate"),
        Some(&token),
        Some(json!({
            "type": "MIND_MAP",
            "title": "Custom Map Title",
            "options": { "maxDepth": 2, "branchCount": 4 }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let map_job_id = serde_json::from_str::<Value>(&body).unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_string();
    await_tool_job(&env, &token, &nb_id_str, &map_job_id).await;

    let (_, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/tools/jobs/{map_job_id}"),
        Some(&token),
        None,
    )
    .await;
    let map_job: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(map_job["title"], "Custom Map Title");
    let saved_map: MindMapResponse =
        serde_json::from_str(map_job["result"].as_str().unwrap()).unwrap();
    assert!(saved_map.branches[0].children[0].children.is_empty());

    // Questionnaire filters disallowed question types
    let quiz = QuestionnaireResponse {
        title: "Bio Quiz".to_string(),
        questions: vec![
            Question {
                question_type: "multiple_choice".to_string(),
                question: "Q1?".to_string(),
                options: Some(vec!["A".into(), "B".into(), "C".into(), "D".into()]),
                correct_answer_index: Some(0),
                correct_answer_boolean: None,
                sample_answer: None,
                explanation: Some("Exp 1".into()),
            },
            Question {
                question_type: "true_false".to_string(),
                question: "Disallowed?".to_string(),
                options: None,
                correct_answer_index: None,
                correct_answer_boolean: Some(true),
                sample_answer: None,
                explanation: Some("Exp TF".into()),
            },
        ],
    };
    env.ai.push_complete(AiCompletionResponse {
        content: serde_json::to_string(&quiz).unwrap(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/tools/generate"),
        Some(&token),
        Some(json!({
            "type": "QUESTIONNAIRE",
            "options": { "itemCount": 3, "questionTypes": ["multiple_choice"] }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let quiz_job_id = serde_json::from_str::<Value>(&body).unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_string();
    await_tool_job(&env, &token, &nb_id_str, &quiz_job_id).await;

    let (_, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/tools/jobs/{quiz_job_id}"),
        Some(&token),
        None,
    )
    .await;
    let quiz_job: Value = serde_json::from_str(&body).unwrap();
    let saved_quiz: QuestionnaireResponse =
        serde_json::from_str(quiz_job["result"].as_str().unwrap()).unwrap();
    assert_eq!(saved_quiz.questions.len(), 1);
    assert_eq!(saved_quiz.questions[0].question_type, "multiple_choice");

    // Rename & delete job
    let (status, body) = send_json(
        &env.app,
        Method::PATCH,
        &format!("/notebooks/{nb_id}/tools/jobs/{job1_id}"),
        Some(&token),
        Some(json!({ "title": "Renamed Deck" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["title"], "Renamed Deck");

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb_id}/tools/jobs/{quiz_job_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Reset learning memory
    let (status, body) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb_id}/learning-memory"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let reset: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(reset["masteredConcepts"], json!([]));
    assert_eq!(reset["stats"]["quizQuestionsAnswered"], 0);

    // Verify GenerationOptions clamping directly
    let s1 = Uuid::new_v4();
    let s2 = Uuid::new_v4();
    let opts = GenerationOptions::normalize_for(
        JobType::Flashcards,
        Some(&GenerationOptions {
            difficulty: Some(Difficulty::Hard),
            detail_level: Some(DetailLevel::Detailed),
            item_count: Some(99),
            selected_source_ids: Some(vec![s1]),
            ..Default::default()
        }),
        &[s1, s2],
    )
    .unwrap();
    assert_eq!(opts.item_count, Some(30));
    assert_eq!(opts.source_count, Some(1));
    assert_eq!(opts.selected_source_ids, Some(vec![s1]));

    // Ensure StudyGuideResponse deserializes cleanly
    let sg_json = json!({
        "title": "Guide",
        "overview": "Overview",
        "keyConcepts": [{"term": "T", "definition": "D"}],
        "importantDetails": [],
        "connections": [],
        "reviewQuestions": ["Q?"]
    });
    let sg: StudyGuideResponse = serde_json::from_value(sg_json).unwrap();
    assert_eq!(sg.key_concepts.len(), 1);

    // Suppress unused extractor warning
    let _ = &env.extractor;
    let _ = &env.state;
}

#[tokio::test]
async fn remaining_endpoints_upload_summaries_conversations_sse_and_recovery() {
    let env = setup_test_env().await;
    let (_, token) = register_user(&env, "Full Coverage User").await;

    // 1. Actuator endpoints
    let (status, body) = send_json(&env.app, Method::GET, "/actuator/health/liveness", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("UP"));

    let (status, body) = send_json(&env.app, Method::GET, "/actuator/health/readiness", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("UP"));

    let (status, body) =
        send_json(&env.app, Method::GET, "/actuator/info", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Escruta Core"));
    assert!(body.contains("serverless"));

    // 2. Notebooks pagination, search, sort, update, delete
    let (_, b1) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Alpha Research" })),
    )
    .await;
    let nb1_id = serde_json::from_str::<Value>(&b1).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (_, b2) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Zeta Notes" })),
    )
    .await;
    let nb2_id = serde_json::from_str::<Value>(&b2).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = send_json(
        &env.app,
        Method::GET,
        "/notebooks/page?limit=10&offset=0&search=Alpha&sort=Alphabetical",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let page: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["total"], 1);
    assert_eq!(page["hasMore"], false);
    assert_eq!(page["notebooks"][0]["title"], "Alpha Research");

    let (status, body) = send_json(
        &env.app,
        Method::PUT,
        "/notebooks",
        Some(&token),
        Some(json!({ "id": nb2_id, "title": "Zeta Updated", "icon": "🔬" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["title"], "Zeta Updated");

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        "/notebooks",
        Some(&token),
        Some(json!({ "id": nb2_id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3. Reject unsupported audio upload (.mp3), then test valid multipart upload -> extract job -> READY
    let boundary = "----EscrutaTestBoundary";
    let audio_body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"title\"\r\n\r\n\
         Lecture Audio\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"lecture.mp3\"\r\n\
         Content-Type: audio/mpeg\r\n\r\n\
         ID3fakeaudio\r\n\
         --{boundary}--\r\n"
    );
    let audio_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/notebooks/{nb1_id}/sources/upload"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(audio_body))
        .unwrap();
    let audio_resp = env.app.clone().oneshot(audio_req).await.unwrap();
    assert_eq!(audio_resp.status(), StatusCode::BAD_REQUEST);

    let multipart_body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"title\"\r\n\r\n\
         Uploaded Notes\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"paper.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         Quantum entanglement connects distant particles.\r\n\
         --{boundary}--\r\n"
    );
    let upload_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/notebooks/{nb1_id}/sources/upload"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart_body))
        .unwrap();
    let upload_resp = env.app.clone().oneshot(upload_req).await.unwrap();
    assert_eq!(upload_resp.status(), StatusCode::CREATED);
    let upload_bytes = upload_resp.into_body().collect().await.unwrap().to_bytes();
    let uploaded: Value = serde_json::from_slice(&upload_bytes).unwrap();
    assert_eq!(uploaded["type"], "File");
    let source_id = uploaded["id"].as_str().unwrap().to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, sb) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb1_id}/sources/{source_id}"),
            Some(&token),
            None,
        )
        .await;
        if serde_json::from_str::<Value>(&sb).unwrap()["status"] == "READY" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Source summary generation -> GET -> DELETE
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: "**Quantum entanglement** links particles across space.".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb1_id}/sources/{source_id}/summary"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (st, sb) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb1_id}/sources/{source_id}/summary"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        if !serde_json::from_str::<Value>(&sb).unwrap()["summary"]
            .as_str()
            .unwrap()
            .is_empty()
        {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb1_id}/sources/{source_id}/summary"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Notebook summary generation -> GET -> DELETE
    env.ai.push_complete(AiCompletionResponse {
        content: json!({
            "summary": "Core overview of quantum mechanics.",
            "topics": ["Quantum Entanglement", "Bell Theorem"]
        })
        .to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb1_id}/summary"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (st, sb) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb1_id}/summary"),
            Some(&token),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let parsed: Value = serde_json::from_str(&sb).unwrap();
        if !parsed["summary"].as_str().unwrap().is_empty() {
            assert_eq!(parsed["topics"][0], "Quantum Entanglement");
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb1_id}/summary"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Example questions
    env.ai.push_complete(AiCompletionResponse {
        content: json!({
            "questions": ["How does entanglement work?", "Why does Bell's theorem matter?", "What links distant particles?"]
        })
        .to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb1_id}/example-questions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["questions"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // 4. Conversations list, rename, mark seen, delete
    env.ai.push_complete(AiCompletionResponse {
        content: "Chat answer".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (_, chat_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb1_id}/chat"),
        Some(&token),
        Some(json!({ "userInput": "Hello conversation" })),
    )
    .await;
    let conv_id = serde_json::from_str::<Value>(&chat_body).unwrap()["conversationId"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, body) = send_json(
        &env.app,
        Method::PATCH,
        &format!("/notebooks/{nb1_id}/conversations/{conv_id}"),
        Some(&token),
        Some(json!({ "title": "Renamed Chat" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["title"], "Renamed Chat");

    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb1_id}/conversations?search=Renamed&sort=Alphabetical"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap()["total"], 1);

    let (status, _) = send_json(
        &env.app,
        Method::PATCH,
        &format!("/notebooks/{nb1_id}/conversations/{conv_id}/seen"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb1_id}/conversations/{conv_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // 5. Tools latest returns empty 200 OK when none exist
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb1_id}/tools/jobs/latest/FLASHCARDS"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.is_empty());

    // 6. Re-running migrations on an already-migrated DB is idempotent
    db::run_migrations(&env.state.db)
        .await
        .expect("run_migrations must be idempotent");

    // 7. Delete user account cascades and invalidates token
    let (status, _) = send_json(&env.app, Method::DELETE, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = send_json(&env.app, Method::GET, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn surrealdb4_rate_limit_fulltext_cascades_and_live_sse() {
    let env = setup_test_env_with_rate_limit(true).await;

    // 1. SurrealDB-backed fixed-window rate limiting enforces 429 on 3rd auth request (limit = 2)
    let rl_email = format!("ratelimit-{}@example.com", Uuid::new_v4());
    for expected in [StatusCode::OK, StatusCode::OK, StatusCode::TOO_MANY_REQUESTS] {
        let (status, _) = send_json(
            &env.app,
            Method::POST,
            "/auth/request-code",
            None,
            Some(json!({ "email": rl_email })),
        )
        .await;
        assert_eq!(status, expected);
    }

    // 2. Register user, create folder + notebook + source_group + text source
    let (_, token) = register_user(&env, "SurrealDB 4 Tester").await;

    let (status, fbody) = send_json(
        &env.app,
        Method::POST,
        "/folders",
        Some(&token),
        Some(json!({ "title": "Databases", "color": "#ff00aa" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let folder_id = serde_json::from_str::<Value>(&fbody).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, nbody) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "SurrealDB 4 Research", "folderId": folder_id })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id = serde_json::from_str::<Value>(&nbody).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nb_uuid = Uuid::parse_str(&nb_id).unwrap();

    // Deleting folder unsets notebook.folder via REFERENCE ON DELETE UNSET
    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/folders/{folder_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, list_body) =
        send_json(&env.app, Method::GET, "/notebooks", Some(&token), None).await;
    assert_eq!(status, StatusCode::OK);
    let nbs: Vec<Value> = serde_json::from_str(&list_body).unwrap();
    assert!(nbs[0]["folderId"].is_null());

    // Create source group, attach source, delete source group -> source survives with groupId: null
    let (status, sg_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/source-groups"),
        Some(&token),
        Some(json!({ "title": "Papers", "color": "#22c55e" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let sg_id = serde_json::from_str::<Value>(&sg_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let (status, s_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "SurrealDB Earth Architecture",
            "content": "SurrealDB Earth runs serverless on Cloudflare with transactional cells and BM25 full-text search ranking.",
            "groupId": sg_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let source_id = serde_json::from_str::<Value>(&s_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, sb) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb_id}/sources/{source_id}"),
            Some(&token),
            None,
        )
        .await;
        if serde_json::from_str::<Value>(&sb).unwrap()["status"] == "READY" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    let (status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb_id}/source-groups/{sg_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, s_after) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/sources/{source_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(serde_json::from_str::<Value>(&s_after).unwrap()["groupId"].is_null());

    // 3. SurrealDB 4 BM25 FULLTEXT search (@1,OR@) finds matching chunks
    let hits = env
        .state
        .retrieval
        .search(nb_uuid, None, "Cloudflare transactional unrelatedterm", 5)
        .await;
    assert_eq!(hits.len(), 1);
    assert!(hits[0].text.contains("SurrealDB Earth"));

    // 4. WebSocket realtime ticket issuance & HMAC-SHA256 verification
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        "/api/notifications/ticket",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, ticket_body) = send_json(
        &env.app,
        Method::POST,
        "/api/notifications/ticket",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ticket_json: Value = serde_json::from_str(&ticket_body).unwrap();
    let ticket = ticket_json["ticket"].as_str().unwrap();
    assert_eq!(ticket_json["wsPath"], "/api/notifications/ws");
    let verified_uid = env
        .state
        .realtime
        .verify_ws_ticket(ticket)
        .expect("ticket should verify cleanly");

    let (_, me_body) = send_json(&env.app, Method::GET, "/users/me", Some(&token), None).await;
    let me_uid = Uuid::parse_str(serde_json::from_str::<Value>(&me_body).unwrap()["id"].as_str().unwrap()).unwrap();
    assert_eq!(verified_uid, me_uid);

    // Verify realtime events were published during source extraction
    let published = env.realtime.events();
    assert!(
        published
            .iter()
            .any(|(uid, ev, data)| *uid == me_uid && ev == "source.updated" && data["status"] == "READY"),
        "expected source.updated READY event to be published via RealtimePublisher"
    );

    // 5. DB-backed example questions cache (survives stateless invocations & evicts on source change)
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: json!({
            "questions": ["How does SurrealDB Earth scale?", "Why use BM25?", "What are transactional cells?"]
        })
        .to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, eq1) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/example-questions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(env.ai.take_prompts().len(), 1);

    // Second call hits SurrealDB cache without invoking AI
    let (status, eq2) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/example-questions"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(eq1, eq2);
    assert!(env.ai.take_prompts().is_empty());

    // 6. Diamond cascade delete on user removes notebook, sources, chunks, and tokens cleanly
    let (status, _) = send_json(&env.app, Method::DELETE, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let mut remaining = env
        .state
        .db
        .query("SELECT * FROM source_chunks WHERE notebook = $nb")
        .bind(("nb", escruta_core::db::rid("notebooks", nb_uuid)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let chunks: Vec<surrealdb::types::Value> = remaining.take(0).unwrap();
    assert!(chunks.is_empty(), "chunks should cascade-delete with user");
}

#[tokio::test]
async fn serverless_r2_queue_internal_worker_auth_and_retries() {
    let env = setup_test_env_manual_queue().await;
    let (_, token) = register_user(&env, "Serverless Queue Tester").await;

    let (status, nbody) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Cloudflare Serverless Notebook" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id = serde_json::from_str::<Value>(&nbody).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Multipart upload writes object to BlobStorage (R2) and enqueues a Source job (does NOT run inline)
    let boundary = "----ServerlessR2Boundary";
    let multipart_body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"title\"\r\n\r\n\
         Cloudflare Notes\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"cf.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         Cloudflare Queues and R2 decouple background jobs from HTTP requests.\r\n\
         --{boundary}--\r\n"
    );
    let upload_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/notebooks/{nb_id}/sources/upload"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart_body))
        .unwrap();
    let upload_resp = env.app.clone().oneshot(upload_req).await.unwrap();
    assert_eq!(upload_resp.status(), StatusCode::CREATED);
    let upload_bytes = upload_resp.into_body().collect().await.unwrap().to_bytes();
    let source_id = serde_json::from_slice::<Value>(&upload_bytes).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Blob exists in R2 storage and job is queued without having run yet
    assert_eq!(env.blobs.len(), 1, "uploaded file must be stored in BlobStorage (R2)");
    let queued = env.queue.take_messages();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].kind, QueueJobKind::Source);
    let extract_job_id = queued[0].job_id;

    let (_, pending_body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/sources/{source_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&pending_body).unwrap()["status"],
        "PENDING"
    );

    // 2. Internal job endpoint rejects missing or wrong secret with 401
    let unauth_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{extract_job_id}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(unauth_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    let wrong_secret_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{extract_job_id}"))
        .header(INTERNAL_SECRET_HEADER, "wrong-secret")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(wrong_secret_req).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );

    // 3. Valid internal worker invocation processes job, sets source READY, and deletes R2 blob
    let valid_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{extract_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "1")
        .header("x-escruta-job-max-attempts", "3")
        .body(Body::empty())
        .unwrap();
    let worker_resp = env.app.clone().oneshot(valid_req).await.unwrap();
    assert_eq!(worker_resp.status(), StatusCode::OK);
    assert!(
        env.blobs.is_empty(),
        "temporary R2 blob must be deleted after extraction completes"
    );

    let (_, ready_body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/sources/{source_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&ready_body).unwrap()["status"],
        "READY"
    );

    // 4. Retryable AI error on attempt 1/3 returns 503 and keeps job PENDING; attempt 3/3 marks FAILED and returns 200 ACK
    let (status, gen_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/tools/generate"),
        Some(&token),
        Some(json!({ "type": "FLASHCARDS" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let tool_job_id = serde_json::from_str::<Value>(&gen_body).unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_string();

    let tool_msgs = env.queue.take_messages();
    assert_eq!(tool_msgs.len(), 1);
    assert_eq!(tool_msgs[0].kind, QueueJobKind::Tool);

    // Attempt 1/3 hits 429 retryable AI error -> 503 Service Unavailable (Queue retries)
    env.ai.clear();
    env.ai.push_error(AppError::AiRetryable);
    let retry_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/tool/{tool_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "1")
        .header("x-escruta-job-max-attempts", "3")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(retry_req).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    let (_, job_after_retry) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/tools/jobs/{tool_job_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&job_after_retry).unwrap()["status"],
        "PENDING"
    );

    // Attempt 3/3 (final attempt) hits retryable error -> marks FAILED and returns 200 ACK
    env.ai.push_error(AppError::AiRetryable);
    let final_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/tool/{tool_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "3")
        .header("x-escruta-job-max-attempts", "3")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(final_req).await.unwrap().status(),
        StatusCode::OK
    );

    let (_, job_after_final) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/tools/jobs/{tool_job_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&job_after_final).unwrap()["status"],
        "FAILED"
    );

    // 5. Large responses (> 1KB) must not be gzip-encoded by the container even when
    // workerd injects `Accept-Encoding: br, gzip` on internal container subrequests.
    let large_content = "Linear algebra fundamentals and vector spaces. ".repeat(60);
    let (status, large_src_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({ "title": "Large Source", "content": large_content })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let large_src_id = serde_json::from_str::<Value>(&large_src_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let large_msgs = env.queue.take_messages();
    assert_eq!(large_msgs.len(), 1);
    let large_job_id = large_msgs[0].job_id;

    // Simulate a crashed attempt 1 leaving the job in PROCESSING; attempt 2 must reclaim & finish it.
    env.state
        .db
        .query("UPDATE $id SET status = 'PROCESSING', updated_at = time::now() RETURN NONE")
        .bind(("id", escruta_core::db::rid("source_jobs", large_job_id)))
        .await
        .unwrap()
        .check()
        .unwrap();

    // A duplicate attempt 1 while PROCESSING must return 503 Retry instead of silently ACK-ing.
    let dup_attempt1 = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{large_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "1")
        .header("x-escruta-job-max-attempts", "4")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(dup_attempt1).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    // Queue retry (attempt 2) reclaims PROCESSING job and completes it.
    let reclaim_attempt2 = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{large_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "2")
        .header("x-escruta-job-max-attempts", "4")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app
            .clone()
            .oneshot(reclaim_attempt2)
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let get_large_req = Request::builder()
        .method(Method::GET)
        .uri(format!("/notebooks/{nb_id}/sources/{large_src_id}"))
        .header("authorization", format!("Bearer {token}"))
        .header("accept-encoding", "br, gzip")
        .body(Body::empty())
        .unwrap();
    let large_resp = env.app.clone().oneshot(get_large_req).await.unwrap();
    assert_eq!(large_resp.status(), StatusCode::OK);
    assert!(
        large_resp.headers().get("content-encoding").is_none(),
        "container must not gzip-encode responses when edge handles compression"
    );
    let large_resp_bytes = http_body_util::BodyExt::collect(large_resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let large_json: Value = serde_json::from_slice(&large_resp_bytes).unwrap();
    assert_eq!(large_json["status"], "READY");
    assert!(large_json["content"].as_str().unwrap().len() > 2000);

    // 6. Final-attempt failure callback marks stuck source job & source FAILED and deletes R2 blob.
    let fail_boundary = "----ServerlessFailBoundary";
    let fail_multipart = format!(
        "--{fail_boundary}\r\n\
         Content-Disposition: form-data; name=\"title\"\r\n\r\n\
         Broken File\r\n\
         --{fail_boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"broken.md\"\r\n\
         Content-Type: text/markdown\r\n\r\n\
         # Broken test\r\n\
         --{fail_boundary}--\r\n"
    );
    let fail_upload_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/notebooks/{nb_id}/sources/upload"))
        .header("Authorization", format!("Bearer {token}"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={fail_boundary}"),
        )
        .body(Body::from(fail_multipart))
        .unwrap();
    let fail_upload_resp = env.app.clone().oneshot(fail_upload_req).await.unwrap();
    assert_eq!(fail_upload_resp.status(), StatusCode::CREATED);
    let fail_upload_bytes = fail_upload_resp.into_body().collect().await.unwrap().to_bytes();
    let fail_src_id = serde_json::from_slice::<Value>(&fail_upload_bytes).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let fail_msgs = env.queue.take_messages();
    assert_eq!(fail_msgs.len(), 1);
    let fail_job_id = fail_msgs[0].job_id;
    assert_eq!(env.blobs.len(), 1);

    let fail_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{fail_job_id}/fail"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("content-type", "application/json")
        .body(Body::from(r#"{"reason":"Container timed out"}"#))
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(fail_req).await.unwrap().status(),
        StatusCode::OK
    );
    assert!(
        env.blobs.is_empty(),
        "R2 blob must be cleaned up when final failure callback runs"
    );
    let (_, failed_src_body) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/sources/{fail_src_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&failed_src_body).unwrap()["status"],
        "FAILED"
    );
}

#[tokio::test]
async fn surrealdb4_native_hybrid_search_embeddings_rrf_and_fallback() {
    let mock_embed = Arc::new(MockEmbeddingProvider::new("mock-embed-v1"));
    let env =
        setup_test_env_with_embeddings(mock_embed.clone(), EmbeddingIndexType::Hnsw, false).await;
    let (_, token) = register_user(&env, "Hybrid Search Tester").await;

    // 1. Create two notebooks to verify strict notebook isolation alongside vector search
    let (_, nb1_body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Hybrid RAG Notebook" })),
    )
    .await;
    let nb1_id = serde_json::from_str::<Value>(&nb1_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nb1_uuid = Uuid::parse_str(&nb1_id).unwrap();

    let (_, nb2_body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Other Notebook" })),
    )
    .await;
    let nb2_id = serde_json::from_str::<Value>(&nb2_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 2. Create two English sources in nb1 and one in nb2
    let (st, s1_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb1_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "Photon Correlations",
            "content": "Nonlocal photon correlations violate Bell inequalities across distant detectors."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let s1_id = Uuid::parse_str(serde_json::from_str::<Value>(&s1_body).unwrap()["id"].as_str().unwrap()).unwrap();

    let (st, s2_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb1_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "DNA Helicase",
            "content": "During replication, DNA helicase unwinds the double helix at the fork."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let s2_id = Uuid::parse_str(serde_json::from_str::<Value>(&s2_body).unwrap()["id"].as_str().unwrap()).unwrap();

    let (st, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb2_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "Other Quantum Paper",
            "content": "Isolated photon qubit measurement in another notebook."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);

    // 3. Process EXTRACT jobs -> each transitions source to READY and enqueues EMBED_SOURCE
    let extract_jobs = env.queue.take_messages();
    assert_eq!(extract_jobs.len(), 3);
    for msg in extract_jobs {
        assert_eq!(msg.kind, QueueJobKind::Source);
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/internal/jobs/source/{}", msg.job_id))
            .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
            .header("x-escruta-job-attempt", "1")
            .header("x-escruta-job-max-attempts", "3")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            env.app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
    }

    // Source is already READY and searchable via BM25 even BEFORE embeddings finish
    let pre_embed_hits = env
        .state
        .retrieval
        .search(nb1_uuid, None, "helicase double helix", 5)
        .await;
    assert_eq!(pre_embed_hits.len(), 1);
    assert_eq!(pre_embed_hits[0].source_id, s2_id.to_string());

    // 4. Process the automatically enqueued EMBED_SOURCE jobs
    let embed_jobs = env.queue.take_messages();
    assert_eq!(
        embed_jobs.len(),
        3,
        "EXTRACT should enqueue one background EMBED_SOURCE job per source"
    );
    for msg in embed_jobs {
        let req = Request::builder()
            .method(Method::POST)
            .uri(format!("/internal/jobs/source/{}", msg.job_id))
            .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
            .header("x-escruta-job-attempt", "1")
            .header("x-escruta-job-max-attempts", "3")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            env.app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
    }

    // Idempotency: re-running embed_source_chunks skips already-embedded chunks
    let calls_before = mock_embed.call_count();
    let reembedded = env
        .state
        .chunk_indexing
        .embed_source_chunks(s1_id, mock_embed.as_ref(), 64)
        .await
        .unwrap();
    assert_eq!(reembedded, 0);
    assert_eq!(mock_embed.call_count(), calls_before);

    // 5. Cross-language pure semantic retrieval via SurrealDB 4 native search::rrf:
    // Spanish query has ZERO lexical overlap with the English photon chunk!
    let semantic_hits = env
        .state
        .retrieval
        .search(nb1_uuid, None, "entrelazamiento cuántico", 2)
        .await;
    assert!(!semantic_hits.is_empty());
    assert_eq!(
        semantic_hits[0].source_id,
        s1_id.to_string(),
        "vector half of native SurrealDB RRF must rank the semantically matching photon chunk first"
    );
    // Strict notebook isolation: nb2's photon paper must never leak into nb1
    assert!(
        semantic_hits
            .iter()
            .all(|doc| doc.notebook_id == nb1_id)
    );

    // 6. Scoped hybrid search respects selected_source_ids
    let scoped_hits = env
        .state
        .retrieval
        .search(nb1_uuid, Some(&[s2_id]), "entrelazamiento cuántico", 5)
        .await;
    assert_eq!(scoped_hits.len(), 1);
    assert_eq!(scoped_hits[0].source_id, s2_id.to_string());

    // 7. Graceful degradation: if embedding provider fails transiently on query,
    // retrieval falls back to BM25 instead of failing
    mock_embed.set_fail(true);
    let fallback_hits = env
        .state
        .retrieval
        .search(nb1_uuid, None, "Bell inequalities", 5)
        .await;
    assert_eq!(fallback_hits.len(), 1);
    assert_eq!(fallback_hits[0].source_id, s1_id.to_string());

    // 8. If a background EMBED_SOURCE job fails permanently, the source stays READY (not FAILED)
    let embed_fail_job_id = env
        .state
        .source_jobs
        .start_embed_source_job(s1_id, nb1_uuid)
        .await
        .unwrap();
    let _ = env.queue.take_messages();
    // Clear embedding on s1 so the job actually invokes the failing provider
    env.state
        .db
        .query("UPDATE source_chunks SET embedding = NONE WHERE source = $src RETURN NONE")
        .bind(("src", escruta_core::db::rid("sources", s1_id)))
        .await
        .unwrap()
        .check()
        .unwrap();

    // Attempt 1/2 returns 503 Retry on 429 AiRetryable
    let retry_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{embed_fail_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "1")
        .header("x-escruta-job-max-attempts", "2")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(retry_req).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    // Final attempt 2/2 marks EMBED_SOURCE job FAILED (200 ACK) while source stays READY
    let final_req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/source/{embed_fail_job_id}"))
        .header(INTERNAL_SECRET_HEADER, &env.state.config.internal_secret)
        .header("x-escruta-job-attempt", "2")
        .header("x-escruta-job-max-attempts", "2")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        env.app.clone().oneshot(final_req).await.unwrap().status(),
        StatusCode::OK
    );

    let (_, s1_after) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb1_id}/sources/{s1_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(
        serde_json::from_str::<Value>(&s1_after).unwrap()["status"],
        "READY",
        "failed background EMBED_SOURCE job must never downgrade a READY source to FAILED"
    );

    // 9. Verify DISKANN index provisioning also works cleanly on SurrealDB 4
    let diskann_env = setup_test_env_with_embeddings(
        Arc::new(MockEmbeddingProvider::new("mock-diskann")),
        EmbeddingIndexType::DiskAnn,
        false,
    )
    .await;
    db::ensure_vector_index_with_params(&diskann_env.state.db, EmbeddingIndexType::DiskAnn, 4)
        .await
        .expect("re-running DISKANN index provisioning must be idempotent");
}

async fn await_tool_job(env: &TestEnv, token: &str, nb_id: &str, job_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, body) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb_id}/tools/jobs/{job_id}"),
            Some(token),
            None,
        )
        .await;
        let v: Value = serde_json::from_str(&body).unwrap();
        let st = v["status"].as_str().unwrap_or("");
        if st == "COMPLETED" || st == "FAILED" {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "generation job {job_id} did not complete in time"
        );
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

fn extract_conversation_id_from_sse(sse_body: &str) -> String {
    for line in sse_body.lines() {
        if let Some(json_str) = line.strip_prefix("data:")
            && let Ok(v) = serde_json::from_str::<Value>(json_str)
                && let Some(cid) = v.get("conversationId").and_then(Value::as_str) {
                    return cid.to_string();
                }
    }
    panic!("conversationId not found in SSE body: {sse_body}");
}

#[tokio::test]
async fn surrealdb4_native_graph_materialized_and_composite_ids() {
    let env = setup_test_env().await;
    let (_, token) = register_user(&env, "Graph Native Tester").await;

    // 1. Create notebook & text source
    let (_, nb_body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Graph Native Notebook" })),
    )
    .await;
    let nb_id = serde_json::from_str::<Value>(&nb_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nb_uuid = Uuid::parse_str(&nb_id).unwrap();

    let (_, src_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "SurrealDB Graph Source",
            "content": "SurrealDB 4 provides native graph edges, MATERIALIZE INTO references, and composite named record IDs."
        })),
    )
    .await;
    let src_id = serde_json::from_str::<Value>(&src_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let src_uuid = Uuid::parse_str(&src_id).unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let (_, sb) = send_json(
            &env.app,
            Method::GET,
            &format!("/notebooks/{nb_id}/sources/{src_id}"),
            Some(&token),
            None,
        )
        .await;
        if serde_json::from_str::<Value>(&sb).unwrap()["status"] == "READY" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(40)).await;
    }

    // Verify MATERIALIZE INTO notebooks.ready_sources automatically contains the READY source
    let mut mat_res = env
        .state
        .db
        .query("SELECT VALUE ready_sources FROM ONLY $nb")
        .bind(("nb", escruta_core::db::rid("notebooks", nb_uuid)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let materialized: Vec<surrealdb::types::RecordId> = mat_res.take(0).unwrap();
    assert_eq!(materialized.len(), 1);
    assert_eq!(
        materialized[0],
        escruta_core::db::rid("sources", src_uuid)
    );

    // 2. Chat with selectedSourceIds and a search tool call -> verify scoped_to, cited edges, and composite IDs
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: String::new(),
        reasoning_content: None,
        tool_calls: vec![AiToolCall {
            id: "call_search".to_string(),
            call_type: "function".to_string(),
            function: AiFunctionCall {
                name: "searchSources".to_string(),
                arguments: json!({ "query": "SurrealDB 4 native graph" }).to_string(),
            },
        }],
    });
    env.ai.push_complete(AiCompletionResponse {
        content: "SurrealDB 4 supports native graph edges.".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });

    let (status, chat_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat"),
        Some(&token),
        Some(json!({
            "userInput": "What does SurrealDB 4 provide?",
            "selectedSourceIds": [src_id]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let conv_id = serde_json::from_str::<Value>(&chat_body).unwrap()["conversationId"]
        .as_str()
        .unwrap()
        .to_string();

    // Verify graph traversal: user message ->scoped_to->sources, assistant message ->cited->source_chunks
    let mut graph_res = env
        .state
        .db
        .query(
            r#"
            SELECT VALUE ->scoped_to->sources FROM messages WHERE conversation = $conv AND role = 'USER';
            SELECT VALUE ->cited->source_chunks FROM messages WHERE conversation = $conv AND role = 'ASSISTANT';
            SELECT VALUE seq FROM messages WHERE conversation = $conv ORDER BY seq ASC;
            "#,
        )
        .bind(("conv", escruta_core::db::rid_str("conversations", &conv_id)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let scoped_lists: Vec<Vec<surrealdb::types::RecordId>> = graph_res.take(0).unwrap();
    assert_eq!(scoped_lists.len(), 1);
    assert_eq!(scoped_lists[0], vec![escruta_core::db::rid("sources", src_uuid)]);

    let cited_lists: Vec<Vec<surrealdb::types::RecordId>> = graph_res.take(1).unwrap();
    assert_eq!(cited_lists.len(), 1);
    assert_eq!(cited_lists[0].len(), 1);

    let seqs: Vec<i64> = graph_res.take(2).unwrap();
    assert_eq!(seqs.len(), 2);
    assert!(seqs[0] < seqs[1]);

    // 3. Verify generation_jobs stores result & options as native SurrealDB objects (queryable subfields!)
    let deck = FlashcardsResponse {
        title: "SurrealDB 4 Native".to_string(),
        flashcards: vec![Flashcard {
            front: "What is MATERIALIZE INTO?".to_string(),
            back: "Maintains incoming references automatically".to_string(),
        }],
    };
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: serde_json::to_string(&deck).unwrap(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    let (status, gen_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/tools/generate"),
        Some(&token),
        Some(json!({ "type": "FLASHCARDS" })),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let job_id = serde_json::from_str::<Value>(&gen_body).unwrap()["jobId"]
        .as_str()
        .unwrap()
        .to_string();
    let job_uuid = Uuid::parse_str(&job_id).unwrap();
    await_tool_job(&env, &token, &nb_id, &job_id).await;

    let mut job_field_res = env
        .state
        .db
        .query("SELECT VALUE result.flashcards[0].front FROM ONLY $job")
        .bind(("job", escruta_core::db::rid("generation_jobs", job_uuid)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let first_front: Option<String> = job_field_res.take(0).unwrap();
    assert_eq!(first_front.as_deref(), Some("What is MATERIALIZE INTO?"));

    // 4. Verify learning memory concept graph (tracks_concept -> concepts)
    let (status, _) = send_json(
        &env.app,
        Method::PUT,
        &format!("/notebooks/{nb_id}/learning-memory"),
        Some(&token),
        Some(json!({
            "masteredConcepts": ["Graph Edges"],
            "strugglingConcepts": ["Composite Record IDs"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let mut concept_res = env
        .state
        .db
        .query(
            "SELECT VALUE ->(tracks_concept WHERE mastery = 'MASTERED')->concepts.name FROM ONLY $mem",
        )
        .bind((
            "mem",
            escruta_core::db::rid("notebook_learning_memories", nb_uuid),
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
    let mastered_names: Vec<String> = concept_res.take(0).unwrap();
    assert_eq!(mastered_names, vec!["Graph Edges".to_string()]);

    // 5. Delete user -> verify cascade_delete_messages and graph/concept cleanup
    let (status, _) = send_json(&env.app, Method::DELETE, "/users/me", Some(&token), None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let mut cleanup_res = env
        .state
        .db
        .query(
            r#"
            SELECT * FROM messages WHERE conversation = $conv;
            SELECT * FROM concepts WHERE notebook = $nb;
            SELECT * FROM tracks_concept WHERE in = $mem;
            "#,
        )
        .bind(("conv", escruta_core::db::rid_str("conversations", &conv_id)))
        .bind(("nb", escruta_core::db::rid("notebooks", nb_uuid)))
        .bind((
            "mem",
            escruta_core::db::rid("notebook_learning_memories", nb_uuid),
        ))
        .await
        .unwrap()
        .check()
        .unwrap();
    let rem_msgs: Vec<surrealdb::types::Value> = cleanup_res.take(0).unwrap();
    let rem_concepts: Vec<surrealdb::types::Value> = cleanup_res.take(1).unwrap();
    let rem_edges: Vec<surrealdb::types::Value> = cleanup_res.take(2).unwrap();
    assert!(rem_msgs.is_empty(), "messages must cascade-delete via conversation delete event");
    assert!(rem_concepts.is_empty(), "concepts must cascade-delete with notebook");
    assert!(rem_edges.is_empty(), "tracks_concept edges must cascade-delete");
}

#[tokio::test]
async fn web_search_endpoint_and_agent_toggle_work() {
    let mut env = setup_test_env().await;
    let search = Arc::new(MockWebSearchService::default());
    env.state.web_search = Some(search.clone());
    env.app = build_router(env.state.clone());

    // Authentication is required.
    let (status, _) = send_json(&env.app, Method::GET, "/web-search?query=rust", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (_, token) = register_user(&env, "Web Search Tester").await;

    // Empty queries are rejected before calling the provider.
    let (status, _) = send_json(
        &env.app,
        Method::GET,
        "/web-search?query=%20%20",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(search.calls.lock().is_empty());

    // Returns provider results in camelCase DTO shape and clamps to configured maximum.
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        "/web-search?query=rust%20async&limit=2",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let json: Value = serde_json::from_str(&body).unwrap();
    let results = json["results"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["title"], "Result 1 for rust async");
    assert_eq!(results[0]["url"], "https://example.com/0");
    assert_eq!(results[0]["siteName"], "example.com");
    assert_eq!(results[0]["publishedDate"], "2026-01-01");
    {
        let calls = search.calls.lock();
        assert_eq!(calls[0].0, "rust async");
        assert_eq!(calls[0].1, 2);
        assert_eq!(calls[0].2, None);
    }

    let (status, body) = send_json(
        &env.app,
        Method::GET,
        "/web-search?query=quantum&limit=99",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["results"]
            .as_array()
            .unwrap()
            .len(),
        10
    );

    // Create a notebook to verify the per-request agent web search toggle.
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Web Search Notebook" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id = serde_json::from_str::<Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    env.ai.clear();
    env.ai.push_stream(vec![
        AiStreamChunk::Content("No web tools".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat/stream"),
        Some(&token),
        Some(json!({ "userInput": "Hello", "webSearchEnabled": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prompts = env.ai.take_prompts();
    assert_eq!(prompts.len(), 1);
    let tool_names: Vec<&str> = prompts[0]
        .tools
        .iter()
        .map(|tool| tool.function.name.as_str())
        .collect();
    assert!(!tool_names.contains(&"webSearch"));
    assert!(!tool_names.contains(&"fetchUrl"));

    env.ai.clear();
    env.ai.push_stream(vec![
        AiStreamChunk::Content("With web tools".to_string()),
        AiStreamChunk::Done,
    ]);
    let (status, _) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat/stream"),
        Some(&token),
        Some(json!({ "userInput": "Latest news" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prompts = env.ai.take_prompts();
    assert_eq!(prompts.len(), 1);
    let tool_names: Vec<&str> = prompts[0]
        .tools
        .iter()
        .map(|tool| tool.function.name.as_str())
        .collect();
    assert!(tool_names.contains(&"webSearch"));
    assert!(tool_names.contains(&"fetchUrl"));

    // Plain HTTP search-result URLs are accepted and trimmed when added as sources.
    let (status, body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources"),
        Some(&token),
        Some(json!({ "link": "  http://example.com/http-source  " })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap()["link"],
        "http://example.com/http-source"
    );

    // Provider failures surface as 502 with the provider detail.
    *search.fail.lock() = true;
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        "/web-search?query=rust",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body.contains("Web search failed"));

    // Unconfigured deployments return 503.
    env.state.web_search = None;
    env.app = build_router(env.state.clone());
    let (status, body) = send_json(
        &env.app,
        Method::GET,
        "/web-search?query=rust",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("not configured"));
}

async fn send_internal_job(
    app: &Router,
    secret: &str,
    kind: &str,
    job_id: Uuid,
    attempt: u32,
    max_attempts: u32,
) -> (StatusCode, String) {
    let req = Request::builder()
        .method(Method::POST)
        .uri(format!("/internal/jobs/{kind}/{job_id}"))
        .header(INTERNAL_SECRET_HEADER, secret)
        .header("x-escruta-job-attempt", attempt.to_string())
        .header("x-escruta-job-max-attempts", max_attempts.to_string())
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn graph_rag_cross_source_extraction_traversal_and_agent_tools() {
    let embedding = Arc::new(MockEmbeddingProvider::new("mock-embed-kg"));
    let env = setup_test_env_with_graph_rag(
        embedding.clone(),
        Some(EmbeddingIndexType::Hnsw),
        false,
    )
    .await;
    let (_, token) = register_user(&env, "GraphRAG Tester").await;

    // 1. Create notebook
    let (status, nb_body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Molecular Biology GraphRAG" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let nb_id = serde_json::from_str::<Value>(&nb_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nb_uuid = Uuid::parse_str(&nb_id).unwrap();

    // 2. Create two sources that share a bridge entity ("Replication Fork")
    let (_, s1_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "DNA Unwinding",
            "content": "DNA Helicase unwinds double-stranded DNA to form the Replication Fork during synthesis."
        })),
    )
    .await;
    let s1_id = serde_json::from_str::<Value>(&s1_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let s1_uuid = Uuid::parse_str(&s1_id).unwrap();

    let (_, s2_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "Checkpoint Signaling",
            "content": "A stalled Replication Fork activates the ATR Checkpoint kinase, which arrests Cell Cycle progression."
        })),
    )
    .await;
    let s2_id = serde_json::from_str::<Value>(&s2_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let s2_uuid = Uuid::parse_str(&s2_id).unwrap();

    // 3. Process the 2 EXTRACT jobs -> should enqueue EMBED_SOURCE and INDEX_GRAPH jobs
    let extract_msgs = env.queue.take_messages();
    assert_eq!(extract_msgs.len(), 2);
    for msg in extract_msgs {
        let (st, _) = send_internal_job(
            &env.app,
            &env.state.config.internal_secret,
            "source",
            msg.job_id,
            1,
            4,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 4. Script structured GraphRAG extraction responses for the two sources
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: json!({
            "entities": [
                {
                    "name": "DNA Helicase",
                    "type": "METHOD",
                    "description": "Enzyme that unwinds double-stranded DNA.",
                    "aliases": ["Helicase"],
                    "chunkIndices": [0]
                },
                {
                    "name": "Replication Fork",
                    "type": "CONCEPT",
                    "description": "Y-shaped region where DNA strands separate for copying.",
                    "aliases": [],
                    "chunkIndices": [0]
                }
            ],
            "relations": [
                {
                    "source": "DNA Helicase",
                    "target": "Replication Fork",
                    "relation": "FORMS",
                    "description": "DNA Helicase unwinds strands to form the Replication Fork.",
                    "chunkIndex": 0
                }
            ]
        })
        .to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });
    env.ai.push_complete(AiCompletionResponse {
        content: json!({
            "entities": [
                {
                    "name": "Replication Fork",
                    "type": "CONCEPT",
                    "description": "Active replication site that can stall under DNA stress.",
                    "aliases": ["RF"],
                    "chunkIndices": [0]
                },
                {
                    "name": "ATR Checkpoint",
                    "type": "METHOD",
                    "description": "Kinase signaling checkpoint responding to stalled forks.",
                    "aliases": ["ATR"],
                    "chunkIndices": [0]
                },
                {
                    "name": "Cell Cycle",
                    "type": "CONCEPT",
                    "description": "Ordered phases of cell growth and division.",
                    "aliases": [],
                    "chunkIndices": [0]
                }
            ],
            "relations": [
                {
                    "source": "Replication Fork",
                    "target": "ATR Checkpoint",
                    "relation": "ACTIVATES",
                    "description": "A stalled Replication Fork activates ATR Checkpoint.",
                    "chunkIndex": 0
                },
                {
                    "source": "ATR Checkpoint",
                    "target": "Cell Cycle",
                    "relation": "ARRESTS",
                    "description": "ATR Checkpoint halts Cell Cycle progression.",
                    "chunkIndex": 0
                }
            ]
        })
        .to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });

    // 5. Process all enqueued background jobs (EMBED_SOURCE + INDEX_GRAPH for both sources)
    let bg_msgs = env.queue.take_messages();
    assert_eq!(
        bg_msgs.len(),
        4,
        "Each EXTRACT should enqueue both EMBED_SOURCE and INDEX_GRAPH"
    );
    for msg in bg_msgs {
        let (st, _) = send_internal_job(
            &env.app,
            &env.state.config.internal_secret,
            "source",
            msg.job_id,
            1,
            4,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // 6. Verify merged cross-source entity & native SurrealDB 4 graph edges
    let mut verify_res = env
        .state
        .db
        .query(
            r#"
            SELECT count() FROM kg_entities WHERE notebook = $nb GROUP ALL;
            SELECT VALUE mention_count FROM kg_entities WHERE notebook = $nb AND normalized_name = 'replication fork';
            SELECT VALUE array::len(embedding ?? []) FROM kg_entities WHERE notebook = $nb AND normalized_name = 'dna helicase';
            "#,
        )
        .bind(("nb", escruta_core::db::rid("notebooks", nb_uuid)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let entity_count = escruta_core::db::take_count(&mut verify_res, 0).unwrap();
    let fork_mentions: Vec<i64> = verify_res.take(1).unwrap();
    let emb_lens: Vec<i64> = verify_res.take(2).unwrap();
    assert_eq!(entity_count, 4, "Replication Fork must merge across both sources");
    assert_eq!(fork_mentions, vec![2], "Replication Fork must have 2 chunk mentions across sources");
    assert_eq!(emb_lens, vec![4], "KG entities must store vector embeddings when enabled");

    // 7. Verify multi-hop pathfinding across BOTH sources: DNA Helicase -> Replication Fork -> ATR Checkpoint -> Cell Cycle
    let paths_res = env
        .state
        .graph_rag
        .find_entity_paths(nb_uuid, None, "Helicase", "Cell Cycle", 4)
        .await
        .unwrap();
    assert_eq!(paths_res.paths.len(), 1);
    assert_eq!(paths_res.paths[0].hops.len(), 3);
    assert_eq!(paths_res.paths[0].hops[0].relation_type, "FORMS");
    assert_eq!(paths_res.paths[0].hops[1].relation_type, "ACTIVATES");
    assert_eq!(paths_res.paths[0].hops[2].relation_type, "ARRESTS");
    assert!(
        paths_res.evidence_docs.len() >= 2,
        "Evidence passages must come from both participating sources"
    );

    // 8. Verify selectedSourceIds scoping isolates Source 1 from Source 2
    let scoped_paths = env
        .state
        .graph_rag
        .find_entity_paths(nb_uuid, Some(&[s1_uuid]), "DNA Helicase", "Cell Cycle", 4)
        .await
        .unwrap();
    assert!(
        scoped_paths.to_entity.is_none() && scoped_paths.paths.is_empty(),
        "Entities from unselected Source 2 must not leak when scoped to Source 1"
    );
    let s2_search = env
        .state
        .graph_rag
        .search_graph(nb_uuid, Some(&[s2_uuid]), "ATR Checkpoint", 5)
        .await
        .unwrap();
    assert!(
        s2_search.entities.iter().any(|e| e.name == "ATR Checkpoint"),
        "Scoped search on Source 2 must find ATR Checkpoint"
    );

    // 9. Verify Agentic GraphRAG tools work end-to-end inside `/chat` and produce grounded citations
    env.ai.clear();
    env.ai.push_complete(AiCompletionResponse {
        content: String::new(),
        reasoning_content: None,
        tool_calls: vec![
            AiToolCall {
                id: "call_kg_search".to_string(),
                call_type: "function".to_string(),
                function: AiFunctionCall {
                    name: "searchKnowledgeGraph".to_string(),
                    arguments: json!({ "query": "Replication Fork" }).to_string(),
                },
            },
            AiToolCall {
                id: "call_kg_explore".to_string(),
                call_type: "function".to_string(),
                function: AiFunctionCall {
                    name: "exploreEntity".to_string(),
                    arguments: json!({ "entity": "Replication Fork", "depth": 2 }).to_string(),
                },
            },
            AiToolCall {
                id: "call_kg_paths".to_string(),
                call_type: "function".to_string(),
                function: AiFunctionCall {
                    name: "findEntityConnections".to_string(),
                    arguments: json!({
                        "fromEntity": "DNA Helicase",
                        "toEntity": "Cell Cycle",
                        "maxHops": 4
                    })
                    .to_string(),
                },
            },
        ],
    });
    env.ai.push_complete(AiCompletionResponse {
        content: "DNA Helicase forms the Replication Fork, which when stalled activates the ATR Checkpoint and arrests the Cell Cycle.".to_string(),
        reasoning_content: None,
        tool_calls: Vec::new(),
    });

    let (chat_status, chat_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/chat"),
        Some(&token),
        Some(json!({
            "userInput": "How does DNA Helicase connect to Cell Cycle arrest across my sources?"
        })),
    )
    .await;
    assert_eq!(chat_status, StatusCode::OK);
    let chat_json: Value = serde_json::from_str(&chat_body).unwrap();
    let cited = chat_json["citedSources"].as_array().unwrap();
    let cited_doc_ids: std::collections::HashSet<&str> = cited
        .iter()
        .filter_map(|c| c["documentId"].as_str())
        .collect();
    assert!(
        cited_doc_ids.contains(s1_id.as_str()) && cited_doc_ids.contains(s2_id.as_str()),
        "GraphRAG tool calls must collect grounded citations from both sources"
    );

    // 10. Delete Source 2 -> orphaned entities (ATR Checkpoint, Cell Cycle) must be cleaned up,
    // while DNA Helicase and Replication Fork remain intact.
    let (del_status, _) = send_json(
        &env.app,
        Method::DELETE,
        &format!("/notebooks/{nb_id}/sources/{s2_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(del_status, StatusCode::OK);

    let mut after_del = env
        .state
        .db
        .query("SELECT VALUE normalized_name FROM kg_entities WHERE notebook = $nb ORDER BY normalized_name ASC")
        .bind(("nb", escruta_core::db::rid("notebooks", nb_uuid)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let remaining_entities: Vec<String> = after_del.take(0).unwrap();
    assert_eq!(
        remaining_entities,
        vec!["dna helicase".to_string(), "replication fork".to_string()]
    );

    // 11. If an INDEX_GRAPH job fails permanently, the source stays READY (not FAILED)
    let (_, s3_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "Resilient Source",
            "content": "Even if background graph indexing fails, this source remains READY."
        })),
    )
    .await;
    let s3_id = serde_json::from_str::<Value>(&s3_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let s3_extract = env.queue.take_messages();
    assert_eq!(s3_extract.len(), 1);
    let (st, _) = send_internal_job(
        &env.app,
        &env.state.config.internal_secret,
        "source",
        s3_extract[0].job_id,
        1,
        2,
    )
    .await;
    assert_eq!(st, StatusCode::OK);

    env.ai.clear();
    env.ai.push_error(AppError::AiFatal(StatusCode::BAD_REQUEST));
    let s3_bg = env.queue.take_messages();
    for msg in s3_bg {
        let (st, _) = send_internal_job(
            &env.app,
            &env.state.config.internal_secret,
            "source",
            msg.job_id,
            2,
            2,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    let (st, s3_get) = send_json(
        &env.app,
        Method::GET,
        &format!("/notebooks/{nb_id}/sources/{s3_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<Value>(&s3_get).unwrap()["status"],
        "READY",
        "failed background INDEX_GRAPH job must never downgrade a READY source to FAILED"
    );
}

#[tokio::test]
async fn vector_index_reconciles_when_embedding_dimensions_change() {
    let env = setup_test_env_with_embeddings(
        Arc::new(MockEmbeddingProvider::new("mock-embed-4d")),
        EmbeddingIndexType::Hnsw,
        false,
    )
    .await;
    let (_, token) = register_user(&env, "Dim Migration Tester").await;

    let (_, nb_body) = send_json(
        &env.app,
        Method::POST,
        "/notebooks",
        Some(&token),
        Some(json!({ "title": "Dimension Migration Notebook" })),
    )
    .await;
    let nb_id = serde_json::from_str::<Value>(&nb_body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let nb_uuid = Uuid::parse_str(&nb_id).unwrap();

    let (st, s1_body) = send_json(
        &env.app,
        Method::POST,
        &format!("/notebooks/{nb_id}/sources/text"),
        Some(&token),
        Some(json!({
            "title": "Photon Correlations",
            "content": "Nonlocal photon correlations violate Bell inequalities across distant detectors."
        })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED);
    let s1_id = Uuid::parse_str(
        serde_json::from_str::<Value>(&s1_body).unwrap()["id"]
            .as_str()
            .unwrap(),
    )
    .unwrap();

    // Process EXTRACT -> EMBED_SOURCE (4-dim)
    for msg in env.queue.take_messages() {
        let (st, _) = send_internal_job(
            &env.app,
            &env.state.config.internal_secret,
            "source",
            msg.job_id,
            1,
            2,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }
    for msg in env.queue.take_messages() {
        let (st, _) = send_internal_job(
            &env.app,
            &env.state.config.internal_secret,
            "source",
            msg.job_id,
            1,
            2,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
    }

    // Seed a 4-dim KG entity as well
    let ent_id = escruta_core::db::rid("kg_entities", Uuid::now_v7());
    env.state
        .db
        .query(
            r#"
            CREATE $id CONTENT {
                notebook: $nb,
                name: 'Bell Inequality',
                normalized_name: 'bell inequality',
                entity_type: 'THEORY',
                description: 'Quantum nonlocality bound',
                aliases: [],
                mention_count: 1,
                embedding: [1.0, 0.0, 0.0, 0.0],
                embedding_model: 'mock-embed-4d'
            } RETURN NONE
            "#,
        )
        .bind(("id", ent_id.clone()))
        .bind(("nb", escruta_core::db::rid("notebooks", nb_uuid)))
        .await
        .unwrap()
        .check()
        .unwrap();

    // Now switch vector index configuration from 4 dims to 8 dims
    escruta_core::db::ensure_vector_index_with_params(
        &env.state.db,
        EmbeddingIndexType::Hnsw,
        8,
    )
    .await
    .expect("reconciling vector index from dim=4 to dim=8 must succeed");

    // Old 4-dim embeddings must have been cleared so 8-dim writes & searches succeed
    let mut cleared_res = env
        .state
        .db
        .query("SELECT VALUE count() FROM source_chunks WHERE source = $src AND embedding IS NOT NONE GROUP ALL")
        .bind(("src", escruta_core::db::rid("sources", s1_id)))
        .await
        .unwrap()
        .check()
        .unwrap();
    let remaining_4d: Option<i64> = cleared_res.take(0).unwrap();
    assert_eq!(remaining_4d.unwrap_or(0), 0);

    // Writing an 8-dim vector to both source_chunks and kg_entities must now succeed
    let vec8: Vec<f32> = vec![0.125; 8];
    env.state
        .db
        .query(
            r#"
            UPDATE source_chunks SET embedding = $v, embedding_model = 'mock-8d' WHERE source = $src RETURN NONE;
            UPDATE $ent SET embedding = $v, embedding_model = 'mock-8d' RETURN NONE;
            "#,
        )
        .bind(("v", vec8))
        .bind(("src", escruta_core::db::rid("sources", s1_id)))
        .bind(("ent", ent_id))
        .await
        .unwrap()
        .check()
        .unwrap();

    // Even if a query runs with 4-dim provider against 8-dim rows, array::len guard prevents cosine() crash
    let hits = env
        .state
        .retrieval
        .search(nb_uuid, None, "Bell inequalities", 5)
        .await;
    assert!(!hits.is_empty());

    let kg_hits = env
        .state
        .graph_rag
        .search_graph(nb_uuid, None, "Bell Inequality", 5)
        .await
        .unwrap();
    assert!(!kg_hits.entities.is_empty());
}
