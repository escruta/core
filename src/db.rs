use crate::config::{AppConfig, EmbeddingIndexType};
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use rand::RngExt;
use std::future::IntoFuture;
use std::sync::Arc;
use std::time::Duration;
use surrealdb::engine::any::{self, Any};
use surrealdb::method::IntoVariables;
use surrealdb::opt::auth::Root;
use surrealdb::opt::Config;
use surrealdb::types::{
    Array, AuthError, NotAllowedError, Number, Object, RecordId, RecordIdKey, SurrealValue, ToSql,
    Value, Variables,
};
use surrealdb::{IndexedResults, Surreal};
use uuid::Uuid;

#[derive(Clone)]
pub struct Db {
    inner: Arc<DbInner>,
}

struct DbInner {
    client: RwLock<Arc<Surreal<Any>>>,
    reconnect: Option<DbTarget>,
}

#[derive(Clone)]
struct DbTarget {
    endpoint: String,
    is_local_mem: bool,
    namespace: String,
    database: String,
    token: String,
    user: String,
    password: String,
}

impl Db {
    fn new(client: Surreal<Any>, reconnect: Option<DbTarget>) -> Self {
        Self {
            inner: Arc::new(DbInner {
                client: RwLock::new(Arc::new(client)),
                reconnect,
            }),
        }
    }

    pub fn query(&self, query: impl AsRef<str>) -> DbQuery {
        DbQuery {
            db: self.clone(),
            sql: query.as_ref().to_string(),
            variables: Ok(Variables::new()),
        }
    }

    fn client(&self) -> Arc<Surreal<Any>> {
        self.inner.client.read().clone()
    }

    fn can_reconnect(&self) -> bool {
        self.inner.reconnect.is_some()
    }

    async fn reconnect(&self) -> anyhow::Result<()> {
        let Some(target) = self.inner.reconnect.as_ref() else {
            anyhow::bail!("SurrealDB target is not reconnectable");
        };
        let client = connect_target(target).await?;
        *self.inner.client.write() = Arc::new(client);
        Ok(())
    }
}

pub struct DbQuery {
    db: Db,
    sql: String,
    variables: Result<Variables, surrealdb::Error>,
}

impl DbQuery {
    pub fn bind(mut self, vars: impl IntoVariables) -> Self {
        self.variables = match (self.variables, vars.into_variables()) {
            (Ok(mut a), Ok(b)) => {
                a.extend(b);
                Ok(a)
            }
            (Ok(_), Err(e)) => Err(e),
            (Err(e), Ok(_)) => Err(e),
            (Err(e), Err(_)) => Err(e),
        };
        self
    }

