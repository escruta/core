use crate::config::{AppConfig, DEFAULT_DEV_INTERNAL_SECRET};
use crate::db;
use crate::error::AppError;
use crate::routes::build_router;
use crate::services::ai::OpenAiProvider;
use crate::services::email::WorkerEmailService;
use crate::services::embedding::{build_embedding_provider, build_embeddings_url};
use crate::services::extractor::build_content_extractor;
use crate::services::queue::{JobExecutionOutcome, QueueJobKind, QueueJobMessage};
use crate::services::realtime::{
    RealtimeEnvelope, WorkerRealtimePublisher, verify_ws_ticket_with_secret,
};
use crate::services::storage::WorkerR2BlobStorage;
use crate::services::queue::WorkerQueueJobQueue;
use crate::state::AppState;
use axum::body::Body;
use axum::http::{Method, StatusCode};
use axum::response::IntoResponse;
use std::fmt;
use std::sync::{Arc, Once};
use tokio::sync::OnceCell;
use worker::{
    Context, DurableObject, Env, HttpRequest, MessageBatch, MessageExt, State, WebSocket,
    WebSocketIncomingMessage, WebSocketPair, durable_object, event,
};

struct WorkerRuntime {
    state: AppState,
    app: axum::Router,
}

static RUNTIME: OnceCell<WorkerRuntime> = OnceCell::const_new();
static TRACING_INIT: Once = Once::new();

struct WasmEventVisitor {
    message: String,
    fields: Vec<String>,
}

impl tracing::field::Visit for WasmEventVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        if field.name() == "message" {
            self.message = format!("{value:?}");
        } else {
            self.fields.push(format!("{}={:?}", field.name(), value));
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message = value.to_string();
        } else {
            self.fields.push(format!("{}={}", field.name(), value));
        }
    }
}

struct WasmTracingSubscriber;

impl tracing::Subscriber for WasmTracingSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::INFO
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(
        &self,
        _span: &tracing::span::Id,
        _follows: &tracing::span::Id,
    ) {
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = WasmEventVisitor {
            message: String::new(),
            fields: Vec::new(),
        };
        event.record(&mut visitor);
        let line = if visitor.fields.is_empty() {
            visitor.message
        } else {
            format!("{} {}", visitor.message, visitor.fields.join(" "))
        };
        match *event.metadata().level() {
            tracing::Level::ERROR => worker::console_error!("{line}"),
            tracing::Level::WARN => worker::console_warn!("{line}"),
            _ => worker::console_log!("{line}"),
        }
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

fn init_wasm_tracing() {
    TRACING_INIT.call_once(|| {
        let _ = tracing::subscriber::set_global_default(WasmTracingSubscriber);
    });
}

fn env_value(env: &Env, key: &str) -> Option<String> {
    env.var(key)
        .ok()
        .map(|value| value.to_string())
        .or_else(|| env.secret(key).ok().map(|value| value.to_string()))
}

fn resolve_internal_secret(env: &Env) -> String {
    env_value(env, "ESCRUTA_INTERNAL_SECRET")
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DEV_INTERNAL_SECRET.to_string())
}

async fn build_runtime(env: &Env) -> anyhow::Result<WorkerRuntime> {
    init_wasm_tracing();
    let config = AppConfig::from_lookup(|key| env_value(env, key));

    worker::console_log!(
        "Escruta Core Worker initializing (database: {}, model: {})",
        config.surreal_endpoint().unwrap_or_else(|_| config.db_url.clone()),
        config.ai_model
    );

    let database = db::connect(&config).await?;
    if config.db_auto_migrate {
        db::run_migrations(&database).await?;
        db::ensure_vector_index(&database, &config).await?;
        worker::console_log!("SurrealDB schema migrations verified");
    }

    let ai = Arc::new(OpenAiProvider::new(&config)?);
    worker::console_log!(
        "AI provider configured: {} (model: {})",
        crate::services::ai::build_completions_url(&config.ai_base_url),
        config.ai_model
    );

    let embedding = build_embedding_provider(&config)?;
    if embedding.is_enabled() {
        worker::console_log!(
            "Embedding provider configured: {} (model: {}, dim: {}, index: {})",
            build_embeddings_url(&config.embedding_base_url),
            embedding.model_name(),
            embedding.dimensions(),
            config.embedding_index_type.as_surql_str()
        );
    } else {
        worker::console_log!(
            "Embedding provider disabled (ESCRUTA_EMBEDDING_MODEL not set); using BM25 full-text retrieval"
        );
    }

    let extractor = build_content_extractor(&config)?;
    let email_sender = Arc::new(WorkerEmailService::new(env, &config)?);
    let blob_storage = Arc::new(WorkerR2BlobStorage::new(env.clone()));
    let job_queue = Arc::new(WorkerQueueJobQueue::new(env.clone()));
    let realtime_publisher = Arc::new(WorkerRealtimePublisher::new(env)?);

    let state = AppState::build(
        config,
        database,
        blob_storage,
        job_queue,
        realtime_publisher,
        ai,
        embedding,
        extractor,
        email_sender,
    );
    let app = build_router(state.clone());

    Ok(WorkerRuntime { state, app })
}

