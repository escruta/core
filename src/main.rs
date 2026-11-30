use escruta_core::config::AppConfig;
use escruta_core::db;
use escruta_core::metrics::init_metrics;
use escruta_core::routes::build_router;
use escruta_core::services::ai::OpenAiProvider;
use escruta_core::services::email::SmtpEmailService;
use escruta_core::services::helper::HttpHelperService;
use escruta_core::state::AppState;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = dotenvy::dotenv_override();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = AppConfig::from_env();
    let prometheus = init_metrics();

    tracing::info!("Connecting to MariaDB...");
    let pool = db::create_pool(&config).await?;
    db::run_migrations(&pool).await?;
    tracing::info!("Database migrations verified");

    let redis_url = config.redis_url();
    let redis_client = redis::Client::open(redis_url.clone())?;
    let redis_cfg = redis::aio::ConnectionManagerConfig::new()
        .set_connection_timeout(Duration::from_secs(2))
        .set_response_timeout(Duration::from_secs(2));
    let redis = redis::aio::ConnectionManager::new_with_config(redis_client, redis_cfg).await?;
    tracing::info!("Connected to Redis at {}:{}", config.kv_host, config.kv_port);

    let ai = Arc::new(OpenAiProvider::new(&config)?);
    tracing::info!(
        "AI provider configured: {} (model: {})",
        escruta_core::services::ai::build_completions_url(&config.ai_base_url),
        config.ai_model
    );
    let helper = Arc::new(HttpHelperService::new(pool.clone(), &config)?);
    let email_sender = Arc::new(SmtpEmailService::new(&config));

    let port = config.port;
    let heartbeat_ms = config.sse_heartbeat_ms;
    let state = AppState::build(
        config,
        pool,
        redis,
        prometheus,
        ai,
        helper,
        email_sender,
    );

    state.sse_notifications.spawn_redis_listener(redis_url);
    state.sse_notifications.spawn_heartbeat_task(heartbeat_ms);
    state.source_jobs.resume_pending_jobs().await;

    let sse_for_shutdown = state.sse_notifications.clone();
    let app = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("Escruta Core (Rust) listening on http://{}", addr);

    let (graceful_tx, mut graceful_rx) = tokio::sync::watch::channel(false);
    let (force_tx, mut force_rx) = tokio::sync::watch::channel(false);

    tokio::spawn(async move {
        wait_for_signal().await;
        tracing::info!("Shutdown signal received, closing SSE streams and draining connections...");
        sse_for_shutdown.close_all();
        let _ = graceful_tx.send(true);

        // Allow a brief grace period for active requests, or exit immediately on a second signal.
        tokio::select! {
            _ = wait_for_signal() => {
                tracing::warn!("Second shutdown signal received; forcing immediate exit");
            }
            _ = tokio::time::sleep(Duration::from_secs(10)) => {
                tracing::warn!("Graceful shutdown drain timed out after 10s; forcing exit");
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
