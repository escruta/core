use crate::config::AppConfig;
use async_trait::async_trait;
use lettre::message::Mailbox;
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};

#[async_trait]
pub trait EmailSender: Send + Sync {
    async fn send_verification_code(&self, email: &str, code: &str);
}

pub struct SmtpEmailService {
    mail_host: String,
    mail_port: u16,
    mail_username: String,
    mail_password: String,
    mail_auth: bool,
    mail_starttls: bool,
    mail_from: String,
    log_verification_code: bool,
}

impl SmtpEmailService {
    pub fn new(config: &AppConfig) -> Self {
        Self {
            mail_host: config.mail_host.clone(),
            mail_port: config.mail_port,
            mail_username: config.mail_username.clone(),
            mail_password: config.mail_password.clone(),
            mail_auth: config.mail_smtp_auth,
            mail_starttls: config.mail_smtp_starttls,
            mail_from: config.mail_from.clone(),
            log_verification_code: config.mail_log_code,
        }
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
impl EmailSender for SmtpEmailService {
    async fn send_verification_code(&self, email: &str, code: &str) {
        if self.mail_host.trim().is_empty() {
            tracing::info!("SMTP is not configured; verification code generated for {}", email);
            self.log_code(email, code);
            return;
        }

        if self.mail_auth
            && (self.mail_username.trim().is_empty() || self.mail_password.trim().is_empty())
        {
            tracing::warn!(
                "SMTP authentication is enabled but username/password are missing; verification email was not sent. Configure ESCRUTA_MAIL_USERNAME and ESCRUTA_MAIL_PASSWORD, or set ESCRUTA_MAIL_SMTP_AUTH=false."
            );
            self.log_code(email, code);
            return;
        }

        let from: Mailbox = match self.mail_from.parse() {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("Invalid mail_from address '{}': {}", self.mail_from, e);
                self.log_code(email, code);
                return;
            }
        };
        let to: Mailbox = match email.parse() {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("Invalid recipient address '{}': {}", email, e);
                return;
            }
        };

        let message = match Message::builder()
            .from(from)
            .to(to)
            .subject("Your Escruta verification code")
            .body(format!(
                "Your Escruta verification code is: {code}\n\nIt expires in 10 minutes."
            )) {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!("Failed to build verification email for {}: {}", email, e);
                return;
            }
        };

        let host = self.mail_host.clone();
        let port = self.mail_port;
        let auth = self.mail_auth;
        let starttls = self.mail_starttls;
        let username = self.mail_username.clone();
        let password = self.mail_password.clone();
        let recipient = email.to_string();

        // SMTP can be slow; do not make the authentication request wait for it.
        tokio::spawn(async move {
            let builder = if starttls {
                match AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&host) {
                    Ok(b) => b.port(port),
                    Err(e) => {
                        tracing::warn!("Could not create STARTTLS SMTP transport: {}", e);
                        return;
                    }
                }
            } else {
                AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&host).port(port)
            };

            let mailer = if auth {
                builder
                    .credentials(Credentials::new(username, password))
                    .build()
            } else {
                builder.build()
            };

            if let Err(e) = mailer.send(message).await {
                tracing::warn!("Could not send verification email to {}: {}", recipient, e);
            }
        });
    }
}
