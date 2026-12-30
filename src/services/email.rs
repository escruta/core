use crate::config::AppConfig;
use crate::error::{AppError, AppResult};
use async_trait::async_trait;

#[async_trait]
pub trait EmailSender: Send + Sync {
    async fn send_verification_code(&self, email: &str, code: &str) -> AppResult<()>;
}

fn verification_email_parts(email: &str, code: &str) -> (&'static str, String, String) {
    let subject = "Your Escruta verification code";
    let text = format!("Your Escruta verification code is: {code}\n\nIt expires in 10 minutes.");
    let html = format!(
        "<p>Your Escruta verification code is:</p><p style=\"font-size:24px;font-weight:700;letter-spacing:4px;\">{code}</p><p>It expires in 10 minutes.</p>"
    );
    let _ = email;
    (subject, text, html)
}

fn log_verification_code(log_verification_code: bool, email: &str, code: &str) {
    if log_verification_code {
        tracing::info!("Verification code for {}: {}", email, code);
    } else {
        tracing::debug!("Verification code for {}: {}", email, code);
    }
}

/// Sends through the Cloudflare Email Service binding, logging locally if unavailable.
pub struct WorkerEmailService {
    binding: Option<worker::SendEmail>,
    mail_from: String,
    log_verification_code: bool,
}

impl WorkerEmailService {
    pub fn new(env: &worker::Env, config: &AppConfig) -> anyhow::Result<Self> {
        let binding = match env.send_email("EMAIL") {
            Ok(binding) => Some(binding),
            Err(err) => {
                tracing::warn!("Cloudflare Email Service binding unavailable: {err}");
                None
            }
        };
        Ok(Self {
            binding,
            mail_from: config.mail_from.clone(),
            log_verification_code: config.mail_log_code,
        })
    }
}

#[async_trait]
impl EmailSender for WorkerEmailService {
    async fn send_verification_code(&self, email: &str, code: &str) -> AppResult<()> {
        let Some(binding) = self.binding.clone() else {
            tracing::info!(
                "Cloudflare Email Service is not configured; verification code generated for {}",
                email
            );
            log_verification_code(self.log_verification_code, email, code);
            return Ok(());
        };

        let email = email.to_string();
        let code = code.to_string();
        let mail_from = self.mail_from.clone();
        let log_code = self.log_verification_code;

        worker::send::SendFuture::new(async move {
            let (subject, text, html) = verification_email_parts(&email, &code);
            let builder = worker::SendEmailBuilder::builder(&mail_from, &email, subject)
                .text(&text)
                .html(&html)
                .build();
            match binding.send_with_builder(&builder).await {
                Ok(_) => Ok(()),
                Err(err) => {
                    tracing::error!(
                        "Cloudflare Email Service binding rejected email to {}: {:?}",
                        email,
                        err
                    );
                    tracing::debug!(
                        "Verification code for {} after email failure: {}",
                        email,
                        code
                    );
                    if log_code {
                        log_verification_code(log_code, &email, &code);
                    }
                    Err(AppError::Internal(anyhow::anyhow!(
                        "Failed to send verification email via Cloudflare Email Service: {err:?}"
                    )))
                }
            }
        })
        .await
    }
}
