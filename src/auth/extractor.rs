use crate::db::{rid, Db};
use crate::error::{AppError, AppResult};
use crate::models::{DbUser, UserRow};
use crate::services::is_user_notebook_owner;
use crate::state::AppState;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{FromRequest, FromRequestParts, Path, Request};
use axum::http::header::AUTHORIZATION;
use axum::http::request::Parts;
use axum::http::HeaderMap;
use axum::Json;
use serde::de::DeserializeOwned;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct AuthUser {
    pub user_id: Uuid,
    pub session_id: String,
    pub raw_token: String,
}

impl AuthUser {
    pub async fn load_user(&self, db: &Db) -> AppResult<UserRow> {
        let mut res = db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", rid("users", self.user_id)))
            .await?
            .check()?;
        let row: Option<DbUser> = res.take(0)?;
        let user = row
            .map(UserRow::try_from)
            .transpose()?
            .ok_or_else(|| AppError::Unauthorized(Some("User not found".to_string())))?;
        Ok(user)
    }
}

impl FromRequestParts<AppState> for AuthUser {
    type Rejection = AppError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let token = extract_bearer_token(&parts.headers)
            .ok_or_else(|| AppError::Unauthorized(Some("Missing bearer token".to_string())))?;

        let access = state
            .token_service
            .validate_token(&token)
            .await
            .ok_or_else(|| AppError::Unauthorized(Some("Invalid or expired token".to_string())))?;

        Ok(AuthUser {
            user_id: access.user_id,
            session_id: access.session_id,
            raw_token: token,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ClientMeta {
    pub ip_address: String,
    pub user_agent: Option<String>,
}

impl<S> FromRequestParts<S> for ClientMeta
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip_address = parts
            .headers
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                parts
                    .headers
                    .get("cf-connecting-ip")
                    .and_then(|v| v.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
            })
            .unwrap_or_else(|| "unknown".to_string());

        let user_agent = parts
            .headers
            .get("user-agent")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        Ok(ClientMeta {
            ip_address,
            user_agent,
        })
    }
}

/// Extracts `Bearer <token>` from `Authorization` header (case-insensitive prefix).
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?;
    if raw.len() >= 7 && raw[..7].eq_ignore_ascii_case("bearer ") {
        let token = raw[7..].trim();
        if !token.is_empty() {
            return Some(token.to_string());
        }
    }
    None
}

/// Verifies notebook ownership and returns 403 Forbidden if not owned by `user_id`.
pub async fn require_notebook_owner(db: &Db, notebook_id: Uuid, user_id: Uuid) -> AppResult<()> {
    if !is_user_notebook_owner(db, notebook_id, user_id).await? {
        return Err(AppError::Forbidden(Some(
            "User does not have permission to access this notebook.".to_string(),
        )));
    }
    Ok(())
}

/// JSON extractor that turns malformed JSON / deserialization failures into
/// RFC 7807 `400 Bad Request` ProblemDetail responses.
pub struct AppJson<T>(pub T);

impl<S, T> FromRequest<S> for AppJson<T>
where
    Json<T>: FromRequest<S, Rejection = JsonRejection>,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(val)) => Ok(AppJson(val)),
            Err(rejection) => Err(AppError::BadRequest(rejection.body_text())),
        }
    }
}

/// Path extractor that turns invalid UUIDs/integers into `400 Bad Request` ProblemDetail.
pub struct AppPath<T>(pub T);

impl<S, T> FromRequestParts<S> for AppPath<T>
where
    T: DeserializeOwned + Send,
    S: Send + Sync,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        match Path::<T>::from_request_parts(parts, state).await {
            Ok(Path(val)) => Ok(AppPath(val)),
            Err(rejection) => {
                let msg = match rejection {
                    PathRejection::FailedToDeserializePathParams(e) => e.to_string(),
                    other => other.to_string(),
                };
                Err(AppError::BadRequest(msg))
            }
        }
    }
}
