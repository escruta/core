use escruta_core::config::{AppConfig, DEFAULT_DEV_INTERNAL_SECRET};
use escruta_core::db;
use escruta_core::routes::build_router;
use escruta_core::services::ai::OpenAiProvider;
use escruta_core::services::email::CloudflareEmailService;
use escruta_core::services::embedding::{build_embedding_provider, build_embeddings_url};
use escruta_core::services::extractor::build_content_extractor;
use escruta_core::services::queue::{
    JobQueue, LocalChannelJobQueue, QueueJobKind, QueueJobMessage, WorkerJobQueue,
};
use escruta_core::services::realtime::{
    LocalWsRealtimeHub, RealtimePublisher, WorkerRealtimePublisher,
};
use escruta_core::services::storage::{BlobStorage, MemoryBlobStorage, WorkerR2BlobStorage};
use escruta_core::state::AppState;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv_override();
    let mut config = AppConfig::from_env();
    init_tracing(&config);

    // In local `cf dev` under Docker Desktop (Linux/macOS/Windows), `host.docker.internal`
    // routes directly to host loopback (`127.0.0.1`), bypassing Docker Desktop's VM gateway
    // mismatch with workerd's 172.17.0.1 egress listener. In production these env vars are unset.
    if (!config.dev_host_bindings_url.is_empty() || !config.dev_host_db_url.is_empty())
        && tokio::net::lookup_host("host.docker.internal:80")
            .await
            .is_ok()
    {
        if !config.dev_host_bindings_url.is_empty() {
            config.bindings_url = config.dev_host_bindings_url.clone();
        }
        if !config.dev_host_db_url.is_empty() {
            config.db_url = config.dev_host_db_url.clone();
        }
    }

    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("migrate") {
        let endpoint = config.surreal_endpoint()?;
        tracing::info!(
            "Running SurrealDB 4 migrations against {} (ns: {}, db: {})...",
            endpoint,
            config.db_namespace,
            config.db_database
        );
        let database = db::connect(&config).await?;
        db::run_migrations(&database).await?;
        db::ensure_vector_index(&database, &config).await?;
        tracing::info!("SurrealDB 4 schema migrations completed");
        return Ok(());
    }

    let endpoint = config.surreal_endpoint()?;
    tracing::info!(
        "Connecting to SurrealDB 4 at {} (ns: {}, db: {})...",
        endpoint,
        config.db_namespace,
        config.db_database
    );
    let database = db::connect(&config).await?;
    if config.db_auto_migrate {
        db::run_migrations(&database).await?;
        db::ensure_vector_index(&database, &config).await?;
        tracing::info!("SurrealDB 4 schema migrations verified");
    }

    let ai = Arc::new(OpenAiProvider::new(&config)?);
    tracing::info!(
        "AI provider configured: {} (model: {})",
        escruta_core::services::ai::build_completions_url(&config.ai_base_url),
        config.ai_model
    );
    let embedding = build_embedding_provider(&config)?;
    if embedding.is_enabled() {
        tracing::info!(
            "Embedding provider configured: {} (model: {}, dim: {}, index: {})",
            build_embeddings_url(&config.embedding_base_url),
            embedding.model_name(),
            embedding.dimensions(),
            config.embedding_index_type.as_surql_str()
        );
    } else {
        tracing::info!(
            "Embedding provider disabled (ESCRUTA_EMBEDDING_MODEL not set); using BM25 full-text retrieval"
        );
    }
    let extractor = build_content_extractor(&config)?;
    tracing::info!(
        "Content extractor configured: URL extraction via TinyFish, uploaded files parsed locally"
    );
    if config.is_web_search_configured() {
        tracing::info!("Web search configured: provider tinyfish");
    } else {
        tracing::warn!(
            "Web search tools disabled: configure ESCRUTA_TINYFISH_API_KEY"
        );
    }
    let email_sender = Arc::new(CloudflareEmailService::new(&config)?);

    struct RuntimeAdapters {
        blob_storage: Arc<dyn BlobStorage>,
        job_queue: Arc<dyn JobQueue>,
        realtime_publisher: Arc<dyn RealtimePublisher>,
        local_ws_hub: Option<LocalWsRealtimeHub>,
        local_queue_rx: Option<mpsc::UnboundedReceiver<QueueJobMessage>>,
    }

    let adapters = if config.is_cloudflare_serverless() {
        if config.internal_secret == DEFAULT_DEV_INTERNAL_SECRET {
            tracing::warn!(
                "ESCRUTA_INTERNAL_SECRET is using the default dev value; configure a strong secret via `cf workers secrets update ESCRUTA_INTERNAL_SECRET --worker escruta-core` in production"
            );
        }
        tracing::info!(
            "Running in Cloudflare Serverless mode (bindings gateway: {})",
            config.bindings_url
        );
        RuntimeAdapters {
            blob_storage: Arc::new(WorkerR2BlobStorage::new(&config)?),
            job_queue: Arc::new(WorkerJobQueue::new(&config)?),
            realtime_publisher: Arc::new(WorkerRealtimePublisher::new(&config)?),
            local_ws_hub: None,
            local_queue_rx: None,
        }
    } else {
        tracing::info!(
            "Running in standalone local-development mode (in-memory blob store, local job worker, Axum WebSocket hub)"
        );
        let (local_queue, rx) = LocalChannelJobQueue::channel();
        let ws_hub = LocalWsRealtimeHub::new();
        RuntimeAdapters {
            blob_storage: Arc::new(MemoryBlobStorage::new()),
            job_queue: Arc::new(local_queue),
            realtime_publisher: Arc::new(ws_hub.clone()),
            local_ws_hub: Some(ws_hub),
            local_queue_rx: Some(rx),
        }
    };

    let port = config.port;
    let state = AppState::build(
        config,
        database,
        adapters.blob_storage,
        adapters.job_queue,
        adapters.realtime_publisher,
        adapters.local_ws_hub,
        ai,
        embedding,
        extractor,
        email_sender,
    );

    if let Some(mut rx) = adapters.local_queue_rx {
        let worker_state = state.clone();
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let s = worker_state.clone();
                tokio::spawn(async move {
                    match msg.kind {
                        QueueJobKind::Source => {
                            let _ = s.source_jobs.process_job(msg.job_id, 1, true).await;
                        }
                        QueueJobKind::Tool => {
                            let _ = s.tools_generation.process_job(msg.job_id, 1, true).await;
                        }
                    }
                });
            }
        });
    }

    let realtime_for_shutdown = state.realtime.clone();
    let app = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Escruta Core (Serverless) listening on http://{}", addr);

    let (graceful_tx, mut graceful_rx) = tokio::sync::watch::channel(false);
    let (force_tx, mut force_rx) = tokio::sync::watch::channel(false);

    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("Shutdown signal received, draining in-flight requests...");
        realtime_for_shutdown.close_all();
        let _ = graceful_tx.send(true);

        tokio::select! {
            _ = wait_for_signal() => {
                tracing::warn!("Second shutdown signal received; forcing immediate exit");
            }
            _ = tokio::time::sleep(Duration::from_secs(15)) => {
                tracing::warn!("Graceful shutdown drain timed out after 15s; forcing exit");
            }
        }
        let _ = force_tx.send(true);
    });

    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = graceful_rx.wait_for(|&v| v).await;
    });

    tokio::select! {
        res = server => {
            res?;
            tracing::info!("Escruta Core shut down cleanly");
        }
        _ = force_rx.wait_for(|&v| v) => {
            tracing::info!("Escruta Core exited");
        }
    }

    Ok(())
}

fn init_tracing(config: &AppConfig) {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    if config.log_format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .with_current_span(false)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }
}

async fn wait_for_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
