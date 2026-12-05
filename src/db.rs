use crate::config::{AppConfig, DbAuthLevel, EmbeddingIndexType};
use chrono::{DateTime, Utc};
use rand::Rng;
use std::sync::Arc;
use std::time::Duration;
use surrealdb::engine::any::{self, Any};
use surrealdb::opt::auth::{Database, Namespace, Root};
use surrealdb::opt::Config;
use surrealdb::types::{Array, Number, Object, RecordId, RecordIdKey, SurrealValue, ToSql, Value};
use surrealdb::{IndexedResults, Surreal};
use uuid::Uuid;

pub type Db = Arc<Surreal<Any>>;

const MIGRATIONS: &[(&str, &str, &str)] = &[
    (
        "0001_schema",
        "Unified SurrealDB 4 multi-model schema (named types, graph edges, composite IDs, materialized refs, f32 vectors)",
        include_str!("../migrations/0001_schema.surql"),
    ),
    (
        "0002_knowledge_graph",
        "Knowledge graph entities, relations, chunk mentions, and GraphRAG indexing jobs",
        include_str!("../migrations/0002_knowledge_graph.surql"),
    ),
];

#[derive(Debug, SurrealValue)]
struct MigrationRecord {
    #[allow(dead_code)]
    id: RecordId,
    #[allow(dead_code)]
    description: String,
    #[allow(dead_code)]
    applied_at: DateTime<Utc>,
}

#[derive(Debug, SurrealValue)]
struct CountRow {
    count: i64,
}

