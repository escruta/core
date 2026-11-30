use crate::sse::{SseSender, SseStreamResponse};
use futures::StreamExt;
use parking_lot::RwLock;
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use uuid::Uuid;

pub const REDIS_SSE_CHANNEL: &str = "escruta:sse";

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
    redis: ConnectionManager,
    emitters: Arc<RwLock<EmitterMap>>,
    next_id: Arc<AtomicU64>,
    shutdown_tx: Arc<watch::Sender<bool>>,
}

impl SseNotificationService {
    pub fn new(redis: ConnectionManager) -> Self {
        let (shutdown_tx, _) = watch::channel(false);
        Self {
            redis,
            emitters: Arc::new(RwLock::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            shutdown_tx: Arc::new(shutdown_tx),
        }
    }

    /// Closes every active SSE notification stream so graceful HTTP shutdown
    /// completes immediately instead of waiting on long-lived EventSource connections.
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
        let msg = SseMessage {
            user_id,
            event_name: event_name.to_string(),
            data: data_value,
        };
        let service = self.clone();
        tokio::spawn(async move {
            service.publish_async(msg).await;
        });
    }

    pub async fn publish_async(&self, msg: SseMessage) {
        let Ok(payload) = serde_json::to_string(&msg) else {
            return;
        };
        let mut conn = self.redis.clone();
        let res: Result<i64, redis::RedisError> = conn.publish(REDIS_SSE_CHANNEL, &payload).await;
        if let Err(e) = res {
            tracing::warn!("Redis SSE fan-out failed, publishing locally: {}", e);
            self.publish_local(msg.user_id, &msg.event_name, &msg.data);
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
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(interval_ms.max(1000)));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                service.heartbeat_all();
            }
        });
    }

    /// Spawns a resilient Redis Pub/Sub listener on `escruta:sse` that fans out
    /// events to locally connected SSE emitters.
    pub fn spawn_redis_listener(&self, redis_url: String) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                match run_pubsub_loop(&redis_url, &service).await {
                    Ok(()) => {
                        tracing::warn!("Redis SSE Pub/Sub stream ended; reconnecting...");
                    }
                    Err(e) => {
                        tracing::warn!("Redis SSE Pub/Sub listener error ({}); retrying in 2s", e);
                    }
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }
}

async fn run_pubsub_loop(
    redis_url: &str,
    service: &SseNotificationService,
) -> anyhow::Result<()> {
    let client = redis::Client::open(redis_url)?;
    let mut pubsub = client.get_async_pubsub().await?;
    pubsub.subscribe(REDIS_SSE_CHANNEL).await?;
    let mut stream = pubsub.on_message();

    while let Some(msg) = stream.next().await {
        if let Ok(payload) = msg.get_payload::<String>()
            && let Ok(sse_msg) = serde_json::from_str::<SseMessage>(&payload) {
                service.publish_local(sse_msg.user_id, &sse_msg.event_name, &sse_msg.data);
            }
    }
    Ok(())
}
