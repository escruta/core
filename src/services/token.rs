use crate::config::AppConfig;
use crate::models::AccessTokenRecord;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration as ChronoDuration, Utc};
use moka::future::Cache;
use rand::RngCore;
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

const MAX_USER_AGENT_LENGTH: usize = 500;
const TOKEN_KEY_PREFIX: &str = "escruta:access_tokens:";
const USER_INDEX_PREFIX: &str = "escruta:access_tokens:user:";
const SESSION_INDEX_PREFIX: &str = "escruta:access_tokens:session:";

#[derive(Clone)]
pub struct TokenService {
    redis: ConnectionManager,
    session_expiration_seconds: u64,
    validation_cache: Cache<String, AccessTokenRecord>,
}

impl TokenService {
    pub fn new(redis: ConnectionManager, config: &AppConfig) -> Self {
        let validation_cache = Cache::builder()
            .max_capacity(20_000)
            .time_to_live(Duration::from_secs(3))
            .build();

        Self {
            redis,
            session_expiration_seconds: config.session_expiration_seconds,
            validation_cache,
        }
    }

    pub async fn create_token(
        &self,
        user_id: Uuid,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> anyhow::Result<AccessTokenRecord> {
        let mut random_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut random_bytes);
        let raw_token = URL_SAFE_NO_PAD.encode(random_bytes);
        let hashed_token = hash_sha256_hex(&raw_token);

        let now = Utc::now();
        let expires_at = now + ChronoDuration::seconds(self.session_expiration_seconds as i64);
        let session_id = Uuid::new_v4().to_string();

        let sanitized_ua = user_agent
            .map(|ua| ua.trim().to_string())
            .filter(|ua| !ua.is_empty())
            .map(|ua| ua.chars().take(MAX_USER_AGENT_LENGTH).collect::<String>());

        let stored_record = AccessTokenRecord {
            token: hashed_token.clone(),
            user_id,
            session_id: session_id.clone(),
            created_at: now,
            expires_at,
            user_agent: sanitized_ua,
            ip_address,
        };

        let json = serde_json::to_string(&stored_record)?;
        let ttl = self.session_expiration_seconds;

        let mut conn = self.redis.clone();
        let token_key = format!("{TOKEN_KEY_PREFIX}{hashed_token}");
        let user_key = format!("{USER_INDEX_PREFIX}{user_id}");
        let session_key = format!("{SESSION_INDEX_PREFIX}{session_id}");

        let _: () = conn.set_ex(&token_key, json, ttl).await?;
        let _: () = conn.set_ex(&session_key, &hashed_token, ttl).await?;
        let _: () = conn.sadd(&user_key, &hashed_token).await?;
        let _: () = conn.expire(&user_key, ttl as i64 + 60).await?;

        let mut returned = stored_record;
        returned.token = raw_token;
        Ok(returned)
    }

    pub async fn validate_token(&self, raw_token: &str) -> Option<AccessTokenRecord> {
        let hashed_token = hash_sha256_hex(raw_token);
        let now = Utc::now();

        if let Some(cached) = self.validation_cache.get(&hashed_token).await {
            return (cached.expires_at > now).then_some(cached);
        }

        let mut conn = self.redis.clone();
        let token_key = format!("{TOKEN_KEY_PREFIX}{hashed_token}");
        let json: Option<String> = conn.get(&token_key).await.ok()?;
        let json = json?;
        let record: AccessTokenRecord = serde_json::from_str(&json).ok()?;

        if record.expires_at <= now {
            return None;
        }

        self.validation_cache
            .insert(hashed_token, record.clone())
            .await;
        Some(record)
    }

