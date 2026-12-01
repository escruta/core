use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::Router;
use escruta_core::config::AppConfig;
use escruta_core::db;
use escruta_core::error::AppResult;
use escruta_core::metrics::init_metrics;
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
use escruta_core::services::extractor::ContentExtractor;
use escruta_core::state::AppState;
use http_body_util::BodyExt;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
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
    async fn send_verification_code(&self, email: &str, code: &str) {
        self.codes
            .lock()
            .insert(email.to_lowercase(), code.to_string());
    }
}

#[derive(Default)]
struct MockContentExtractor {
    extract_responses: Mutex<HashMap<String, ExtractorResponse>>,
}

#[async_trait]
impl ContentExtractor for MockContentExtractor {
    async fn extract_file(&self, _file_path: &Path, filename: &str) -> AppResult<ExtractorResponse> {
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

enum ScriptedStep {
    Complete(AiCompletionResponse),
    Stream(Vec<AiStreamChunk>),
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
            None => {
                let _ = tx.send(Ok(AiStreamChunk::Content("Default streamed reply".to_string())));
                let _ = tx.send(Ok(AiStreamChunk::Done));
            }
        }
        Ok(rx)
    }
}

// ======================== Test Harness ========================

struct TestEnv {
    app: Router,
    state: AppState,
    email: Arc<MockEmailSender>,
    ai: Arc<MockAiProvider>,
    extractor: Arc<MockContentExtractor>,
}

async fn setup_test_env() -> TestEnv {
    setup_test_env_with_rate_limit(false).await
}

async fn setup_test_env_with_rate_limit(rate_limit_enabled: bool) -> TestEnv {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .try_init();
    let mut config = AppConfig::from_env();
    let default_url = if cfg!(feature = "embedded") {
        "mem://"
    } else {
        "ws://127.0.0.1:8000"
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
    config.rate_limit_enabled = rate_limit_enabled;
    config.rate_limit_auth = 2;
    config.rate_limit_window_seconds = 60;
    config.uploads_dir = std::env::temp_dir().join("escruta-rust-test-uploads");

    let database = db::connect(&config)
        .await
        .expect("SurrealDB 4 must be reachable for integration tests (start via `docker compose up -d` or pass `--features embedded`)");

    db::run_migrations(&database)
        .await
        .expect("SurrealDB 4 migrations should run cleanly");

    let ai = Arc::new(MockAiProvider::default());
    let extractor = Arc::new(MockContentExtractor::default());
    let email = Arc::new(MockEmailSender::default());
    let prometheus = init_metrics();

    let state = AppState::build(
        config,
        database,
        prometheus,
        ai.clone(),
        extractor.clone(),
        email.clone(),
    );
    let app = build_router(state.clone());

    TestEnv {
        app,
        state,
        email,
        ai,
        extractor,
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

    // 1. Actuator protected endpoints require auth
    let (status, _) = send_json(&env.app, Method::GET, "/actuator/prometheus", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send_json(
        &env.app,
        Method::GET,
        "/actuator/prometheus",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("http_server_requests_total"));

    let (status, body) =
        send_json(&env.app, Method::GET, "/actuator/info", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("Escruta Core"));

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

    // 4. Cross-instance LIVE SELECT SSE fan-out delivers events across two SseNotificationService nodes
    if env.state.config.supports_live_queries() {
        use escruta_core::services::sse_notifications::SseNotificationService;
        use axum::response::IntoResponse;

        let node_b = SseNotificationService::new(env.state.db.clone(), true);
        node_b.spawn_live_listener();
        // Give LIVE SELECT subscription a moment to register
        tokio::time::sleep(Duration::from_millis(150)).await;

        let target_user = Uuid::new_v4();
        let sse_resp = node_b.register(target_user).into_response();
        let mut body_stream = sse_resp.into_body();

        env.state.sse_notifications.publish(
            target_user,
            "source.updated",
            &json!({ "status": "READY" }),
        );

        let frame = tokio::time::timeout(Duration::from_secs(5), body_stream.frame())
            .await
            .expect("timed out waiting for LIVE SELECT SSE event")
            .expect("stream ended")
            .expect("frame error");
        let text = String::from_utf8_lossy(frame.data_ref().unwrap()).to_string();
        assert!(text.contains("event:source.updated"));
        assert!(text.contains("\"READY\""));
        node_b.close_all();
    }

    // 5. Diamond cascade delete on user removes notebook, sources, chunks, and tokens cleanly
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