async fn runtime(env: &Env) -> anyhow::Result<&'static WorkerRuntime> {
    let env = env.clone();
    RUNTIME
        .get_or_try_init(move || async move { build_runtime(&env).await })
        .await
}

fn text_problem(status: StatusCode, detail: &str) -> axum::http::Response<Body> {
    AppError::status(status, detail).into_response()
}

fn json_error(status: StatusCode, error: &str) -> axum::http::Response<Body> {
    let body = serde_json::json!({ "error": error }).to_string();
    axum::http::Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap_or_else(|_| AppError::status(status, error).into_response())
}

async fn handle_websocket_upgrade(
    req: HttpRequest,
    env: Env,
) -> worker::Result<axum::http::Response<Body>> {
    let upgrade = req
        .headers()
        .get("upgrade")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    if !upgrade.eq_ignore_ascii_case("websocket") {
        return Ok(json_error(
            StatusCode::UPGRADE_REQUIRED,
            "Expected Upgrade: websocket",
        ));
    }

    let ticket = url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes())
        .find(|(key, _)| key == "ticket")
        .map(|(_, value)| value.into_owned())
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    if ticket.is_empty() {
        return Ok(json_error(StatusCode::UNAUTHORIZED, "Missing WebSocket ticket"));
    }

    let secret = resolve_internal_secret(&env);
    let Some(user_id) = verify_ws_ticket_with_secret(&secret, &ticket) else {
        return Ok(json_error(
            StatusCode::UNAUTHORIZED,
            "Invalid or expired WebSocket ticket",
        ));
    };

    let namespace = env
        .durable_object("USER_REALTIME_HUB")
        .map_err(|err| worker::Error::RustError(format!("USER_REALTIME_HUB binding unavailable: {err}")))?;
    let stub = namespace
        .get_by_name(&user_id.to_string())
        .map_err(|err| worker::Error::RustError(format!("Failed to resolve UserRealtimeHub: {err}")))?;
    let worker_req = worker::Request::try_from(req)?;
    let response = stub.fetch_with_request(worker_req).await?;
    let response: axum::http::Response<Body> = response.into();
    Ok(response)
}

#[event(fetch)]
pub async fn fetch_handler(
    req: HttpRequest,
    env: Env,
    _ctx: Context,
) -> worker::Result<axum::http::Response<Body>> {
    let path = req.uri().path().to_string();
    if path == "/internal" || path.starts_with("/internal/") {
        return Ok(AppError::NotFound(None).into_response());
    }

    if path == "/api/notifications/ws" && req.method() == Method::GET {
        return handle_websocket_upgrade(req, env).await;
    }

    let rt = match runtime(&env).await {
        Ok(rt) => rt,
        Err(err) => {
            worker::console_error!("Failed to initialize Escruta Core Worker: {err:#}");
            return Ok(text_problem(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to initialize Escruta Core Worker",
            ));
        }
    };

    let app = rt.app.clone();
    match tower::ServiceExt::oneshot(app, req).await {
        Ok(response) => Ok(response),
        Err(infallible) => match infallible {},
    }
}