    pub async fn list_sessions(&self, user_id: Uuid) -> Vec<AccessTokenRecord> {
        let mut conn = self.redis.clone();
        let user_key = format!("{USER_INDEX_PREFIX}{user_id}");
        let hashes: Vec<String> = conn.smembers(&user_key).await.unwrap_or_default();
        if hashes.is_empty() {
            return Vec::new();
        }

        let keys: Vec<String> = hashes
            .iter()
            .map(|h| format!("{TOKEN_KEY_PREFIX}{h}"))
            .collect();
        let values: Vec<Option<String>> = conn.mget(&keys).await.unwrap_or_default();

        let now = Utc::now();
        let mut active = Vec::new();
        let mut stale_hashes = Vec::new();

        for (hash, val_opt) in hashes.into_iter().zip(values) {
            match val_opt
                .and_then(|s| serde_json::from_str::<AccessTokenRecord>(&s).ok())
                .filter(|r| r.expires_at > now && r.user_id == user_id)
            {
                Some(rec) => active.push(rec),
                None => stale_hashes.push(hash),
            }
        }

        if !stale_hashes.is_empty() {
            let _: Result<(), _> = conn.srem(&user_key, stale_hashes).await;
        }

        active
    }

    pub async fn revoke_session(&self, user_id: Uuid, session_id: &str) -> bool {
        let mut conn = self.redis.clone();
        let session_key = format!("{SESSION_INDEX_PREFIX}{session_id}");
        let hashed_opt: Option<String> = conn.get(&session_key).await.ok().flatten();
        let Some(hashed_token) = hashed_opt else {
            return false;
        };

        let token_key = format!("{TOKEN_KEY_PREFIX}{hashed_token}");
        let json: Option<String> = conn.get(&token_key).await.ok().flatten();
        let Some(record) = json.and_then(|s| serde_json::from_str::<AccessTokenRecord>(&s).ok())
        else {
            let _: Result<(), _> = conn.del(&session_key).await;
            return false;
        };

        if record.user_id != user_id {
            return false;
        }

        let user_key = format!("{USER_INDEX_PREFIX}{user_id}");
        let _: Result<(), _> = conn.del(&[&token_key, &session_key]).await;
        let _: Result<(), _> = conn.srem(&user_key, &hashed_token).await;
        self.validation_cache.invalidate(&hashed_token).await;
        true
    }

    pub async fn invalidate_token(&self, raw_token: &str) {
        let hashed_token = hash_sha256_hex(raw_token);
        let mut conn = self.redis.clone();
        let token_key = format!("{TOKEN_KEY_PREFIX}{hashed_token}");

        if let Ok(Some(json)) = conn.get::<_, Option<String>>(&token_key).await
            && let Ok(record) = serde_json::from_str::<AccessTokenRecord>(&json) {
                let user_key = format!("{USER_INDEX_PREFIX}{}", record.user_id);
                let session_key = format!("{SESSION_INDEX_PREFIX}{}", record.session_id);
                let _: Result<(), _> = conn.del(&session_key).await;
                let _: Result<(), _> = conn.srem(&user_key, &hashed_token).await;
            }

        let _: Result<(), _> = conn.del(&token_key).await;
        self.validation_cache.invalidate(&hashed_token).await;
    }

    pub async fn delete_all_for_user(&self, user_id: Uuid) {
        let mut conn = self.redis.clone();
        let user_key = format!("{USER_INDEX_PREFIX}{user_id}");
        let hashes: Vec<String> = conn.smembers(&user_key).await.unwrap_or_default();

        for hash in &hashes {
            let token_key = format!("{TOKEN_KEY_PREFIX}{hash}");
            if let Ok(Some(json)) = conn.get::<_, Option<String>>(&token_key).await
                && let Ok(record) = serde_json::from_str::<AccessTokenRecord>(&json) {
                    let session_key = format!("{SESSION_INDEX_PREFIX}{}", record.session_id);
                    let _: Result<(), _> = conn.del(&session_key).await;
                }
            let _: Result<(), _> = conn.del(&token_key).await;
            self.validation_cache.invalidate(hash).await;
        }
        let _: Result<(), _> = conn.del(&user_key).await;
    }
}

pub fn hash_sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}
