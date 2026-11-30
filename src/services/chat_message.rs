use crate::error::AppResult;
use crate::models::{AgentStep, ChatMessageRow, CitedSource};
use chrono::Utc;
use sqlx::MySqlPool;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

const MAX_STORED_CITATION_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct SavedTurn {
    pub user_message_id: i64,
    pub assistant_message_id: i64,
    pub user_sibling_ids: Vec<i64>,
    pub assistant_sibling_ids: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct ActiveMessageNode {
    pub message: ChatMessageRow,
    pub sibling_ids: Vec<i64>,
}

#[derive(Clone)]
pub struct ChatMessageService {
    pool: MySqlPool,
}

impl ChatMessageService {
    pub fn new(pool: MySqlPool) -> Self {
        Self { pool }
    }

    pub async fn save_user_message(
        &self,
        conversation_id: &str,
        parent_id: Option<i64>,
        user_content: &str,
        selected_source_ids: Option<&[Uuid]>,
    ) -> AppResult<ChatMessageRow> {
        let mut tx = self.pool.begin().await?;
        deactivate_siblings_tx(&mut tx, conversation_id, parent_id).await?;

        let selected_json = selected_source_ids.map(|ids| {
            let strs: Vec<String> = ids.iter().map(Uuid::to_string).collect();
            serde_json::to_string(&strs).unwrap_or_default()
        });
        let now = Utc::now().naive_utc();

        let res = sqlx::query(
            r#"
            INSERT INTO messages (
                conversation_id, parent_id, is_active, role, content,
                selected_source_ids, created_at
            ) VALUES (?, ?, true, 'USER', ?, ?, ?)
            "#,
        )
        .bind(conversation_id)
        .bind(parent_id)
        .bind(user_content)
        .bind(&selected_json)
        .bind(now)
        .execute(&mut *tx)
        .await?;

        let id = res.last_insert_id() as i64;
        tx.commit().await?;

        Ok(ChatMessageRow {
            id,
            conversation_id: conversation_id.to_string(),
            parent_id,
            is_active: true,
            role: "USER".to_string(),
            content: user_content.to_string(),
            selected_source_ids: selected_json,
            cited_sources: None,
            thinking_steps: None,
            thinking_duration_ms: None,
            created_at: now,
        })
    }

    pub async fn save_assistant_message(
        &self,
        conversation_id: &str,
        parent_id: Option<i64>,
        assistant_content: &str,
        cited_sources: &[CitedSource],
        thinking_steps: &[AgentStep],
        thinking_duration_ms: i64,
    ) -> AppResult<ChatMessageRow> {
        let mut tx = self.pool.begin().await?;
        deactivate_siblings_tx(&mut tx, conversation_id, parent_id).await?;

        let truncated = truncate_for_storage(cited_sources);
        let cited_json = serde_json::to_string(&truncated).ok();
        let steps_json = if thinking_steps.is_empty() {
            None
        } else {
            serde_json::to_string(thinking_steps).ok()
        };
        let now = Utc::now().naive_utc();

        let res = sqlx::query(
            r#"
            INSERT INTO messages (
                conversation_id, parent_id, is_active, role, content,
                cited_sources, thinking_steps, thinking_duration_ms, created_at
            ) VALUES (?, ?, true, 'ASSISTANT', ?, ?, ?, ?, ?)
            "#,
        )
        .bind(conversation_id)
        .bind(parent_id)
        .bind(assistant_content)
        .bind(&cited_json)
        .bind(&steps_json)
        .bind(thinking_duration_ms)
        .bind(now)
        .execute(&mut *tx)
        .await?;

        let id = res.last_insert_id() as i64;
        tx.commit().await?;

        Ok(ChatMessageRow {
            id,
            conversation_id: conversation_id.to_string(),
            parent_id,
            is_active: true,
            role: "ASSISTANT".to_string(),
            content: assistant_content.to_string(),
            selected_source_ids: None,
            cited_sources: cited_json,
            thinking_steps: steps_json,
            thinking_duration_ms: Some(thinking_duration_ms),
            created_at: now,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn save_conversation_turn(
        &self,
        conversation_id: &str,
        parent_id: Option<i64>,
        user_content: &str,
        selected_source_ids: Option<&[Uuid]>,
        assistant_content: &str,
        cited_sources: &[CitedSource],
        thinking_steps: &[AgentStep],
        thinking_duration_ms: i64,
    ) -> AppResult<SavedTurn> {
        let user_msg = self
            .save_user_message(conversation_id, parent_id, user_content, selected_source_ids)
            .await?;
        let assistant_msg = self
            .save_assistant_message(
                conversation_id,
                Some(user_msg.id),
                assistant_content,
                cited_sources,
                thinking_steps,
                thinking_duration_ms,
            )
            .await?;

        let user_sibling_ids = self.get_sibling_ids(conversation_id, parent_id).await?;
        let assistant_sibling_ids = self
            .get_sibling_ids(conversation_id, Some(user_msg.id))
            .await?;

        Ok(SavedTurn {
            user_message_id: user_msg.id,
            assistant_message_id: assistant_msg.id,
            user_sibling_ids,
            assistant_sibling_ids,
        })
    }

    pub async fn save_regenerated_assistant(
        &self,
        conversation_id: &str,
        user_message_id: i64,
        assistant_content: &str,
        cited_sources: &[CitedSource],
        thinking_steps: &[AgentStep],
        thinking_duration_ms: i64,
    ) -> AppResult<SavedTurn> {
        let user_msg = self
            .get_message(conversation_id, user_message_id)
            .await?
            .ok_or_else(|| {
                crate::error::AppError::Internal(anyhow::anyhow!(
                    "User message not found: {user_message_id}"
                ))
            })?;

        let assistant_msg = self
            .save_assistant_message(
                conversation_id,
                Some(user_message_id),
                assistant_content,
                cited_sources,
                thinking_steps,
                thinking_duration_ms,
            )
            .await?;

        let user_sibling_ids = self
            .get_sibling_ids(conversation_id, user_msg.parent_id)
            .await?;
        let assistant_sibling_ids = self
            .get_sibling_ids(conversation_id, Some(user_message_id))
            .await?;

        Ok(SavedTurn {
            user_message_id,
            assistant_message_id: assistant_msg.id,
            user_sibling_ids,
            assistant_sibling_ids,
        })
    }

    pub async fn get_message(
        &self,
        conversation_id: &str,
        message_id: i64,
    ) -> AppResult<Option<ChatMessageRow>> {
        let row = sqlx::query_as::<_, ChatMessageRow>(
            r#"
            SELECT id, conversation_id, parent_id, is_active, role, content,
                   selected_source_ids, cited_sources, thinking_steps,
                   thinking_duration_ms, created_at
            FROM messages
            WHERE id = ? AND conversation_id = ?
            "#,
        )
        .bind(message_id)
        .bind(conversation_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    pub async fn get_parent_user_message(
        &self,
        conversation_id: &str,
        assistant_message: &ChatMessageRow,
    ) -> AppResult<Option<ChatMessageRow>> {
        if let Some(pid) = assistant_message.parent_id
            && let Some(parent) = self.get_message(conversation_id, pid).await?
                && parent.role == "USER" {
                    return Ok(Some(parent));
                }
        let fallback = sqlx::query_as::<_, ChatMessageRow>(
            r#"
            SELECT id, conversation_id, parent_id, is_active, role, content,
                   selected_source_ids, cited_sources, thinking_steps,
                   thinking_duration_ms, created_at
            FROM messages
            WHERE conversation_id = ? AND role = 'USER' AND id < ?
            ORDER BY id DESC
            LIMIT 1
            "#,
        )
        .bind(conversation_id)
        .bind(assistant_message.id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(fallback)
    }

    pub async fn get_active_branch(&self, conversation_id: &str) -> AppResult<Vec<ActiveMessageNode>> {
        let all = self.find_all_ordered(conversation_id).await?;
        if all.is_empty() {
            return Ok(Vec::new());
        }

        let mut roots: Vec<ChatMessageRow> = Vec::new();
        let mut children_by_parent: HashMap<i64, Vec<ChatMessageRow>> = HashMap::new();
        for msg in all {
            match msg.parent_id {
                None => roots.push(msg),
                Some(pid) => children_by_parent.entry(pid).or_default().push(msg),
            }
        }

        let mut path = Vec::new();
        let mut visited = HashSet::new();
        let mut current_level = Some(roots);

        while let Some(level) = current_level {
            if level.is_empty() {
                break;
            }
            let sibling_ids: Vec<i64> = level.iter().map(|m| m.id).collect();
            let chosen = level
                .iter()
                .find(|m| m.is_active)
                .cloned()
                .unwrap_or_else(|| level.last().cloned().unwrap());

            if !visited.insert(chosen.id) {
                break;
            }
            let next_id = chosen.id;
            path.push(ActiveMessageNode {
                message: chosen,
                sibling_ids,
            });
            current_level = children_by_parent.remove(&next_id);
        }

        Ok(path)
    }

    pub async fn get_active_leaf_id(&self, conversation_id: &str) -> AppResult<Option<i64>> {
        let branch = self.get_active_branch(conversation_id).await?;
        Ok(branch.last().map(|n| n.message.id))
    }

    pub async fn get_sibling_ids(
        &self,
        conversation_id: &str,
        parent_id: Option<i64>,
    ) -> AppResult<Vec<i64>> {
        let all = self.find_all_ordered(conversation_id).await?;
        Ok(all
            .into_iter()
            .filter(|m| m.parent_id == parent_id)
            .map(|m| m.id)
            .collect())
    }

    pub async fn get_ancestors(
        &self,
        conversation_id: &str,
        leaf_message_id: i64,
        max_messages: usize,
    ) -> AppResult<Vec<ChatMessageRow>> {
        if conversation_id.trim().is_empty() || max_messages == 0 {
            return Ok(Vec::new());
        }
        let all = self.find_all_ordered(conversation_id).await?;
        if all.is_empty() {
            return Ok(Vec::new());
        }
        let by_id: HashMap<i64, ChatMessageRow> = all.into_iter().map(|m| (m.id, m)).collect();
        let mut reversed = Vec::new();
        let mut visited = HashSet::new();
        let mut cursor = Some(leaf_message_id);

        while let Some(cid) = cursor {
            if reversed.len() >= max_messages || !visited.insert(cid) {
                break;
            }
            let Some(msg) = by_id.get(&cid) else {
                break;
            };
            cursor = msg.parent_id;
            reversed.push(msg.clone());
        }

        reversed.reverse();
        Ok(reversed)
    }

    pub async fn select_message_version(
        &self,
        conversation_id: &str,
        message_id: i64,
    ) -> AppResult<Option<ChatMessageRow>> {
        let Some(target) = self.get_message(conversation_id, message_id).await? else {
            return Ok(None);
        };

        let mut tx = self.pool.begin().await?;
        deactivate_siblings_tx(&mut tx, conversation_id, target.parent_id).await?;
        sqlx::query("UPDATE messages SET is_active = true WHERE id = ? AND conversation_id = ?")
            .bind(message_id)
            .bind(conversation_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;

        self.get_message(conversation_id, message_id).await
    }

    pub async fn delete_by_conversation_id(&self, conversation_id: &str) -> AppResult<()> {
        sqlx::query("DELETE FROM messages WHERE conversation_id = ?")
            .bind(conversation_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn find_all_ordered(&self, conversation_id: &str) -> AppResult<Vec<ChatMessageRow>> {
        let rows = sqlx::query_as::<_, ChatMessageRow>(
            r#"
            SELECT id, conversation_id, parent_id, is_active, role, content,
                   selected_source_ids, cited_sources, thinking_steps,
                   thinking_duration_ms, created_at
            FROM messages
            WHERE conversation_id = ?
            ORDER BY id ASC
            "#,
        )
        .bind(conversation_id)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }
}

async fn deactivate_siblings_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    conversation_id: &str,
    parent_id: Option<i64>,
) -> Result<(), sqlx::Error> {
    if let Some(pid) = parent_id {
        sqlx::query(
            "UPDATE messages SET is_active = false WHERE conversation_id = ? AND parent_id = ? AND is_active = true",
        )
        .bind(conversation_id)
        .bind(pid)
        .execute(&mut **tx)
        .await?;
    } else {
        sqlx::query(
            "UPDATE messages SET is_active = false WHERE conversation_id = ? AND parent_id IS NULL AND is_active = true",
        )
        .bind(conversation_id)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

fn truncate_for_storage(cited_sources: &[CitedSource]) -> Vec<CitedSource> {
    cited_sources
        .iter()
        .map(|s| {
            if s.text.chars().count() <= MAX_STORED_CITATION_CHARS {
                s.clone()
            } else {
                CitedSource {
                    id: s.id.clone(),
                    document_id: s.document_id.clone(),
                    title: s.title.clone(),
                    text: s.text.chars().take(MAX_STORED_CITATION_CHARS).collect(),
                }
            }
        })
        .collect()
}

pub fn deserialize_selected_source_ids(message: &ChatMessageRow) -> Vec<String> {
    message
        .selected_source_ids
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok())
        .unwrap_or_default()
}

pub fn deserialize_selected_source_uuids(message: &ChatMessageRow) -> Vec<Uuid> {
    deserialize_selected_source_ids(message)
        .into_iter()
        .filter_map(|s| Uuid::parse_str(&s).ok())
        .collect()
}

pub fn deserialize_cited_sources(message: &ChatMessageRow) -> Vec<CitedSource> {
    message
        .cited_sources
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<Vec<CitedSource>>(s).ok())
        .unwrap_or_default()
}

pub fn deserialize_thinking_steps(message: &ChatMessageRow) -> Vec<AgentStep> {
    message
        .thinking_steps
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| serde_json::from_str::<Vec<AgentStep>>(s).ok())
        .unwrap_or_default()
}
