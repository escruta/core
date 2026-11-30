use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct ProblemDetail {
    #[serde(rename = "type")]
    pub problem_type: &'static str,
    pub title: String,
    pub status: u16,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl ProblemDetail {
    pub fn new(status: StatusCode, detail: impl Into<String>, message: Option<String>) -> Self {
        Self {
            problem_type: "about:blank",
            title: status
                .canonical_reason()
                .unwrap_or("Error")
                .to_string(),
            status: status.as_u16(),
            detail: detail.into(),
            message,
            field: None,
            value: None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("The {field} '{value}' is already in use")]
    DuplicateField { field: String, value: String },

    #[error("Authentication failed")]
    Unauthorized(Option<String>),

    #[error("Access denied")]
    Forbidden(Option<String>),

    #[error("Resource not found")]
    NotFound(Option<String>),

    #[error("Invalid request: {0}")]
    BadRequest(String),

    #[error("Validation failed: {0}")]
    Validation(String),

    #[error("Conflict: {0}")]
    Conflict(String),

    #[error("File too large")]
    PayloadTooLarge,

    #[error("Too many requests: {0}")]
    RateLimitExceeded(String),

    #[error("Response status {status}: {reason}")]
    Status { status: StatusCode, reason: String },

    #[error("AI provider rate limited")]
    AiRetryable,

    #[error("AI provider error ({0})")]
    AiFatal(StatusCode),

    #[error("Database error: {0}")]
    Database(#[from] sqlx::Error),

    #[error("Internal error: {0}")]
    Internal(#[from] anyhow::Error),
}

impl AppError {
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::BadRequest(msg.into())
    }

    pub fn validation(errors: &[(&str, &str)]) -> Self {
        if errors.is_empty() {
            return Self::Validation("Please fix the highlighted fields and try again.".to_string());
        }
        let joined = errors
            .iter()
            .map(|(f, m)| format!("'{f}' {m}"))
            .collect::<Vec<_>>()
            .join(", ");
        Self::Validation(format!("Please fix: {joined}"))
    }

    pub fn status(status: StatusCode, reason: impl Into<String>) -> Self {
        Self::Status {
            status,
            reason: reason.into(),
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, problem) = match self {
            AppError::DuplicateField { field, value } => {
                let msg = format!("The {field} '{value}' is already in use");
                let mut pd = ProblemDetail::new(
                    StatusCode::CONFLICT,
                    "Duplicate field value",
                    Some(msg),
                );
                pd.field = Some(field);
                pd.value = Some(value);
                (StatusCode::CONFLICT, pd)
            }
            AppError::Unauthorized(_) => (
                StatusCode::UNAUTHORIZED,
                ProblemDetail::new(
                    StatusCode::UNAUTHORIZED,
                    "Authentication failed",
                    Some("It seems something went wrong. Please try signing in again.".to_string()),
                ),
            ),
            AppError::Forbidden(_) => (
                StatusCode::FORBIDDEN,
                ProblemDetail::new(
                    StatusCode::FORBIDDEN,
                    "Access denied",
                    Some("You don't have permission to perform this action. Please contact support if you believe this is an error.".to_string()),
                ),
            ),
            AppError::NotFound(_) => (
                StatusCode::NOT_FOUND,
                ProblemDetail::new(
                    StatusCode::NOT_FOUND,
                    "Resource not found",
                    Some("The item you're looking for can't be found. Please check the URL or try a different search.".to_string()),
                ),
            ),
            AppError::BadRequest(_) => (
                StatusCode::BAD_REQUEST,
                ProblemDetail::new(
                    StatusCode::BAD_REQUEST,
                    "Invalid request",
                    Some("Something went wrong with your request. Please check your input and try again.".to_string()),
                ),
            ),
            AppError::Validation(msg) => (
                StatusCode::BAD_REQUEST,
                ProblemDetail::new(StatusCode::BAD_REQUEST, "Invalid request", Some(msg)),
            ),
            AppError::Conflict(msg) => (
                StatusCode::CONFLICT,
                ProblemDetail::new(StatusCode::CONFLICT, "Conflict", Some(msg)),
            ),
            AppError::PayloadTooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                ProblemDetail::new(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "File too large",
                    Some("The uploaded file exceeds the maximum allowed size.".to_string()),
                ),
            ),
            AppError::RateLimitExceeded(msg) => (
                StatusCode::TOO_MANY_REQUESTS,
                ProblemDetail::new(StatusCode::TOO_MANY_REQUESTS, "Too many requests", Some(msg)),
            ),
            AppError::Status { status, reason } => (
                status,
                ProblemDetail::new(status, reason.clone(), Some(reason)),
            ),
            AppError::AiRetryable => (
                StatusCode::TOO_MANY_REQUESTS,
                ProblemDetail::new(
                    StatusCode::TOO_MANY_REQUESTS,
                    "Too many requests",
                    Some("Too many requests. Please wait a moment and try again.".to_string()),
                ),
            ),
            AppError::AiFatal(status) => {
                tracing::warn!("AI Error: {}", status);
                (
                    status,
                    ProblemDetail::new(
                        status,
                        "The AI service is experiencing issues. Please try again in a few minutes.",
                        None,
                    ),
                )
            }
            AppError::Database(err) => {
                if let sqlx::Error::Database(db_err) = &err {
                    let code = db_err.code().unwrap_or_default();
                    if code == "23000" || code == "1062" || code == "1451" || code == "1452" {
                        return (
                            StatusCode::CONFLICT,
                            problem_response(
                                StatusCode::CONFLICT,
                                ProblemDetail::new(
                                    StatusCode::CONFLICT,
                                    "Conflict",
                                    Some("The operation conflicts with existing data. Refresh and try again.".to_string()),
                                ),
                            ),
                        )
                            .into_response();
                    }
                }
                tracing::error!("Database error: {:?}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ProblemDetail::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Internal Server Error",
                        Some("It seems something went wrong on our end. Please try again later.".to_string()),
                    ),
                )
            }
            AppError::Internal(err) => {
                tracing::error!("Unexpected error: {:?}", err);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    ProblemDetail::new(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Internal Server Error",
                        Some("It seems something went wrong on our end. Please try again later.".to_string()),
                    ),
                )
            }
        };

        problem_response(status, problem)
    }
}

fn problem_response(status: StatusCode, problem: ProblemDetail) -> Response {
    let body = serde_json::to_vec(&problem).unwrap_or_else(|_| b"{}".to_vec());
    let mut response = (status, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
}

pub type AppResult<T> = Result<T, AppError>;
