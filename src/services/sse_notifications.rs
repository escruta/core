use crate::db::{rid, Db};
use crate::models::DbSseEvent;
use crate::sse::{SseSender, SseStreamResponse};
use chrono::Utc;
use futures::StreamExt;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use surrealdb::types::Action;
use surrealdb::Notification;
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SseMessage {
    pub user_id: Uuid,
    pub event_name: String,
    pub data: Value,
}

type EmitterMap = HashMap<Uuid, Vec<(u64, SseSender)>>;

#[derive(Clone)]
pub struct SseNotificationService {
    db: Db,
    node_id: String,
    live_enabled: bool,
    emitters: Arc<RwLock<EmitterMap>>,
    next_id: Arc<AtomicU64>,
    shutdown_tx: Arc<watch::Sender<bool>>,
}

impl SseNotificationService {
    pub fn new(db: Db, live_enabled: bool) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            db,
            node_id: Uuid::new_v4().to_string(),
            live_enabled,
            emitters: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            shutdown_tx: Arc::new(shutdown_tx),
        }
    }

    /// Closes every active SSE notification stream and stops the SurrealDB live listener
    /// so graceful HTTP shutdown completes immediately.
    pub fn close_all(&self) {
        let _ = self.shutdown_tx.send(true);
        self.emitters.write().clear();
    }

    pub fn register(&self, user_id: Uuid) -> SseStreamResponse {
        let (sender, response) = SseSender::channel();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        if *shutdown_rx.borrow() {
            return response;
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        {
            let mut map = self.emitters.write();
            map.entry(user_id).or_default().push((id, sender.clone()));
        }

        let service = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = sender.closed() => {
                    service.unregister(user_id, id);
                }
                _ = shutdown_rx.changed() => {
                    // Dropping `sender` here closes the SSE stream immediately.
                }
            }
        });

        tracing::debug!("Registered SSE emitter {} for user {}", id, user_id);
        response
    }

    pub fn publish<T: Serialize>(&self, user_id: Uuid, event_name: &str, data: &T) {
        let Ok(data_value) = serde_json::to_value(data) else {
            return;
        };
        // Deliver immediately to emitters connected to this backend instance.
        self.publish_local(user_id, event_name, &data_value);

        if !self.live_enabled {
            return;
        }

        let msg = SseMessage {
            user_id,
            event_name: event_name.to_string(),
            data: data_value,
        };
        let service = self.clone();
        tokio::spawn(async move {
            service.publish_remote(msg).await;
        });
    }

    async fn publish_remote(&self, msg: SseMessage) {
        let Ok(payload) = serde_json::to_string(&msg.data) else {
            return;
        };
        let event_id = Uuid::now_v7();
        let now = Utc::now();

        let res = self
            .db
            .query(
                r#"
                CREATE $id CONTENT {
                    user_id: $user_id,
                    event_name: $event_name,
                    payload: $payload,
                    origin_node: $origin_node,
                    created_at: $created_at
                } RETURN NONE;
                DELETE FROM sse_events WHERE created_at < time::now() - 5m RETURN NONE;
                "#,
            )
            .bind(("id", rid("sse_events", event_id)))
            .bind(("user_id", msg.user_id.to_string()))
            .bind(("event_name", msg.event_name))
            .bind(("payload", payload))
            .bind(("origin_node", self.node_id.clone()))
            .bind(("created_at", now))
            .await;

        if let Err(e) = res.and_then(|r| r.check()) {
            tracing::warn!("SurrealDB SSE fan-out publish failed: {}", e);
        }
    }

    pub fn publish_local(&self, user_id: Uuid, event_name: &str, data: &Value) {
        let senders: Vec<(u64, SseSender)> = {
            let map = self.emitters.read();
            match map.get(&user_id) {
                Some(list) if !list.is_empty() => list.clone(),
                _ => return,
            }
        };

        let mut dead = Vec::new();
        for (id, sender) in senders {
            if !sender.send_json(event_name, data) {
                dead.push(id);
            }
        }
        for id in dead {
            self.unregister(user_id, id);
        }
    }

    pub fn heartbeat_all(&self) {
        let snapshot: Vec<(Uuid, Vec<(u64, SseSender)>)> = {
            let map = self.emitters.read();
            map.iter().map(|(u, list)| (*u, list.clone())).collect()
        };

        for (user_id, list) in snapshot {
            for (id, sender) in list {
                if !sender.send_comment("ping") {
                    self.unregister(user_id, id);
                }
            }
        }
    }

    fn unregister(&self, user_id: Uuid, emitter_id: u64) {
        let mut map = self.emitters.write();
        if let Some(list) = map.get_mut(&user_id) {
            list.retain(|(id, _)| *id != emitter_id);
            if list.is_empty() {
                map.remove(&user_id);
            }
        }
    }

    /// Spawns the periodic SSE heartbeat task (`:ping\n\n`).
    pub fn spawn_heartbeat_task(&self, interval_ms: u64) {
        let service = self.clone();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(interval_ms.max(1000)));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        service.heartbeat_all();
                    }
                    _ = shutdown_rx.changed() => {
                        break;
                    }
                }
            }
        });
    }

    /// Spawns a resilient SurrealDB 4 `LIVE SELECT` listener on `sse_events` that fans out
    /// cross-instance events to locally connected SSE emitters.
    ///
    /// Filtering with `WHERE origin_node != $origin` avoids echoing self-published events
    /// back over the wire (keeping SurrealDB Earth live-update usage minimal on single-node
    /// deployments while supporting seamless horizontal scaling across multiple instances).
    pub fn spawn_live_listener(&self) {
        if !self.live_enabled {
            tracing::info!(
                "SurrealDB endpoint does not support LIVE queries; SSE fan-out is local-only"
            );
            return;
        }

        let service = self.clone();
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        tokio::spawn(async move {
            loop {
                if *shutdown_rx.borrow() {
                    break;
                }
                match run_live_loop(&service, &mut shutdown_rx).await {
                    Ok(true) => break, // clean shutdown
                    Ok(false) => {
                        tracing::warn!("SurrealDB LIVE SSE stream ended; reconnecting...");
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        if msg.contains("does not support live queries") {
                            tracing::info!("SurrealDB LIVE queries unavailable on this connection; staying local-only");
                            break;
                        }
                        tracing::warn!(
                            "SurrealDB LIVE SSE listener error ({}); retrying in 2s",
                            msg
                        );
                    }
                }
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {}
                    _ = shutdown_rx.changed() => break,
                }
            }
        });
    }
}

async fn run_live_loop(
    service: &SseNotificationService,
    shutdown_rx: &mut watch::Receiver<bool>,
) -> anyhow::Result<bool> {
    let mut response = service
        .db
        .query("LIVE SELECT * FROM sse_events WHERE origin_node != $origin")
        .bind(("origin", service.node_id.clone()))
        .await?
        .check()?;

    let mut stream = response.stream::<Notification<DbSseEvent>>(0usize)?;

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                return Ok(true);
            }
            maybe_item = stream.next() => {
                let Some(item) = maybe_item else {
                    return Ok(false);
                };
                match item {
                    Ok(notification) => {
                        if notification.action == Action::Create
                            && notification.data.origin_node != service.node_id
                            && let Ok(user_id) = Uuid::parse_str(&notification.data.user_id)
                            && let Ok(data) = serde_json::from_str::<Value>(&notification.data.payload)
                        {
                            service.publish_local(user_id, &notification.data.event_name, &data);
                        }
                    }
                    Err(err) => {
                        return Err(err.into());
                    }
                }
            }
        }
    }
}
