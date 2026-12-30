use crate::config::AppConfig;
use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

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
    ticket_secret: String,
    ticket_ttl_seconds: u64,
}

impl RealtimeService {
    pub fn new(publisher: std::sync::Arc<dyn RealtimePublisher>, config: &AppConfig) -> Self {
        Self {
            publisher,
            ticket_secret: config.internal_secret.clone(),
            ticket_ttl_seconds: config.ws_ticket_ttl_seconds,
        }
    }

    pub async fn publish<T: Serialize>(&self, user_id: Uuid, event_name: &str, data: &T) {
        let Ok(value) = serde_json::to_value(data) else {
            tracing::warn!("Failed to serialize realtime payload for {}", event_name);
            return;
        };
        self.publisher.publish(user_id, event_name, value).await;
    }

    /// Issues a short-lived HMAC-SHA256 signed WebSocket connection ticket:
    /// `<user_id>.<exp_unix_secs>.<hmac_sha256_hex>`.
    /// Verified at the Cloudflare Worker edge before routing to the user's
    /// `UserRealtimeHub` Durable Object.
    pub fn issue_ws_ticket(&self, user_id: Uuid) -> WsTicketResponse {
        let exp = Utc::now().timestamp() + self.ticket_ttl_seconds as i64;
        let payload = format!("{user_id}.{exp}");
        let signature = sign_hmac_hex(&self.ticket_secret, &payload);
        WsTicketResponse {
            ticket: format!("{payload}.{signature}"),
            expires_in_seconds: self.ticket_ttl_seconds,
            ws_path: "/api/notifications/ws".to_string(),
        }
    }

    /// Verifies a signed WebSocket ticket in constant time and returns its `user_id`.
    pub fn verify_ws_ticket(&self, ticket: &str) -> Option<Uuid> {
        verify_ws_ticket_with_secret(&self.ticket_secret, ticket)
    }
}

pub fn verify_ws_ticket_with_secret(secret: &str, ticket: &str) -> Option<Uuid> {
    let mut parts = ticket.split('.');
    let user_str = parts.next()?;
    let exp_str = parts.next()?;
    let sig_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    let user_id = Uuid::parse_str(user_str).ok()?;
    let exp: i64 = exp_str.parse().ok()?;
    if exp < Utc::now().timestamp() {
        return None;
    }

    let sig_bytes = hex::decode(sig_hex).ok()?;
    let payload = format!("{user_str}.{exp_str}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(payload.as_bytes());
    mac.verify_slice(&sig_bytes).ok()?;

    Some(user_id)
}

pub fn sign_hmac_hex(secret: &str, payload: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
        .expect("HMAC-SHA256 accepts keys of any length");
    mac.update(payload.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Constant-time comparison of two secret strings using HMAC-SHA256 verification.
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

    struct DummyPublisher;

    #[async_trait]
    impl RealtimePublisher for DummyPublisher {
        async fn publish(&self, _user_id: Uuid, _event_name: &str, _data: Value) {}
    }

    #[test]
    fn signs_and_verifies_ws_ticket() {
        let mut cfg = AppConfig::from_lookup(|_| None);
        cfg.internal_secret = "super-secret-key".to_string();
        cfg.ws_ticket_ttl_seconds = 60;

        let svc = RealtimeService::new(std::sync::Arc::new(DummyPublisher), &cfg);
        let uid = Uuid::new_v4();

        let issued = svc.issue_ws_ticket(uid);
        assert_eq!(svc.verify_ws_ticket(&issued.ticket), Some(uid));
        assert_eq!(svc.verify_ws_ticket("invalid.ticket.value"), None);

        // Tampered signature must fail
        let replacement = if issued.ticket.ends_with('0') { '1' } else { '0' };
        let tampered = format!("{}{}", &issued.ticket[..issued.ticket.len() - 1], replacement);
        assert_eq!(svc.verify_ws_ticket(&tampered), None);

        // Expired ticket must fail
        let expired_payload = format!("{uid}.{}", Utc::now().timestamp() - 10);
        let expired_sig = sign_hmac_hex(&cfg.internal_secret, &expired_payload);
        let expired_ticket = format!("{expired_payload}.{expired_sig}");
        assert_eq!(svc.verify_ws_ticket(&expired_ticket), None);
    }

    #[test]
    fn constant_time_secret_compare_works() {
        assert!(constant_time_secret_eq("abc123", "abc123"));
        assert!(!constant_time_secret_eq("abc123", "abc124"));
        assert!(!constant_time_secret_eq("abc123", "abc12"));
    }
}
