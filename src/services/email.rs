use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use crate::services::storage::INTERNAL_SECRET_HEADER;
use async_trait::async_trait;
use serde_json::json;
use std::time::Duration;

#[async_trait]
pub trait EmailSender: Send + Sync {
    async fn send_verification_code(&self, email: &str, code: &str) -> AppResult<()>;
}

enum EmailTransport {
    /// Sends via the Cloudflare Worker `BindingsGateway` (`POST http://bindings.internal/email/send`),
    /// which invokes the native Cloudflare Email Service `send_email` binding (`env.EMAIL.send`).
    WorkerBinding {
        endpoint: String,
        internal_secret: String,
    },
    /// Sends directly via the Cloudflare Email Service REST API
    /// (`POST https://api.cloudflare.com/client/v4/accounts/{account_id}/email/sending/send`).
    CloudflareRestApi {
        endpoint: String,
        api_token: String,
    },
    /// Local development mode: logs the OTP verification code without making network calls.
    LogOnly,
}

/// Transactional email sender powered by **Cloudflare Email Service**.
/// Strictly awaited inside the request lifecycle (no detached background tasks).
pub struct CloudflareEmailService {
    client: reqwest::Client,
    transport: EmailTransport,
    mail_from: String,
    log_verification_code: bool,
}

impl CloudflareEmailService {
    pub fn new(config: &AppConfig) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()?;

        let transport = if !config.bindings_url.trim().is_empty() {
            EmailTransport::WorkerBinding {
                endpoint: format!("{}/email/send", config.bindings_url.trim_end_matches('/')),
                internal_secret: config.internal_secret.clone(),
            }
        } else if !config.cf_account_id.trim().is_empty() && !config.cf_api_token.trim().is_empty()
        {
            EmailTransport::CloudflareRestApi {
                endpoint: format!(
                    "{}/accounts/{}/email/sending/send",
                    config.cf_email_api_base_url.trim_end_matches('/'),
                    config.cf_account_id.trim()
                ),
                api_token: config.cf_api_token.clone(),
            }
        } else {
            EmailTransport::LogOnly
        };

        Ok(Self {
            client,
            transport,
            mail_from: config.mail_from.clone(),
            log_verification_code: config.mail_log_code,
        })
    }

    fn log_code(&self, email: &str, code: &str) {
        if self.log_verification_code {
            tracing::info!("Verification code for {}: {}", email, code);
        } else {
            tracing::debug!("Verification code for {}: {}", email, code);
        }
    }
}

#[async_trait]
impl EmailSender for CloudflareEmailService {
    async fn send_verification_code(&self, email: &str, code: &str) -> AppResult<()> {
        let subject = "Your Escruta verification code";
        let text = format!(
            "Your Escruta verification code is: {code}\n\nIt expires in 10 minutes."
        );
        let html = format!(
            "<p>Your Escruta verification code is:</p><p style=\"font-size:24px;font-weight:700;letter-spacing:4px;\">{code}</p><p>It expires in 10 minutes.</p>"
        );

        let payload = json!({
            "to": email,
            "from": self.mail_from,
            "subject": subject,
            "text": text,
            "html": html,
        });

        match &self.transport {
            EmailTransport::LogOnly => {
                tracing::info!(
                    "Cloudflare Email Service is not configured; verification code generated for {}",
                    email
                );
                self.log_code(email, code);
                Ok(())
            }
            EmailTransport::WorkerBinding {
                endpoint,
                internal_secret,
            } => {
                let resp = self
                    .client
                    .post(endpoint)
                    .header(INTERNAL_SECRET_HEADER, internal_secret)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| {
                        AppError::Internal(anyhow::anyhow!(
                            "Cloudflare Email Service binding request failed for {email}: {e}"
                        ))
                    })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    tracing::error!(
                        "Cloudflare Email Service binding rejected email to {} (HTTP {}): {}",
                        email,
                        status,
                        body
                    );
                    return Err(AppError::Internal(anyhow::anyhow!(
                        "Failed to send verification email via Cloudflare Email Service (HTTP {status})"
                    )));
                }

                Ok(())
            }
            EmailTransport::CloudflareRestApi {
                endpoint,
                api_token,
            } => {
                let resp = self
                    .client
                    .post(endpoint)
                    .bearer_auth(api_token)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| {
                        AppError::Internal(anyhow::anyhow!(
                            "Cloudflare Email Service REST API request failed for {email}: {e}"
                        ))
                    })?;

                if !resp.status().is_success() {
                    let status = resp.status();
                    let body = resp.text().await.unwrap_or_default();
                    tracing::error!(
                        "Cloudflare Email Service REST API rejected email to {} (HTTP {}): {}",
                        email,
                        status,
                        body
                    );
                    return Err(AppError::Internal(anyhow::anyhow!(
                        "Failed to send verification email via Cloudflare Email Service REST API (HTTP {status})"
                    )));
                }

                Ok(())
            }
        }
    }
}
