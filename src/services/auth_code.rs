use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::models::{AccessTokenRecord, EmailAuthCodeRecord, EmailVerificationRecord, UserRow};
use crate::services::email::EmailSender;
use crate::services::rate_limit::RateLimitService;
use crate::services::token::{hash_sha256_hex, TokenService};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration as ChronoDuration, Utc};
use rand::{Rng, RngCore};
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use sqlx::MySqlPool;
use std::sync::Arc;
use uuid::Uuid;

const AUTH_CODE_KEY_PREFIX: &str = "escruta:email_auth_codes:";
const VERIFICATION_KEY_PREFIX: &str = "escruta:email_verifications:";
const ATTEMPTS_KEY_PREFIX: &str = "auth:attempts:";

pub struct VerificationOutcome {
    pub new_user: bool,
    pub user: Option<UserRow>,
    pub session: Option<AccessTokenRecord>,
    pub verification_token: Option<String>,
}

pub struct RegistrationOutcome {
    pub user: UserRow,
    pub session: AccessTokenRecord,
}

#[derive(Clone)]
pub struct AuthCodeService {
    pool: MySqlPool,
    redis: ConnectionManager,
    token_service: TokenService,
    email_sender: Arc<dyn EmailSender>,
    rate_limit: RateLimitService,
    code_length: usize,
    code_ttl_seconds: u64,
    max_attempts: i64,
    verification_token_ttl_seconds: u64,
}

impl AuthCodeService {
    pub fn new(
        pool: MySqlPool,
        redis: ConnectionManager,
        token_service: TokenService,
        email_sender: Arc<dyn EmailSender>,
        rate_limit: RateLimitService,
        config: &AppConfig,
    ) -> Self {
        Self {
            pool,
            redis,
            token_service,
            email_sender,
            rate_limit,
            code_length: config.auth_code_length,
            code_ttl_seconds: config.auth_code_ttl_seconds,
            max_attempts: config.auth_code_max_attempts,
            verification_token_ttl_seconds: config.auth_verification_token_ttl_seconds,
        }
    }

    pub async fn request_code(&self, raw_email: &str, client_ip: &str) -> AppResult<()> {
        let email = normalize_email(raw_email);
        self.rate_limit.check_auth_request(&email, client_ip).await?;

        let code = self.generate_code();
        let record = EmailAuthCodeRecord {
            email: email.clone(),
            code_hash: hash_sha256_hex(&code),
            expires_at: Utc::now() + ChronoDuration::seconds(self.code_ttl_seconds as i64),
            attempts: 0,
        };

        let json = serde_json::to_string(&record)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let key = format!("{AUTH_CODE_KEY_PREFIX}{email}");
        let mut conn = self.redis.clone();
        let _: () = conn
            .set_ex(&key, json, self.code_ttl_seconds)
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis error: {e}")))?;

        self.clear_attempts(&email).await;
        self.email_sender.send_verification_code(&email, &code).await;
        Ok(())
    }

    pub async fn verify_code(
        &self,
        raw_email: &str,
        code: &str,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> AppResult<VerificationOutcome> {
        let email = normalize_email(raw_email);
        let key = format!("{AUTH_CODE_KEY_PREFIX}{email}");
        let mut conn = self.redis.clone();

        let json: Option<String> = conn
            .get(&key)
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis error: {e}")))?;

        let Some(json) = json else {
            return Err(AppError::Unauthorized(Some(
                "Invalid or expired code".to_string(),
            )));
        };

        let mut auth_code: EmailAuthCodeRecord = serde_json::from_str(&json)
            .map_err(|_| AppError::Unauthorized(Some("Invalid or expired code".to_string())))?;

        if auth_code.expires_at < Utc::now() {
            let _: Result<(), _> = conn.del(&key).await;
            self.clear_attempts(&email).await;
            return Err(AppError::Unauthorized(Some(
                "Invalid or expired code".to_string(),
            )));
        }

        if hash_sha256_hex(code.trim()) != auth_code.code_hash {
            let attempts = self.increment_attempts(&email, auth_code.attempts).await;
            auth_code.attempts = attempts.min(i32::MAX as i64) as i32;
            if attempts >= self.max_attempts {
                let _: Result<(), _> = conn.del(&key).await;
                self.clear_attempts(&email).await;
            } else if let Ok(updated_json) = serde_json::to_string(&auth_code) {
                let remaining = (auth_code.expires_at - Utc::now()).num_seconds().max(1) as u64;
                let _: Result<(), _> = conn.set_ex(&key, updated_json, remaining).await;
            }
            return Err(AppError::Unauthorized(Some(
                "Invalid or expired code".to_string(),
            )));
        }

        let _: Result<(), _> = conn.del(&key).await;
        self.clear_attempts(&email).await;

        let existing_user: Option<UserRow> = sqlx::query_as(
            "SELECT id, name, email, created_at, updated_at FROM users WHERE email = ?",
        )
        .bind(&email)
        .fetch_optional(&self.pool)
        .await?;

        if let Some(user) = existing_user {
            let session = self
                .token_service
                .create_token(user.id, user_agent, ip_address)
                .await?;
            return Ok(VerificationOutcome {
                new_user: false,
                user: Some(user),
                session: Some(session),
                verification_token: None,
            });
        }

        let mut random_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut random_bytes);
        let verification_token = URL_SAFE_NO_PAD.encode(random_bytes);
        let hashed_verif = hash_sha256_hex(&verification_token);

        let verification = EmailVerificationRecord {
            token: hashed_verif.clone(),
            email: email.clone(),
            expires_at: Utc::now()
                + ChronoDuration::seconds(self.verification_token_ttl_seconds as i64),
        };
        let verif_json = serde_json::to_string(&verification)
            .map_err(|e| AppError::Internal(anyhow::anyhow!(e)))?;
        let verif_key = format!("{VERIFICATION_KEY_PREFIX}{hashed_verif}");
        let _: () = conn
            .set_ex(&verif_key, verif_json, self.verification_token_ttl_seconds)
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis error: {e}")))?;

        Ok(VerificationOutcome {
            new_user: true,
            user: None,
            session: None,
            verification_token: Some(verification_token),
        })
    }

