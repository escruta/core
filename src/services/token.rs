use crate::config::AppConfig;
use crate::db::{record_id_to_string, rid, rid_str, Db};
use crate::models::{AccessTokenRecord, DbAccessToken};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration as ChronoDuration, Utc};
use moka::future::Cache;
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::time::Duration;
use uuid::Uuid;

const MAX_USER_AGENT_LENGTH: usize = 500;

#[derive(Clone)]
pub struct TokenService {
    db: Db,
    session_expiration_seconds: u64,
    validation_cache: Cache<String, AccessTokenRecord>,
}

impl TokenService {
    pub fn new(db: Db, config: &AppConfig) -> Self {
        let validation_cache = Cache::builder()
            .max_capacity(20_000)
            .time_to_live(Duration::from_secs(3))
            .build();

        Self {
            db,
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

        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    user: $user,
                    session_id: $session_id,
                    created_at: $created_at,
                    expires_at: $expires_at,
                    user_agent: $user_agent,
                    ip_address: $ip_address
                } RETURN NONE
                "#,
            )
            .bind(("id", rid_str("access_tokens", &hashed_token)))
            .bind(("user", rid("users", user_id)))
            .bind(("session_id", session_id.clone()))
            .bind(("created_at", now))
            .bind(("expires_at", expires_at))
            .bind(("user_agent", sanitized_ua.clone()))
            .bind(("ip_address", ip_address.clone()))
            .await?
            .check()?;

        Ok(AccessTokenRecord {
            token: raw_token,
            user_id,
            session_id,
            created_at: now,
            expires_at,
            user_agent: sanitized_ua,
            ip_address,
        })
    }

    pub async fn validate_token(&self, raw_token: &str) -> Option<AccessTokenRecord> {
        let hashed_token = hash_sha256_hex(raw_token);
        let now = Utc::now();

        if let Some(cached) = self.validation_cache.get(&hashed_token).await {
            return (cached.expires_at > now).then_some(cached);
        }

        let token_rid = rid_str("access_tokens", &hashed_token);
        let mut res = self
            .db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", token_rid.clone()))
            .await
            .ok()?
            .check()
            .ok()?;

        let db_row: Option<DbAccessToken> = res.take(0).ok()?;
        let record = AccessTokenRecord::try_from(db_row?).ok()?;

        if record.expires_at <= now {
            let db = self.db.clone();
            tokio::spawn(async move {
                let _ = db
                    .query("DELETE $id RETURN NONE")
                    .bind(("id", token_rid))
                    .await;
            });
            return None;
        }

        self.validation_cache
            .insert(hashed_token, record.clone())
            .await;
        Some(record)
    }

    pub async fn list_sessions(&self, user_id: Uuid) -> Vec<AccessTokenRecord> {
        let now = Utc::now();
        let Ok(res) = self
            .db
            .query("SELECT * FROM access_tokens WHERE user = $user ORDER BY created_at DESC")
            .bind(("user", rid("users", user_id)))
            .await
        else {
            return Vec::new();
        };
        let Ok(mut res) = res.check() else {
            return Vec::new();
        };
        let rows: Vec<DbAccessToken> = res.take(0).unwrap_or_default();

        let mut active = Vec::new();
        let mut expired_ids = Vec::new();

        for row in rows {
            if row.expires_at <= now {
                expired_ids.push(row.id);
            } else if let Ok(rec) = AccessTokenRecord::try_from(row) {
                active.push(rec);
            }
        }

        if !expired_ids.is_empty() {
            let db = self.db.clone();
            tokio::spawn(async move {
                for id in expired_ids {
                    let _ = db.query("DELETE $id RETURN NONE").bind(("id", id)).await;
                }
            });
        }

        active
    }

    pub async fn revoke_session(&self, user_id: Uuid, session_id: &str) -> bool {
        let Ok(res) = self
            .db
            .query(
                "DELETE FROM access_tokens WHERE user = $user AND session_id = $session_id RETURN BEFORE",
            )
            .bind(("user", rid("users", user_id)))
            .bind(("session_id", session_id.to_string()))
            .await
        else {
            return false;
        };
        let Ok(mut res) = res.check() else {
            return false;
        };

        let deleted: Vec<DbAccessToken> = res.take(0).unwrap_or_default();
        if deleted.is_empty() {
            return false;
        }

        for row in deleted {
            let hash = record_id_to_string(&row.id);
            self.validation_cache.invalidate(&hash).await;
        }
        true
    }

    pub async fn invalidate_token(&self, raw_token: &str) {
        let hashed_token = hash_sha256_hex(raw_token);
        let _ = self
            .db
            .query("DELETE $id RETURN NONE")
            .bind(("id", rid_str("access_tokens", &hashed_token)))
            .await;
        self.validation_cache.invalidate(&hashed_token).await;
    }

    pub async fn delete_all_for_user(&self, user_id: Uuid) {
        if let Ok(res) = self
            .db
            .query("DELETE FROM access_tokens WHERE user = $user RETURN BEFORE")
            .bind(("user", rid("users", user_id)))
            .await
            && let Ok(mut res) = res.check()
        {
            let deleted: Vec<DbAccessToken> = res.take(0).unwrap_or_default();
            for row in deleted {
                let hash = record_id_to_string(&row.id);
                self.validation_cache.invalidate(&hash).await;
            }
        }
    }
}

pub fn hash_sha256_hex(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    hex::encode(hasher.finalize())
}