    async fn execute(self) -> surrealdb::Result<IndexedResults> {
        let variables = self.variables?;
        let mut retried_after_reconnect = false;

        loop {
            let client = self.db.client();
            let result = client
                .query(self.sql.clone())
                .bind(variables.clone())
                .await
                .and_then(|res| res.check());

            match result {
                Ok(results) => return Ok(results),
                Err(err)
                    if !retried_after_reconnect
                        && self.db.can_reconnect()
                        && is_auth_error(&err) =>
                {
                    retried_after_reconnect = true;
                    tracing::warn!(
                        "SurrealDB authentication error ({}); reconnecting and retrying query",
                        err.message()
                    );
                    if let Err(reconnect_err) = self.db.reconnect().await {
                        tracing::error!("SurrealDB reconnection failed: {reconnect_err:#}");
                        return Err(surrealdb::Error::internal(format!(
                            "SurrealDB reconnection failed: {reconnect_err:#}"
                        )));
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }
}

impl IntoFuture for DbQuery {
    type Output = surrealdb::Result<IndexedResults>;
    type IntoFuture = futures::future::BoxFuture<'static, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(worker::send::SendFuture::new(self.execute()))
    }
}

fn is_auth_error(err: &surrealdb::Error) -> bool {
    let mut current = Some(err);
    while let Some(error) = current {
        if let Some(NotAllowedError::Auth(auth)) = error.not_allowed_details()
            && matches!(
                auth,
                AuthError::TokenExpired
                    | AuthError::SessionExpired
                    | AuthError::InvalidAuth
                    | AuthError::UnexpectedAuth
            )
        {
            return true;
        }
        let message = error.message().to_ascii_lowercase();
        if message.contains("token has expired")
            || message.contains("token expired")
            || message.contains("session not found")
            || message.contains("session_not_found")
            || message.contains("not authenticated")
            || message.contains("anonymous")
            || message.contains("401 unauthorized")
            || (message.contains("401") && message.contains("authentication"))
        {
            return true;
        }
        current = error.cause();
    }
    false
}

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
    (
        "0003_ws_tickets",
        "Opaque single-use WebSocket tickets stored in SurrealDB",
        include_str!("../migrations/0003_ws_tickets.surql"),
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

pub async fn connect(config: &AppConfig) -> anyhow::Result<Db> {
    let mut endpoint = config.surreal_endpoint()?;
    if let Some(rest) = endpoint.strip_prefix("wss://") {
        endpoint = format!("https://{rest}");
    } else if let Some(rest) = endpoint.strip_prefix("ws://") {
        endpoint = format!("http://{rest}");
    }
    let is_local_mem = endpoint == "memory"
        || endpoint.starts_with("memory?")
        || endpoint.starts_with("mem://");

    let target = DbTarget {
        endpoint,
        is_local_mem,
        namespace: config.db_namespace.clone(),
        database: config.db_database.clone(),
        token: config.db_token.trim().to_string(),
        user: config.db_user.clone(),
        password: config.db_password.clone(),
    };

    let delays_ms = [150u64, 300, 600, 1_200, 2_000, 3_000];
    let mut attempt = 0usize;

    loop {
        match connect_once(&target).await {
            Ok(db) => {
                let reconnect = (!is_local_mem).then(|| target.clone());
                return Ok(Db::new(db, reconnect));
            }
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
                    worker::send::SendFuture::new(worker::Delay::from(delay)).await;
                    attempt += 1;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

async fn connect_target(target: &DbTarget) -> anyhow::Result<Surreal<Any>> {
    let delays_ms = [100u64, 250, 500, 1_000, 1_500];
    let mut attempt = 0usize;

    loop {
        match connect_once(target).await {
            Ok(db) => return Ok(db),
            Err(err) => {
                if attempt < delays_ms.len() && is_retryable_error(&err) {
                    let jitter = rand::rng().random_range(0..=150);
                    let delay = Duration::from_millis(delays_ms[attempt] + jitter);
                    tracing::warn!(
                        "SurrealDB reconnection attempt {} failed ({}); retrying in {:?}...",
                        attempt + 1,
                        err,
                        delay
                    );
                    worker::send::SendFuture::new(worker::Delay::from(delay)).await;
                    attempt += 1;
                    continue;
                }
                return Err(err);
            }
        }
    }
}

async fn connect_once(target: &DbTarget) -> anyhow::Result<Surreal<Any>> {
    let endpoint = &target.endpoint;
    if !target.is_local_mem {
        check_surreal_health(endpoint).await?;
    }

    let surreal_cfg = Config::new()
        .query_timeout(Duration::from_secs(30))
        .transaction_timeout(Duration::from_secs(30));

    let db = any::connect((endpoint.to_string(), surreal_cfg)).await?;

    if !target.is_local_mem {
        if !target.token.is_empty() {
            db.authenticate(&target.token).await?;
        } else if !target.user.trim().is_empty() {
            db.signin(Root {
                username: target.user.clone(),
                password: target.password.clone(),
            })
            .await?;
        }
    }

    db.use_ns(&target.namespace)
        .use_db(&target.database)
        .await?;

    Ok(db)
}

async fn check_surreal_health(endpoint: &str) -> anyhow::Result<()> {
    let health_url = format!("{}/health", endpoint.trim_end_matches('/'));
    let client = reqwest::Client::builder().build()?;
    let response = client
        .get(&health_url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|err| {
            anyhow::Error::new(err).context(format!(
                "SurrealDB health check failed for {health_url}"
            ))
        })?;
    let status = response.status();
    if !status.is_success() {
        anyhow::bail!("SurrealDB health check returned HTTP {status} for {health_url}");
    }
    Ok(())
}

fn is_retryable_error(err: &anyhow::Error) -> bool {
    let msg = format!("{err:#}").to_ascii_lowercase();
    msg.contains("503")
        || msg.contains("507")
        || msg.contains("temporarily")
        || msg.contains("busy")
        || msg.contains("connection refused")
        || msg.contains("network connection lost")
        || msg.contains("timed out")
        || msg.contains("reset")
        || msg.contains("conflict")
        || msg.contains("can be retried")
        || msg.contains("failed transaction")
}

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
                    worker::send::SendFuture::new(worker::Delay::from(delay)).await;
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    Ok(())
}

pub async fn ensure_vector_index(db: &Db, config: &AppConfig) -> anyhow::Result<()> {
    if !config.is_embeddings_enabled() {
        return Ok(());
    }
    ensure_vector_index_with_params(db, EmbeddingIndexType::Hnsw, config.embedding_dimensions).await
}

pub async fn ensure_vector_index_with_params(
    db: &Db,
    index_type: EmbeddingIndexType,
    dimensions: usize,
) -> anyhow::Result<()> {
    let dim = dimensions.clamp(1, 65_536);
    let kind = index_type.as_surql_str();

    for (table, index_name) in [
        ("source_chunks", "vec_source_chunks_embedding"),
        ("kg_entities", "vec_kg_entities_embedding"),
    ] {
        ensure_table_vector_index(db, table, index_name, index_type, dim).await?;
    }

    tracing::info!(
        "SurrealDB 4 vector indexes verified (source_chunks & kg_entities: {} dim={} COSINE F32)",
        kind,
        dim
    );
    Ok(())
}

async fn ensure_table_vector_index(
    db: &Db,
    table: &str,
    index_name: &str,
    index_type: EmbeddingIndexType,
    dim: usize,
) -> anyhow::Result<()> {
    let kind = index_type.as_surql_str();
    let info_sql = format!("INFO FOR TABLE {table};");

    let mut info_res = query_with_retry(db, &info_sql, None, &format!("Vector index inspection on {table}")).await?;
    let info_val: Option<Value> = info_res.take(0)?;
    let existing_def = info_val.map(Value::into_json_value).and_then(|json| {
        json.get("indexes")
            .and_then(|idxs| idxs.get(index_name))
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
    });

    if let Some(ref def) = existing_def {
        if vector_index_matches_params(def, index_type, dim) {
            return Ok(());
        }
        tracing::warn!(
            "Vector index {} on {} does not match configured {} dim={} (existing: {}); clearing incompatible embeddings and rebuilding index",
            index_name,
            table,
            kind,
            dim,
            def
        );
    }

    let rebuild_sql = if existing_def.is_some() {
        format!(
            "REMOVE INDEX IF EXISTS {index_name} ON TABLE {table};\n\
             UPDATE {table} SET embedding = NONE, embedding_model = NONE WHERE embedding IS NOT NONE AND array::len(embedding) != $dim RETURN NONE;\n\
             DEFINE INDEX IF NOT EXISTS {index_name} ON TABLE {table} FIELDS embedding {kind} DIMENSION {dim} DIST COSINE TYPE F32;"
        )
    } else {
        format!(
            "UPDATE {table} SET embedding = NONE, embedding_model = NONE WHERE embedding IS NOT NONE AND array::len(embedding) != $dim RETURN NONE;\n\
             DEFINE INDEX IF NOT EXISTS {index_name} ON TABLE {table} FIELDS embedding {kind} DIMENSION {dim} DIST COSINE TYPE F32;"
        )
    };

    query_with_retry(
        db,
        &rebuild_sql,
        Some(dim as i64),
        &format!("Vector index provisioning on {table}"),
    )
    .await?;

    Ok(())
}

async fn query_with_retry(
    db: &Db,
    sql: &str,
    dim_bind: Option<i64>,
    label: &str,
) -> anyhow::Result<IndexedResults> {
    let delays_ms = [100u64, 250, 500, 1_000, 1_500];
    let mut attempt = 0usize;
    loop {
        let mut q = db.query(sql);
        if let Some(dim) = dim_bind {
            q = q.bind(("dim", dim));
        }
        match q.await.and_then(|r| r.check()) {
            Ok(res) => return Ok(res),
            Err(err) => {
                let anyhow_err = anyhow::anyhow!(err);
                if attempt < delays_ms.len() && is_retryable_error(&anyhow_err) {
                    let jitter = rand::rng().random_range(25..=200);
                    let delay = Duration::from_millis(delays_ms[attempt] + jitter);
                    tracing::warn!(
                        "{} encountered retryable conflict ({}); retrying in {:?}...",
                        label,
                        anyhow_err,
                        delay
                    );
                    worker::send::SendFuture::new(worker::Delay::from(delay)).await;
                    attempt += 1;
                    continue;
                }
                return Err(anyhow_err);
            }
        }
    }
}

fn vector_index_matches_params(
    definition: &str,
    index_type: EmbeddingIndexType,
    dim: usize,
) -> bool {
    let upper = definition.to_ascii_uppercase();
    let tokens: Vec<&str> = upper.split_whitespace().collect();
    let kind = index_type.as_surql_str();
    let dim_str = dim.to_string();

    tokens.contains(&kind)
        && tokens
            .windows(2)
            .any(|w| w[0] == "DIMENSION" && w[1] == dim_str)
        && tokens.windows(2).any(|w| w[0] == "DIST" && w[1] == "COSINE")
        && tokens.windows(2).any(|w| w[0] == "TYPE" && w[1] == "F32")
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

pub async fn health_check(db: &Db) -> bool {
    match db.query("RETURN 1").await {
        Ok(res) => res.check().is_ok(),
        Err(_) => false,
    }
}

pub fn rid(table: &'static str, id: Uuid) -> RecordId {
    RecordId::new(table, id.to_string())
}

pub fn rid_str(table: &'static str, id: impl Into<String>) -> RecordId {
    RecordId::new(table, id.into())
}

pub fn record_id_to_string(id: &RecordId) -> String {
    match &id.key {
        RecordIdKey::String(s) => s.clone(),
        RecordIdKey::Uuid(u) => u.to_string(),
        RecordIdKey::Number(n) => n.to_string(),
        other => other.to_sql(),
    }
}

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

pub fn rid_message(conversation_id: &str, seq: i64) -> RecordId {
    RecordId::new(
        "messages",
        Array::from(vec![
            Value::RecordId(rid_str("conversations", conversation_id)),
            Value::Number(Number::Int(seq)),
        ]),
    )
}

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

pub fn surreal_value_to_json_string(v: Value) -> Option<String> {
    match v {
        Value::None | Value::Null => None,
        other => serde_json::to_string(&other.into_json_value()).ok(),
    }
}

pub fn take_count(res: &mut IndexedResults, idx: usize) -> Result<i64, surrealdb::Error> {
    let row: Option<CountRow> = res.take(idx)?;
    Ok(row.map(|r| r.count).unwrap_or(0))
}

pub fn is_unique_violation(err: &surrealdb::Error) -> bool {
    if err.is_already_exists() {
        return true;
    }
    let msg = err.message().to_ascii_lowercase();
    msg.contains("already contains") || msg.contains("already exists")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_surrealdb_vector_index_definition() {
        let hnsw_1536 = "DEFINE INDEX vec_source_chunks_embedding ON source_chunks FIELDS embedding HNSW DIMENSION 1536 DIST COSINE TYPE F32 EFC 150 M 12 M0 24 LM 0.40242960438184466f";
        assert!(vector_index_matches_params(
            hnsw_1536,
            EmbeddingIndexType::Hnsw,
            1536
        ));
        assert!(!vector_index_matches_params(
            hnsw_1536,
            EmbeddingIndexType::Hnsw,
            768
        ));
        assert!(!vector_index_matches_params(
            hnsw_1536,
            EmbeddingIndexType::Hnsw,
            153
        ));
        assert!(!vector_index_matches_params(
            hnsw_1536,
            EmbeddingIndexType::DiskAnn,
            1536
        ));
    }
}