    pub async fn complete_registration(
        &self,
        raw_email: &str,
        verification_token: &str,
        name: &str,
        user_agent: Option<String>,
        ip_address: Option<String>,
    ) -> AppResult<RegistrationOutcome> {
        let email = normalize_email(raw_email);
        let hashed = hash_sha256_hex(verification_token);
        let verif_key = format!("{VERIFICATION_KEY_PREFIX}{hashed}");
        let mut conn = self.redis.clone();

        let verif_json: Option<String> = conn
            .get(&verif_key)
            .await
            .map_err(|e| AppError::Internal(anyhow::anyhow!("Redis error: {e}")))?;

        let verification = verif_json
            .and_then(|s| serde_json::from_str::<EmailVerificationRecord>(&s).ok())
            .filter(|v| v.expires_at > Utc::now() && v.email == email)
            .ok_or_else(|| {
                AppError::Unauthorized(Some("Invalid or expired verification".to_string()))
            })?;

        let exists: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM users WHERE email = ?")
            .bind(&email)
            .fetch_one(&self.pool)
            .await?;
        if exists.0 > 0 {
            return Err(AppError::DuplicateField {
                field: "email".to_string(),
                value: email,
            });
        }

        let user_id = Uuid::now_v7();
        let trimmed_name = name.trim().to_string();
        let now = Utc::now().naive_utc();

        let insert_res = sqlx::query(
            "INSERT INTO users (id, email, name, created_at, updated_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(&email)
        .bind(&trimmed_name)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await;

        if let Err(err) = insert_res {
            if let sqlx::Error::Database(ref db_err) = err {
                let code = db_err.code().unwrap_or_default();
                if code == "23000" || code == "1062" {
                    return Err(AppError::DuplicateField {
                        field: "email".to_string(),
                        value: email,
                    });
                }
            }
            return Err(AppError::Database(err));
        }

        let _: Result<(), _> = conn.del(&verif_key).await;
        let _ = verification;

        let user = UserRow {
            id: user_id,
            name: trimmed_name,
            email,
            created_at: Some(now),
            updated_at: Some(now),
        };
        let session = self
            .token_service
            .create_token(user.id, user_agent, ip_address)
            .await?;

        Ok(RegistrationOutcome { user, session })
    }

    async fn increment_attempts(&self, email: &str, fallback_attempts: i32) -> i64 {
        let key = format!("{ATTEMPTS_KEY_PREFIX}{email}");
        let mut conn = self.redis.clone();
        match conn.incr::<_, _, i64>(&key, 1).await {
            Ok(attempts) => {
                if attempts == 1 {
                    let _: Result<bool, _> =
                        conn.expire(&key, self.code_ttl_seconds as i64).await;
                }
                attempts
            }
            Err(_) => fallback_attempts as i64 + 1,
        }
    }

    async fn clear_attempts(&self, email: &str) {
        let key = format!("{ATTEMPTS_KEY_PREFIX}{email}");
        let mut conn = self.redis.clone();
        let _: Result<(), _> = conn.del(&key).await;
    }

    fn generate_code(&self) -> String {
        let bound: u32 = 10u32.pow(self.code_length as u32);
        let number: u32 = rand::rng().random_range(0..bound);
        format!("{:0width$}", number, width = self.code_length)
    }
}

pub fn normalize_email(email: &str) -> String {
    email.trim().to_lowercase()
}
