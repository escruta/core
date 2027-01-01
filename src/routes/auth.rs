use crate::auth::{extract_bearer_token, AppJson, ClientMeta};
use crate::error::{AppError, AppResult};
use crate::models::{
    is_valid_email, AccessTokenResponse, BasicUser, CompleteRegistrationRequest,
    RequestEmailCodeRequest, VerifyEmailCodeRequest, VerifyEmailCodeResponse,
};
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/auth/request-code", post(request_code))
        .route("/auth/verify-code", post(verify_code))
        .route("/auth/complete-registration", post(complete_registration))
        .route("/auth/introspect", post(introspect))
        .route("/logout", post(logout))
}

async fn request_code(
    State(state): State<AppState>,
    client: ClientMeta,
    AppJson(req): AppJson<RequestEmailCodeRequest>,
) -> AppResult<StatusCode> {
    if req.email.trim().is_empty() || !is_valid_email(&req.email) {
        return Err(AppError::validation(&[(
            "email",
            "must be a well-formed email address",
        )]));
    }

    state
        .auth_code
        .request_code(&req.email, &client.ip_address)
        .await?;
    Ok(StatusCode::OK)
}

async fn verify_code(
    State(state): State<AppState>,
    client: ClientMeta,
    AppJson(req): AppJson<VerifyEmailCodeRequest>,
) -> AppResult<Json<VerifyEmailCodeResponse>> {
    let mut errs = Vec::new();
    if req.email.trim().is_empty() || !is_valid_email(&req.email) {
        errs.push(("email", "must be a well-formed email address"));
    }
    if req.code.trim().is_empty() {
        errs.push(("code", "must not be blank"));
    }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    let outcome = state
        .auth_code
        .verify_code(
            &req.email,
            &req.code,
            client.user_agent,
            Some(client.ip_address),
        )
        .await?;

    if outcome.new_user {
        let token = outcome.verification_token.unwrap_or_default();
        return Ok(Json(VerifyEmailCodeResponse::new_user(token)));
    }

    let session = outcome
        .session
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing session for existing user")))?;
    let user = outcome
        .user
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Missing user for existing user")))?;

    Ok(Json(VerifyEmailCodeResponse::existing_user(
        AccessTokenResponse::from_record(&session),
        BasicUser::from(&user),
    )))
}

async fn complete_registration(
    State(state): State<AppState>,
    client: ClientMeta,
    AppJson(req): AppJson<CompleteRegistrationRequest>,
) -> AppResult<(StatusCode, Json<AccessTokenResponse>)> {
    let mut errs = Vec::new();
    if req.email.trim().is_empty() || !is_valid_email(&req.email) {
        errs.push(("email", "must be a well-formed email address"));
    }
    if req.verification_token.trim().is_empty() {
        errs.push(("verificationToken", "must not be blank"));
    }
    if req.name.trim().is_empty() {
        errs.push(("name", "must not be blank"));
    }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }

    let outcome = state
        .auth_code
        .complete_registration(
            &req.email,
            &req.verification_token,
            &req.name,
            client.user_agent,
            Some(client.ip_address),
        )
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(AccessTokenResponse::from_record(&outcome.session)),
    ))
}

#[derive(Debug, Deserialize)]
struct IntrospectQuery {
    token: Option<String>,
}

async fn introspect(
    State(state): State<AppState>,
    Query(query): Query<IntrospectQuery>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let token = query.token.or_else(|| {
        url::form_urlencoded::parse(&body)
            .find(|(k, _)| k == "token")
            .map(|(_, v)| v.into_owned())
    });

    let Some(token) = token else {
        return Err(AppError::BadRequest("Missing required parameter 'token'".to_string()));
    };

    if let Some(t) = state.token_service.validate_token(&token).await? {
        Ok(Json(json!({
            "active": true,
            "sub": t.user_id,
            "exp": t.expires_at.timestamp(),
        })))
    } else {
        Ok(Json(json!({ "active": false })))
    }
}

async fn logout(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    if let Some(token) = extract_bearer_token(&headers) {
        state.token_service.invalidate_token(&token).await;
    }
    StatusCode::OK
}
