use crate::config::AppConfig;
use crate::db::{rid_str, Db};
use crate::error::{AppError, AppResult};
use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use uuid::Uuid;

const CLEANUP_INTERVAL_SECS: i64 = 3600;

#[derive(Clone)]
pub struct RateLimitService {
    db: Db,
    enabled: bool,
    auth_requests_per_window: i64,
    chat_requests_per_window: i64,
    window_seconds: i64,
    last_cleanup_epoch: Arc<AtomicI64>,
}

impl RateLimitService {
    pub fn new(db: Db, config: &AppConfig) -> Self {
        Self {
            db,
            enabled: config.rate_limit_enabled,
            auth_requests_per_window: config.rate_limit_auth,
            chat_requests_per_window: config.rate_limit_chat,
            window_seconds: config.rate_limit_window_seconds.max(1) as i64,
            last_cleanup_epoch: Arc::new(AtomicI64::new(0)),
        }
    }

    pub async fn check_auth_request(&self, email: &str, client_ip: &str) -> AppResult<()> {
        let key = format!("{email}:{client_ip}");
        self.check("auth", &key, self.auth_requests_per_window).await
    }

    pub async fn check_chat_request(&self, user_id: Option<Uuid>, client_ip: &str) -> AppResult<()> {
        let key = user_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| client_ip.to_string());
        self.check("chat", &key, self.chat_requests_per_window).await
    }

    async fn check(&self, bucket: &str, key: &str, limit: i64) -> AppResult<()> {
        if !self.enabled {
            return Ok(());
        }

        let now_secs = Utc::now().timestamp();
        let window_id = now_secs / self.window_seconds;
        let window_end_secs = (window_id + 1) * self.window_seconds;
        let expires_at =
            DateTime::from_timestamp(window_end_secs, 0).unwrap_or_else(Utc::now);

        let record_key = format!("{bucket}:{key}:{window_id}");
        let res = self
            .db
            .query(
                r#"
                UPSERT ONLY $id
                SET count = (count ?? 0) + 1,
                    expires_at = $expires_at
                RETURN VALUE count
                "#,
            )
            .bind(("id", rid_str("rate_limits", &record_key)))
            .bind(("expires_at", expires_at))
            .await;

        self.maybe_prune_expired(now_secs);

        match res.and_then(|r| r.check()) {
            Ok(mut checked) => {
                let count: i64 = checked.take::<Option<i64>>(0).ok().flatten().unwrap_or(1);
                if count > limit {
                    return Err(AppError::RateLimitExceeded(
                        "Too many requests. Please wait a moment and try again.".to_string(),
                    ));
                }
            }
            Err(e) => {
                // Never let a transient database error take down authentication or chat.
                tracing::warn!("Rate limit check failed for bucket {}: {}", bucket, e);
            }
        }
        Ok(())
    }

    /// Opportunistically prunes expired rate-limit buckets on active traffic at most once
    /// per hour so idle SurrealDB Earth instances can scale to zero without background timers.
    fn maybe_prune_expired(&self, now_secs: i64) {
        let prev = self.last_cleanup_epoch.load(Ordering::Relaxed);
        if now_secs - prev < CLEANUP_INTERVAL_SECS {
            return;
        }
        if self
            .last_cleanup_epoch
            .compare_exchange(prev, now_secs, Ordering::SeqCst, Ordering::Relaxed)
            .is_ok()
        {
            let db = self.db.clone();
            tokio::spawn(async move {
                let _ = db
                    .query("DELETE FROM rate_limits WHERE expires_at < time::now() RETURN NONE")
                    .await;
            });
        }
    }
}
