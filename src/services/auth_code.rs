use crate::config::AppConfig;
use crate::db::{is_unique_violation, rid, rid_str, take_count, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    AccessTokenRecord, DbEmailAuthCode, DbEmailVerification, DbUser, EmailAuthCodeRecord,
    EmailVerificationRecord, UserRow,
};
use crate::services::email::EmailSender;
use crate::services::rate_limit::RateLimitService;
use crate::services::token::{hash_sha256_hex, TokenService};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{Duration as ChronoDuration, Utc};
use rand::{Rng, RngCore};
use std::sync::Arc;
use uuid::Uuid;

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
    db: Db,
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
        db: Db,
        token_service: TokenService,
        email_sender: Arc<dyn EmailSender>,
        rate_limit: RateLimitService,
        config: &AppConfig,
    ) -> Self {
        Self {
            db,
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
        let code_hash = hash_sha256_hex(&code);
        let expires_at = Utc::now() + ChronoDuration::seconds(self.code_ttl_seconds as i64);

        self.db
            .query(
                r#"
                UPSERT $id CONTENT {
                    email: $email,
                    code_hash: $code_hash,
                    expires_at: $expires_at,
                    attempts: 0
                } RETURN NONE
                "#,
            )
            .bind(("id", rid_str("email_auth_codes", &email)))
            .bind(("email", email.clone()))
            .bind(("code_hash", code_hash))
            .bind(("expires_at", expires_at))
            .await?
            .check()?;

        self.email_sender
            .send_verification_code(&email, &code)
            .await?;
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
        let code_rid = rid_str("email_auth_codes", &email);

        let mut res = self
            .db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", code_rid.clone()))
            .await?
            .check()?;

        let db_code: Option<DbEmailAuthCode> = res.take(0)?;
        let Some(auth_code) = db_code.map(EmailAuthCodeRecord::from) else {
            return Err(AppError::Unauthorized(Some(
                "Invalid or expired code".to_string(),
            )));
        };

        if auth_code.expires_at < Utc::now() {
            let _ = self
                .db
                .query("DELETE $id RETURN NONE")
                .bind(("id", code_rid))
                .await;
            return Err(AppError::Unauthorized(Some(
                "Invalid or expired code".to_string(),
            )));
        }

        if hash_sha256_hex(code.trim()) != auth_code.code_hash {
            let attempts = self
                .increment_attempts(code_rid.clone(), auth_code.attempts)
                .await;
            if attempts >= self.max_attempts {
                let _ = self
                    .db
                    .query("DELETE $id RETURN NONE")
                    .bind(("id", code_rid))
                    .await;
            }
            return Err(AppError::Unauthorized(Some(
                "Invalid or expired code".to_string(),
            )));
        }

        let _ = self
            .db
            .query("DELETE $id RETURN NONE")
            .bind(("id", code_rid))
            .await;

        let mut user_res = self
            .db
            .query("SELECT * FROM users WHERE email = $email LIMIT 1")
            .bind(("email", email.clone()))
            .await?
            .check()?;
        let db_user: Option<DbUser> = user_res.take(0)?;
        let existing_user = db_user.map(UserRow::try_from).transpose()?;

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
        let expires_at =
            Utc::now() + ChronoDuration::seconds(self.verification_token_ttl_seconds as i64);

        self.db
            .query(
                r#"
                UPSERT $id CONTENT {
                    email: $email,
                    expires_at: $expires_at
                } RETURN NONE
                "#,
            )
            .bind(("id", rid_str("email_verifications", &hashed_verif)))
            .bind(("email", email))
            .bind(("expires_at", expires_at))
            .await?
            .check()?;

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
        let verif_rid = rid_str("email_verifications", &hashed);

        let mut verif_res = self
            .db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", verif_rid.clone()))
            .await?
            .check()?;

        let db_verif: Option<DbEmailVerification> = verif_res.take(0)?;
        let verification = db_verif
            .map(EmailVerificationRecord::from)
            .filter(|v| v.expires_at > Utc::now() && v.email == email)
            .ok_or_else(|| {
                AppError::Unauthorized(Some("Invalid or expired verification".to_string()))
            })?;

        let mut exists_res = self
            .db
            .query("SELECT count() FROM users WHERE email = $email GROUP ALL")
            .bind(("email", email.clone()))
            .await?
            .check()?;
        let exists = take_count(&mut exists_res, 0)?;
        if exists > 0 {
            return Err(AppError::DuplicateField {
                field: "email".to_string(),
                value: email,
            });
        }

        let user_id = Uuid::now_v7();
        let trimmed_name = name.trim().to_string();
        let now = Utc::now();

        let insert_res = self
            .db
            .query(
                r#"
                CREATE $id CONTENT {
                    email: $email,
                    name: $name,
                    created_at: $now,
                    updated_at: $now
                } RETURN NONE
                "#,
            )
            .bind(("id", rid("users", user_id)))
            .bind(("email", email.clone()))
            .bind(("name", trimmed_name.clone()))
            .bind(("now", now))
            .await
            .and_then(|r| r.check());

        if let Err(err) = insert_res {
            if is_unique_violation(&err) {
                return Err(AppError::DuplicateField {
                    field: "email".to_string(),
                    value: email,
                });
            }
            return Err(AppError::Database(err));
        }

        let _ = self
            .db
            .query("DELETE $id RETURN NONE")
            .bind(("id", verif_rid))
            .await;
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

    async fn increment_attempts(&self, code_rid: surrealdb::types::RecordId, fallback: i32) -> i64 {
        let res = self
            .db
            .query("UPDATE ONLY $id SET attempts += 1 RETURN VALUE attempts")
            .bind(("id", code_rid))
            .await;
        match res.and_then(|r| r.check()) {
            Ok(mut checked) => checked
                .take::<Option<i64>>(0)
                .ok()
                .flatten()
                .unwrap_or(fallback as i64 + 1),
            Err(_) => fallback as i64 + 1,
        }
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
