use crate::config::AppConfig;
use crate::services::storage::INTERNAL_SECRET_HEADER;
use async_trait::async_trait;
use chrono::Utc;
use hmac::{Hmac, KeyInit, Mac};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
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

/// Real-time notification transport abstraction.
/// Backed by Cloudflare Durable Objects (`UserRealtimeHub` with WebSocket Hibernation)
/// via `BindingsGateway` in production, or an in-process Axum WebSocket hub in standalone dev.
#[async_trait]
pub trait RealtimePublisher: Send + Sync {
    async fn publish(&self, user_id: Uuid, event_name: &str, data: Value);
}

/// Cloudflare Durable Object publisher talking to `http://bindings.internal/realtime/publish`.
#[derive(Clone)]
pub struct WorkerRealtimePublisher {
    client: reqwest::Client,
    endpoint: String,
    internal_secret: String,
}

impl WorkerRealtimePublisher {
    pub fn new(config: &AppConfig) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()?;

        Ok(Self {
            client,
            endpoint: format!(
                "{}/realtime/publish",
                config.bindings_url.trim_end_matches('/')
            ),
            internal_secret: config.internal_secret.clone(),
        })
    }
}

#[async_trait]
impl RealtimePublisher for WorkerRealtimePublisher {
    async fn publish(&self, user_id: Uuid, event_name: &str, data: Value) {
        let payload = json!({
            "userId": user_id.to_string(),
            "eventName": event_name,
            "data": data,
        });

        let res = self
            .client
            .post(&self.endpoint)
            .header(INTERNAL_SECRET_HEADER, &self.internal_secret)
            .json(&payload)
            .send()
            .await;

        match res {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                tracing::warn!(
                    "Realtime gateway returned HTTP {} for event '{}' (user {}): {}",
                    status,
                    event_name,
                    user_id,
                    body
                );
            }
            Err(err) => {
                tracing::warn!(
                    "Failed to publish realtime event '{}' for user {}: {}",
                    event_name,
                    user_id,
                    err
                );
            }
        }
    }
}

type LocalConnectionEntry = (u64, mpsc::UnboundedSender<String>);
type LocalConnectionMap = HashMap<Uuid, Vec<LocalConnectionEntry>>;

/// Standalone local-development WebSocket hub used when running `cargo run` without Wrangler.
#[derive(Clone, Default)]
pub struct LocalWsRealtimeHub {
    connections: Arc<RwLock<LocalConnectionMap>>,
    next_id: Arc<AtomicU64>,
}

impl LocalWsRealtimeHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self, user_id: Uuid) -> (u64, mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.connections
            .write()
            .entry(user_id)
            .or_default()
            .push((id, tx));
        (id, rx)
    }

    pub fn unsubscribe(&self, user_id: Uuid, conn_id: u64) {
        let mut map = self.connections.write();
        if let Some(list) = map.get_mut(&user_id) {
            list.retain(|(id, _)| *id != conn_id);
            if list.is_empty() {
                map.remove(&user_id);
            }
        }
    }

    pub fn close_all(&self) {
        self.connections.write().clear();
    }
}

#[async_trait]
impl RealtimePublisher for LocalWsRealtimeHub {
    async fn publish(&self, user_id: Uuid, event_name: &str, data: Value) {
        let Ok(frame) = serde_json::to_string(&RealtimeEnvelope {
            event: event_name.to_string(),
            data,
        }) else {
            return;
        };

        let senders: Vec<(u64, mpsc::UnboundedSender<String>)> = {
            let map = self.connections.read();
            match map.get(&user_id) {
                Some(list) if !list.is_empty() => list.clone(),
                _ => return,
            }
        };

        let mut dead = Vec::new();
        for (id, tx) in senders {
            if tx.send(frame.clone()).is_err() {
                dead.push(id);
            }
        }
        for id in dead {
            self.unsubscribe(user_id, id);
        }
    }
}

#[derive(Clone)]
pub struct RealtimeService {
    publisher: Arc<dyn RealtimePublisher>,
    local_ws_hub: Option<LocalWsRealtimeHub>,
    ticket_secret: String,
    ticket_ttl_seconds: u64,
}

impl RealtimeService {
    pub fn new(
        publisher: Arc<dyn RealtimePublisher>,
        local_ws_hub: Option<LocalWsRealtimeHub>,
        config: &AppConfig,
    ) -> Self {
        Self {
            publisher,
            local_ws_hub,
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
    /// Verified at the Cloudflare Worker edge with Web Crypto before routing to
    /// the user's `UserRealtimeHub` Durable Object.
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
        let mut mac = HmacSha256::new_from_slice(self.ticket_secret.as_bytes()).ok()?;
        mac.update(payload.as_bytes());
        mac.verify_slice(&sig_bytes).ok()?;

        Some(user_id)
    }

    pub fn local_ws_hub(&self) -> Option<&LocalWsRealtimeHub> {
        self.local_ws_hub.as_ref()
    }

    pub fn close_all(&self) {
        if let Some(hub) = &self.local_ws_hub {
            hub.close_all();
        }
    }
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

    #[test]
    fn signs_and_verifies_ws_ticket() {
        let mut cfg = AppConfig::from_env();
        cfg.internal_secret = "super-secret-key".to_string();
        cfg.ws_ticket_ttl_seconds = 60;

        let hub = LocalWsRealtimeHub::new();
        let svc = RealtimeService::new(Arc::new(hub.clone()), Some(hub), &cfg);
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