#[event(queue)]
pub async fn queue_handler(
    batch: MessageBatch<QueueJobMessage>,
    env: Env,
    _ctx: Context,
) -> worker::Result<()> {
    let rt = runtime(&env)
        .await
        .map_err(|err| worker::Error::RustError(format!("Failed to initialize Worker: {err:#}")))?;
    let state = rt.state.clone();
    let max_attempts = state.config.job_max_attempts.max(1);

    for raw in batch.raw_iter() {
        let parsed: Result<QueueJobMessage, _> = serde_wasm_bindgen::from_value(raw.body());
        let message = match parsed {
            Ok(message) => message,
            Err(err) => {
                worker::console_error!("Dropping malformed queue message: {err:?}");
                raw.ack();
                continue;
            }
        };

        let attempt = raw.attempts().max(1);
        let is_final = attempt >= max_attempts;
        let outcome = match message.kind {
            QueueJobKind::Source => {
                state
                    .source_jobs
                    .process_job(message.job_id, attempt, is_final)
                    .await
            }
            QueueJobKind::Tool => {
                state
                    .tools_generation
                    .process_job(message.job_id, attempt, is_final)
                    .await
            }
        };

        match outcome {
            JobExecutionOutcome::Ack => raw.ack(),
            JobExecutionOutcome::Retry(reason) => {
                if is_final {
                    match message.kind {
                        QueueJobKind::Source => {
                            state.source_jobs.fail_job(message.job_id, &reason).await;
                        }
                        QueueJobKind::Tool => {
                            state.tools_generation.fail_job(message.job_id, &reason).await;
                        }
                    }
                    raw.ack();
                } else {
                    worker::console_warn!(
                        "Queued {:?} job {} (attempt {}/{}) will retry: {}",
                        message.kind,
                        message.job_id,
                        attempt,
                        max_attempts,
                        reason
                    );
                    raw.retry();
                }
            }
        }
    }

    Ok(())
}

#[durable_object]
pub struct UserRealtimeHub {
    state: State,
    #[allow(dead_code)]
    env: Env,
}

impl DurableObject for UserRealtimeHub {
    fn new(state: State, env: Env) -> Self {
        Self { state, env }
    }

    async fn fetch(&self, mut req: worker::Request) -> worker::Result<worker::Response> {
        if req.method() == worker::Method::Post && req.path() == "/publish" {
            let payload: RealtimeEnvelope = req.json().await?;
            let frame = serde_json::to_string(&payload)
                .map_err(|err| worker::Error::RustError(err.to_string()))?;
            let mut delivered = 0u32;
            for ws in self.state.get_websockets() {
                match ws.send_with_str(&frame) {
                    Ok(()) => delivered += 1,
                    Err(_) => {
                        let _ = ws.close(Some(1011), Some("Failed to deliver event"));
                    }
                }
            }
            return worker::Response::from_json(&serde_json::json!({ "delivered": delivered }));
        }

        let upgrade = req
            .headers()
            .get("Upgrade")?
            .unwrap_or_default();
        if !upgrade.eq_ignore_ascii_case("websocket") {
            return worker::Response::error("Expected Upgrade: websocket", 426);
        }

        let pair = WebSocketPair::new()?;
        let client = pair.client;
        let server = pair.server;
        self.state.accept_web_socket(&server);

        worker::Response::from_websocket(client)
    }

    async fn websocket_message(
        &self,
        ws: WebSocket,
        message: WebSocketIncomingMessage,
    ) -> worker::Result<()> {
        if let WebSocketIncomingMessage::String(text) = message
            && text == "ping"
        {
            ws.send_with_str("pong")?;
        }
        Ok(())
    }

    async fn websocket_close(
        &self,
        ws: WebSocket,
        code: usize,
        reason: String,
        _was_clean: bool,
    ) -> worker::Result<()> {
        let valid = (1000..5000).contains(&code) && ![1004, 1005, 1006, 1015].contains(&code);
        if valid {
            let _ = ws.close(Some(code as u16), Some(reason.as_str()));
        } else {
            let _ = ws.close(None, None::<&str>);
        }
        Ok(())
    }

    async fn websocket_error(&self, ws: WebSocket, _error: worker::Error) -> worker::Result<()> {
        let _ = ws.close(Some(1011), Some("WebSocket error"));
        Ok(())
    }
}