/// Connects to SurrealDB 4 (including SurrealDB Earth over `wss://` or `https://`,
/// self-hosted SurrealDB 4 over `ws://`/`http://`, or embedded `mem://` in tests).
///
/// Retries transient startup / Earth cold-start `503` responses with exponential backoff.
pub async fn connect(config: &AppConfig) -> anyhow::Result<Db> {
    let endpoint = config.surreal_endpoint()?;
    let is_local_mem = endpoint == "memory"
        || endpoint.starts_with("memory?")
        || endpoint.starts_with("mem://");

    let delays_ms = [150u64, 300, 600, 1_200, 2_000, 3_000];
    let mut attempt = 0usize;

    loop {
        match connect_once(&endpoint, is_local_mem, config).await {
            Ok(db) => return Ok(Arc::new(db)),
            Err(err) => {
                if attempt < delays_ms.len() && is_retryable_error(&err) {
                    let jitter = rand::rng().random_range(0..=150);
                    let delay = Duration::from_millis(delays_ms[attempt] + jitter);
                    tracing::warn!(
                        "SurrealDB connection attempt {} failed ({}); retrying in {:?}...",
                        attempt + 1,
                        err,
                        delay
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

async fn connect_once(
    endpoint: &str,
    is_local_mem: bool,
    config: &AppConfig,
) -> anyhow::Result<Surreal<Any>> {
    let surreal_cfg = Config::new()
        .query_timeout(Duration::from_secs(30))
        .transaction_timeout(Duration::from_secs(30));

    let db = any::connect((endpoint.to_string(), surreal_cfg)).await?;

    if !is_local_mem {
        let token = config.db_token.trim();
        if !token.is_empty() {
            db.authenticate(token).await?;
        } else if !config.db_user.trim().is_empty() {
            match config.db_auth_level {
                DbAuthLevel::Root => {
                    db.signin(Root {
                        username: config.db_user.clone(),
                        password: config.db_password.clone(),
                    })
                    .await?;
                }
                DbAuthLevel::Namespace => {
                    db.signin(Namespace {
                        namespace: config.db_namespace.clone(),
                        username: config.db_user.clone(),
                        password: config.db_password.clone(),
                    })
                    .await?;
                }
                DbAuthLevel::Database => {
                    db.signin(Database {
                        namespace: config.db_namespace.clone(),
                        database: config.db_database.clone(),
                        username: config.db_user.clone(),
                        password: config.db_password.clone(),
                    })
                    .await?;
                }
                DbAuthLevel::None => {}
            }
        }
    }

    db.use_ns(&config.db_namespace)
        .use_db(&config.db_database)
        .await?;

    Ok(db)
}

fn is_retryable_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("503")
        || msg.contains("507")
        || msg.contains("temporarily")
        || msg.contains("busy")
        || msg.contains("connection refused")
        || msg.contains("timed out")
        || msg.contains("reset")
        || msg.contains("conflict")
        || msg.contains("can be retried")
        || msg.contains("failed transaction")
}

/// Applies embedded SurrealQL migrations atomically and idempotently.
///
/// Each migration executes inside a single `BEGIN TRANSACTION ... COMMIT TRANSACTION`
/// block (the recommended pattern for SurrealDB Earth so schema commits in one durable
/// round trip) and is recorded in `_migrations`. Retries transient write conflicts when
/// multiple instances boot against a fresh database simultaneously.
pub async fn run_migrations(db: &Db) -> anyhow::Result<()> {
    let delays_ms = [100u64, 250, 500, 1_000, 1_500, 2_500, 3_500];

    for &(version, description, sql) in MIGRATIONS {
        let mut attempt = 0usize;
        loop {
            if is_migration_applied(db, version).await {
                break;
            }

            let apply_res: anyhow::Result<()> = async {
                let mut res = db.query(sql).await?;
                let errors = res.take_errors();
                if !errors.is_empty()
                    && let Some(root_err) = errors
                        .values()
                        .find(|e| {
                            let msg = e.message();
                            !msg.contains("not executed due to a failed transaction")
                                && !msg.contains("not executed due to a cancelled transaction")
                                && !msg.contains("the transaction was aborted due to a prior error")
                        })
                        .or_else(|| errors.values().next())
                {
                    return Err(anyhow::anyhow!(root_err.clone()));
                }
                db.query(
                    "UPSERT $id CONTENT { description: $description, applied_at: time::now() } RETURN NONE",
                )
                .bind(("id", rid_str("_migrations", version)))
                .bind(("description", description.to_string()))
                .await?
                .check()?;
                Ok(())
            }
            .await;

            match apply_res {
                Ok(()) => {
                    tracing::info!("Applied SurrealDB migration {} ({})", version, description);
                    break;
                }
                Err(err) if attempt < delays_ms.len() && is_retryable_error(&err) => {
                    let jitter = rand::rng().random_range(25..=300);
                    let delay = Duration::from_millis(delays_ms[attempt] + jitter);
                    tracing::warn!(
                        "Migration {} encountered retryable conflict ({}); retrying in {:?}...",
                        version,
                        err,
                        delay
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    Ok(())
}

/// Ensures the SurrealDB 4 vector index (`HNSW` or `DISKANN`) exists on
/// `source_chunks.embedding` when embeddings are enabled in `config`.
pub async fn ensure_vector_index(db: &Db, config: &AppConfig) -> anyhow::Result<()> {
    if !config.is_embeddings_enabled() {
        return Ok(());
    }
    ensure_vector_index_with_params(db, config.embedding_index_type, config.embedding_dimensions)
        .await
}

/// Provisions the SurrealDB 4 vector indexes (`vec_source_chunks_embedding` and
/// `vec_kg_entities_embedding`) with explicit index type and dimensionality.
/// Idempotent and retry-safe across concurrent cold starts.
pub async fn ensure_vector_index_with_params(
    db: &Db,
    index_type: EmbeddingIndexType,
    dimensions: usize,
) -> anyhow::Result<()> {
    let dim = dimensions.clamp(1, 65_536);
    let kind = index_type.as_surql_str();
    let sql = format!(
        "DEFINE INDEX IF NOT EXISTS vec_source_chunks_embedding ON TABLE source_chunks FIELDS embedding {kind} DIMENSION {dim} DIST COSINE TYPE F32;\nDEFINE INDEX IF NOT EXISTS vec_kg_entities_embedding ON TABLE kg_entities FIELDS embedding {kind} DIMENSION {dim} DIST COSINE TYPE F32;"
    );

    let delays_ms = [100u64, 250, 500, 1_000, 1_500];
    let mut attempt = 0usize;
    loop {
        match db.query(&sql).await.and_then(|r| r.check()) {
            Ok(_) => {
                tracing::info!(
                    "SurrealDB 4 vector indexes verified (source_chunks & kg_entities: {} dim={} COSINE F32)",
                    kind,
                    dim
                );
                return Ok(());
            }
            Err(err) => {
                let anyhow_err = anyhow::anyhow!(err);
                if attempt < delays_ms.len() && is_retryable_error(&anyhow_err) {
                    let jitter = rand::rng().random_range(25..=200);
                    let delay = Duration::from_millis(delays_ms[attempt] + jitter);
                    tracing::warn!(
                        "Vector index provisioning encountered retryable conflict ({}); retrying in {:?}...",
                        anyhow_err,
                        delay
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                    continue;
                }
                return Err(anyhow_err);
            }
        }
    }
}

async fn is_migration_applied(db: &Db, version: &str) -> bool {
    let res = db
        .query("SELECT * FROM ONLY $id")
        .bind(("id", rid_str("_migrations", version)))
        .await;
    match res {
        Ok(mut resp) => resp
            .take::<Option<MigrationRecord>>(0)
            .ok()
            .flatten()
            .is_some(),
        Err(_) => false,
    }
}

/// Checks SurrealDB connectivity and query execution.
pub async fn health_check(db: &Db) -> bool {
    match db.query("RETURN 1").await {
        Ok(res) => res.check().is_ok(),
        Err(_) => false,
    }
}

/// Builds a `RecordId` with a UUID string key.
pub fn rid(table: &'static str, id: Uuid) -> RecordId {
    RecordId::new(table, id.to_string())
}

/// Builds a `RecordId` with a string key.
pub fn rid_str(table: &'static str, id: impl Into<String>) -> RecordId {
    RecordId::new(table, id.into())
}

/// Extracts the key of a `RecordId` as a plain `String` without table prefix.
pub fn record_id_to_string(id: &RecordId) -> String {
    match &id.key {
        RecordIdKey::String(s) => s.clone(),
        RecordIdKey::Uuid(u) => u.to_string(),
        RecordIdKey::Number(n) => n.to_string(),
        other => other.to_sql(),
    }
}

/// Extracts a `Uuid` from a `RecordId` key.
pub fn record_id_to_uuid(id: &RecordId) -> anyhow::Result<Uuid> {
    match &id.key {
        RecordIdKey::Uuid(u) => Ok(Uuid::from_bytes(*u.as_bytes())),
        RecordIdKey::String(s) => Uuid::parse_str(s)
            .map_err(|e| anyhow::anyhow!("Invalid UUID in record id {}: {e}", id.to_sql())),
        other => anyhow::bail!(
            "Expected UUID key in record id {}, got {}",
            id.to_sql(),
            other.to_sql()
        ),
    }
}

/// Extracts an `i64` from a numeric `RecordId` key.
pub fn record_id_to_i64(id: &RecordId) -> anyhow::Result<i64> {
    match &id.key {
        RecordIdKey::Number(n) => Ok(*n),
        RecordIdKey::String(s) => s
            .parse::<i64>()
            .map_err(|e| anyhow::anyhow!("Invalid integer in record id {}: {e}", id.to_sql())),
        other => anyhow::bail!(
            "Expected integer key in record id {}, got {}",
            id.to_sql(),
            other.to_sql()
        ),
    }
}

/// Builds a composite named-array `RecordId` for `messages`:
/// `messages:[conversations:<conversation_id>, <seq>]`.
pub fn rid_message(conversation_id: &str, seq: i64) -> RecordId {
    RecordId::new(
        "messages",
        Array::from(vec![
            Value::RecordId(rid_str("conversations", conversation_id)),
            Value::Number(Number::Int(seq)),
        ]),
    )
}

/// Builds a composite named-array `RecordId` for `rate_limits`:
/// `rate_limits:[<bucket>, <key>, <window>]`.
pub fn rid_rate_limit(bucket: &str, key: &str, window: i64) -> RecordId {
    RecordId::new(
        "rate_limits",
        Array::from(vec![
            Value::String(bucket.to_string()),
            Value::String(key.to_string()),
            Value::Number(Number::Int(window)),
        ]),
    )
}

/// Extracts the `seq` (`i64`) component from a composite `messages:[conv, seq]` RecordId
/// (or falls back to numeric key).
pub fn extract_message_seq(id: &RecordId) -> anyhow::Result<i64> {
    match &id.key {
        RecordIdKey::Array(arr) => match arr.get(1) {
            Some(Value::Number(Number::Int(n))) => Ok(*n),
            Some(Value::Number(Number::I32(n))) => Ok(*n as i64),
            Some(Value::Number(Number::U32(n))) => Ok(*n as i64),
            Some(Value::Number(Number::U64(n))) => i64::try_from(*n)
                .map_err(|_| anyhow::anyhow!("seq overflow in message id {}", id.to_sql())),
            Some(other) => anyhow::bail!(
                "Expected integer seq in message id {}, got {}",
                id.to_sql(),
                other.to_sql()
            ),
            None => anyhow::bail!("Missing seq element in message id {}", id.to_sql()),
        },
        _ => record_id_to_i64(id),
    }
}

/// Converts a `serde_json::Value` into a native `surrealdb::types::Value` for
/// storing structured documents inside `FLEXIBLE` SurrealDB fields.
pub fn json_to_surreal_value(v: serde_json::Value) -> Value {
    match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Number(Number::Int(i))
            } else if let Some(u) = n.as_u64() {
                Value::Number(Number::U64(u))
            } else if let Some(f) = n.as_f64() {
                Value::Number(Number::Float(f))
            } else {
                Value::String(n.to_string())
            }
        }
        serde_json::Value::String(s) => Value::String(s),
        serde_json::Value::Array(arr) => {
            Value::Array(Array::from(arr.into_iter().map(json_to_surreal_value).collect::<Vec<_>>()))
        }
        serde_json::Value::Object(map) => {
            let mut obj = Object::default();
            for (k, val) in map {
                obj.insert(k, json_to_surreal_value(val));
            }
            Value::Object(obj)
        }
    }
}

/// Converts a native `surrealdb::types::Value` back into a JSON string for HTTP DTOs.
pub fn surreal_value_to_json_string(v: Value) -> Option<String> {
    match v {
        Value::None | Value::Null => None,
        other => serde_json::to_string(&other.into_json_value()).ok(),
    }
}

/// Reads the count from a `SELECT count() FROM ... GROUP ALL` statement result,
/// safely returning `0` when no rows matched (empty array).
pub fn take_count(res: &mut IndexedResults, idx: usize) -> Result<i64, surrealdb::Error> {
    let row: Option<CountRow> = res.take(idx)?;
    Ok(row.map(|r| r.count).unwrap_or(0))
}

/// Returns `true` when a `surrealdb::Error` represents a unique-index or duplicate-record conflict.
pub fn is_unique_violation(err: &surrealdb::Error) -> bool {
    if err.is_already_exists() {
        return true;
    }
    let msg = err.message().to_ascii_lowercase();
    msg.contains("already contains") || msg.contains("already exists")
}
