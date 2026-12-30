use crate::db::{record_id_to_uuid, rid, rid_str, Db};
use crate::error::AppResult;
use crate::services::token::hash_sha256_hex;
use async_trait::async_trait;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use surrealdb::types::{RecordId, SurrealValue};
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const WS_TICKET_TTL_SECONDS: u64 = 60;

#[derive(Debug, SurrealValue)]
struct DbWsTicket {
    user: RecordId,
    expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeEnvelope {
    pub event: String,
    pub data: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WsTicketResponse {
    pub ticket: String,
    pub expires_in_seconds: u64,
    pub ws_path: String,
}

#[async_trait]
pub trait RealtimePublisher: Send + Sync {
    async fn publish(&self, user_id: Uuid, event_name: &str, data: Value);
}

#[derive(Clone)]
pub struct WorkerRealtimePublisher {
    namespace: worker::ObjectNamespace,
}

impl WorkerRealtimePublisher {
    pub fn new(env: &worker::Env) -> anyhow::Result<Self> {
        let namespace = env
            .durable_object("USER_REALTIME_HUB")
            .map_err(|e| anyhow::anyhow!("USER_REALTIME_HUB binding unavailable: {e}"))?;
        Ok(Self { namespace })
    }
}

#[async_trait]
impl RealtimePublisher for WorkerRealtimePublisher {
    async fn publish(&self, user_id: Uuid, event_name: &str, data: Value) {
        let namespace = self.namespace.clone();
        let user_id_str = user_id.to_string();
        let event_name = event_name.to_string();
        let data = data.clone();

        worker::send::SendFuture::new(async move {
            let envelope = RealtimeEnvelope {
                event: event_name.clone(),
                data,
            };
            let body = match serde_json::to_string(&envelope) {
                Ok(body) => body,
                Err(err) => {
                    tracing::warn!("Failed to serialize realtime payload for {event_name}: {err}");
                    return;
                }
            };

            let headers = worker::Headers::new();
            if let Err(err) = headers.set("content-type", "application/json") {
                tracing::warn!("Failed to set realtime publish headers: {err}");
                return;
            }
            let mut init = worker::RequestInit::new();
            init.with_method(worker::Method::Post)
                .with_headers(headers)
                .with_body(Some(worker::wasm_bindgen::JsValue::from_str(&body)));

            let req = match worker::Request::new_with_init(
                "https://realtime.internal/publish",
                &init,
            ) {
                Ok(req) => req,
                Err(err) => {
                    tracing::warn!("Failed to build realtime publish request: {err}");
                    return;
                }
            };
            let stub = match namespace.get_by_name(&user_id_str) {
                Ok(stub) => stub,
                Err(err) => {
                    tracing::warn!("Failed to resolve realtime Durable Object: {err}");
                    return;
                }
            };
            match stub.fetch_with_request(req).await {
                Ok(resp) if (200..300).contains(&resp.status_code()) => {}
                Ok(resp) => tracing::warn!(
                    "Realtime Durable Object returned HTTP {} for event '{}' (user {})",
                    resp.status_code(),
                    event_name,
                    user_id_str
                ),
                Err(err) => tracing::warn!(
                    "Failed to publish realtime event '{}' for user {}: {}",
                    event_name,
                    user_id_str,
                    err
                ),
            }
        })
        .await
    }
}

#[derive(Clone)]
pub struct RealtimeService {
    publisher: std::sync::Arc<dyn RealtimePublisher>,
    db: Db,
}

impl RealtimeService {
    pub fn new(publisher: std::sync::Arc<dyn RealtimePublisher>, db: Db) -> Self {
        Self { publisher, db }
    }

    pub async fn publish<T: Serialize>(&self, user_id: Uuid, event_name: &str, data: &T) {
        let Ok(value) = serde_json::to_value(data) else {
            tracing::warn!("Failed to serialize realtime payload for {}", event_name);
            return;
        };
        self.publisher.publish(user_id, event_name, value).await;
    }

    pub async fn issue_ws_ticket(&self, user_id: Uuid) -> AppResult<WsTicketResponse> {
        let mut random_bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut random_bytes);
        let ticket = URL_SAFE_NO_PAD.encode(random_bytes);
        let ticket_hash = hash_sha256_hex(&ticket);
        let expires_at = Utc::now() + ChronoDuration::seconds(WS_TICKET_TTL_SECONDS as i64);

        self.db
            .query(
                r#"
                CREATE $id CONTENT {
                    user: $user,
                    expires_at: $expires_at
                } RETURN NONE
                "#,
            )
            .bind(("id", rid_str("ws_tickets", &ticket_hash)))
            .bind(("user", rid("users", user_id)))
            .bind(("expires_at", expires_at))
            .await?
            .check()?;

        Ok(WsTicketResponse {
            ticket,
            expires_in_seconds: WS_TICKET_TTL_SECONDS,
            ws_path: "/api/notifications/ws".to_string(),
        })
    }

    pub async fn verify_ws_ticket(&self, ticket: &str) -> Option<Uuid> {
        let trimmed = ticket.trim();
        if trimmed.is_empty() {
            return None;
        }
        let ticket_hash = hash_sha256_hex(trimmed);
        let mut res = self
            .db
            .query("DELETE $id RETURN BEFORE")
            .bind(("id", rid_str("ws_tickets", &ticket_hash)))
            .await
            .ok()?
            .check()
            .ok()?;

        let deleted: Vec<DbWsTicket> = res.take(0).ok()?;
        let row = deleted.into_iter().next()?;
        if row.expires_at < Utc::now() {
            return None;
        }
        record_id_to_uuid(&row.user).ok()
    }
}

pub fn constant_time_secret_eq(expected: &str, provided: &str) -> bool {
    let key = b"escruta-internal-secret-compare";
    let mut expected_mac =
        HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts keys of any length");
    expected_mac.update(expected.as_bytes());
    let expected_tag = expected_mac.finalize().into_bytes();

    let mut provided_mac =
        HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts keys of any length");
    provided_mac.update(provided.as_bytes());
    provided_mac.verify_slice(&expected_tag).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_secret_compare_works() {
        assert!(constant_time_secret_eq("abc123", "abc123"));
        assert!(!constant_time_secret_eq("abc123", "abc124"));
        assert!(!constant_time_secret_eq("abc123", "abc12"));
    }
}
