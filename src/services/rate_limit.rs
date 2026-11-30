use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use uuid::Uuid;

#[derive(Clone)]
pub struct RateLimitService {
    redis: ConnectionManager,
    enabled: bool,
    auth_requests_per_window: i64,
    chat_requests_per_window: i64,
    window_seconds: i64,
}

impl RateLimitService {
    pub fn new(redis: ConnectionManager, config: &AppConfig) -> Self {
        Self {
            redis,
            enabled: config.rate_limit_enabled,
            auth_requests_per_window: config.rate_limit_auth,
            chat_requests_per_window: config.rate_limit_chat,
            window_seconds: config.rate_limit_window_seconds as i64,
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

        let redis_key = format!("rate:{bucket}:{key}");
        let mut conn = self.redis.clone();

        let count: Result<i64, redis::RedisError> = conn.incr(&redis_key, 1).await;
        match count {
            Ok(c) => {
                if c == 1 {
                    let _: Result<bool, _> = conn.expire(&redis_key, self.window_seconds).await;
                }
                if c > limit {
                    return Err(AppError::RateLimitExceeded(
                        "Too many requests. Please wait a moment and try again.".to_string(),
                    ));
                }
            }
            Err(e) => {
                // Never let a Redis outage take down authentication or chat.
                tracing::warn!("Rate limit check failed for bucket {}: {}", bucket, e);
            }
        }
        Ok(())
    }
}
