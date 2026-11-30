use crate::auth::AuthUser;
use crate::error::{AppError, AppResult};
use crate::models::BasicUser;
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/users/me", get(get_me).delete(delete_account))
        .route("/users/change-name", post(change_name))
}

async fn get_me(auth: AuthUser, State(state): State<AppState>) -> AppResult<Json<BasicUser>> {
    let user = auth.load_user(&state.pool).await?;
    Ok(Json(BasicUser::from(&user)))
}

#[derive(Debug, Deserialize)]
struct ChangeNameQuery {
    #[serde(rename = "newName")]
    new_name: Option<String>,
}

async fn change_name(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<ChangeNameQuery>,
    body: Bytes,
) -> AppResult<StatusCode> {
    let new_name = query.new_name.or_else(|| {
        url::form_urlencoded::parse(&body)
            .find(|(k, _)| k == "newName")
            .map(|(_, v)| v.into_owned())
    });

    let Some(new_name) = new_name else {
        return Err(AppError::BadRequest(
            "Missing required parameter 'newName'".to_string(),
        ));
    };

    // Ensure user exists
    let _ = auth.load_user(&state.pool).await?;

    sqlx::query("UPDATE users SET name = ?, updated_at = CURRENT_TIMESTAMP WHERE id = ?")
        .bind(&new_name)
        .bind(auth.user_id)
        .execute(&state.pool)
        .await?;

    Ok(StatusCode::OK)
}

async fn delete_account(auth: AuthUser, State(state): State<AppState>) -> AppResult<StatusCode> {
    let user = auth.load_user(&state.pool).await?;
    state.token_service.delete_all_for_user(user.id).await;

    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(user.id)
        .execute(&state.pool)
        .await?;

    Ok(StatusCode::NO_CONTENT)
}
