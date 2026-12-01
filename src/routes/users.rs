use crate::auth::AuthUser;
use crate::db::rid;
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
    let user = auth.load_user(&state.db).await?;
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
    let _ = auth.load_user(&state.db).await?;

    state
        .db
        .query("UPDATE $id SET name = $name, updated_at = time::now() RETURN NONE")
        .bind(("id", rid("users", auth.user_id)))
        .bind(("name", new_name))
        .await?
        .check()?;

    Ok(StatusCode::OK)
}

async fn delete_account(auth: AuthUser, State(state): State<AppState>) -> AppResult<StatusCode> {
    let user = auth.load_user(&state.db).await?;
    state.token_service.delete_all_for_user(user.id).await;

    state
        .db
        .query("DELETE $id RETURN NONE")
        .bind(("id", rid("users", user.id)))
        .await?
        .check()?;

    Ok(StatusCode::NO_CONTENT)
}
