use crate::db::{rid, rid_message, rid_str, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    AgentStep, ChatMessageRow, CitedSource, DbAgentStep, DbChatMessage, DbCitedSource,
};
use chrono::Utc;
use std::collections::{HashMap, HashSet};
use surrealdb::types::{RecordId, SurrealValue};
use uuid::Uuid;

const MAX_STORED_CITATION_CHARS: usize = 500;

#[derive(Debug, Clone, SurrealValue)]
struct CitationEdgeInput {
    chunk: RecordId,
    source: RecordId,
    rank: i32,
}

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
    db: Db,
}

impl ChatMessageService {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    pub async fn save_user_message(
        &self,
        conversation_id: &str,
        parent_id: Option<i64>,
        user_content: &str,
        selected_source_ids: Option<&[Uuid]>,
    ) -> AppResult<ChatMessageRow> {
        let selected_rids: Vec<RecordId> = selected_source_ids
            .unwrap_or(&[])
            .iter()
            .map(|id| rid("sources", *id))
            .collect();
        let now = Utc::now();
        let conv_rid = rid_str("conversations", conversation_id);
        let parent_rid = parent_id.map(|pid| rid_message(conversation_id, pid));

        let deactivate_clause = if parent_rid.is_some() {
            "UPDATE messages SET is_active = false WHERE conversation = $conv AND parent = $parent AND is_active = true RETURN NONE;"
        } else {
            "UPDATE messages SET is_active = false WHERE conversation = $conv AND parent IS NONE AND is_active = true RETURN NONE;"
        };

        let sql = format!(
            r#"
            BEGIN TRANSACTION;
            {deactivate_clause}
            LET $next_seq = sequence::nextval('messages_seq');
            LET $msg_id = type::record('messages', [$conv, $next_seq]);
            LET $created = (CREATE ONLY $msg_id CONTENT {{
                parent: $parent,
                is_active: true,
                role: 'USER',
                content: $content,
                cited_sources: [],
                thinking_steps: [],
                thinking_duration_ms: NONE,
                created_at: $created_at
            }});
            FOR $src IN $selected_sources {{
                IF record::exists($src) {{
                    RELATE $created->scoped_to->$src;
                }};
            }};
            COMMIT TRANSACTION;
            SELECT *, ->scoped_to->sources AS selected_sources FROM ONLY $created;
            "#
        );

        let mut res = self
            .db
            .query(sql)
            .bind(("conv", conv_rid))
            .bind(("parent", parent_rid))
            .bind(("content", user_content.to_string()))
            .bind(("selected_sources", selected_rids))
            .bind(("created_at", now))
            .await?
            .check()?;

        let last_idx = res.num_statements().saturating_sub(1);
        let created: Option<DbChatMessage> = res.take(last_idx)?;
        let db_msg = created
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Failed to create user message")))?;
        ChatMessageRow::try_from(db_msg)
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
        let truncated = truncate_for_storage(cited_sources);
        let db_cited: Vec<DbCitedSource> = truncated.iter().map(DbCitedSource::from).collect();
        let db_steps: Vec<DbAgentStep> = thinking_steps.iter().map(DbAgentStep::from).collect();
        let citation_edges = build_citation_edges(&truncated);

        let now = Utc::now();
        let conv_rid = rid_str("conversations", conversation_id);
        let parent_rid = parent_id.map(|pid| rid_message(conversation_id, pid));

        let deactivate_clause = if parent_rid.is_some() {
            "UPDATE messages SET is_active = false WHERE conversation = $conv AND parent = $parent AND is_active = true RETURN NONE;"
        } else {
            "UPDATE messages SET is_active = false WHERE conversation = $conv AND parent IS NONE AND is_active = true RETURN NONE;"
        };

        let sql = format!(
            r#"
            BEGIN TRANSACTION;
            {deactivate_clause}
            LET $next_seq = sequence::nextval('messages_seq');
            LET $msg_id = type::record('messages', [$conv, $next_seq]);
            LET $created = (CREATE ONLY $msg_id CONTENT {{
                parent: $parent,
                is_active: true,
                role: 'ASSISTANT',
                content: $content,
                cited_sources: $cited_sources,
                thinking_steps: $thinking_steps,
                thinking_duration_ms: $thinking_duration_ms,
                created_at: $created_at
            }});
            FOR $edge IN $citation_edges {{
                IF record::exists($edge.chunk) AND record::exists($edge.source) {{
                    RELATE $created->cited->($edge.chunk) SET source = $edge.source, rank = $edge.rank;
                }};
            }};
            COMMIT TRANSACTION;
            SELECT *, ->scoped_to->sources AS selected_sources FROM ONLY $created;
            "#
        );

        let mut res = self
            .db
            .query(sql)
            .bind(("conv", conv_rid))
            .bind(("parent", parent_rid))
            .bind(("content", assistant_content.to_string()))
            .bind(("cited_sources", db_cited))
            .bind(("thinking_steps", db_steps))
            .bind(("thinking_duration_ms", Some(thinking_duration_ms)))
            .bind(("citation_edges", citation_edges))
            .bind(("created_at", now))
            .await?
            .check()?;

        let last_idx = res.num_statements().saturating_sub(1);
        let created: Option<DbChatMessage> = res.take(last_idx)?;
        let db_msg = created.ok_or_else(|| {
            AppError::Internal(anyhow::anyhow!("Failed to create assistant message"))
        })?;
        ChatMessageRow::try_from(db_msg)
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
                AppError::Internal(anyhow::anyhow!("User message not found: {user_message_id}"))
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
        let mut res = self
            .db
            .query("SELECT *, ->scoped_to->sources AS selected_sources FROM ONLY $id")
            .bind(("id", rid_message(conversation_id, message_id)))
            .await?
            .check()?;
        let row: Option<DbChatMessage> = res.take(0)?;
        row.map(ChatMessageRow::try_from).transpose()
    }

    pub async fn get_parent_user_message(
        &self,
        conversation_id: &str,
        assistant_message: &ChatMessageRow,
    ) -> AppResult<Option<ChatMessageRow>> {
        if let Some(pid) = assistant_message.parent_id
            && let Some(parent) = self.get_message(conversation_id, pid).await?
            && parent.role == "USER"
        {
            return Ok(Some(parent));
        }

        let mut res = self
            .db
            .query(
                r#"
                SELECT *, ->scoped_to->sources AS selected_sources
                FROM messages
                WHERE conversation = $conv AND role = 'USER' AND seq < $before_seq
                ORDER BY seq DESC
                LIMIT 1
                "#,
            )
            .bind(("conv", rid_str("conversations", conversation_id)))
            .bind(("before_seq", assistant_message.id))
            .await?
            .check()?;

        let rows: Vec<DbChatMessage> = res.take(0)?;
        rows.into_iter()
            .next()
            .map(ChatMessageRow::try_from)
            .transpose()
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

        let parent_rid = target.parent_id.map(|pid| rid_message(conversation_id, pid));
        let deactivate_clause = if parent_rid.is_some() {
            "UPDATE messages SET is_active = false WHERE conversation = $conv AND parent = $parent AND is_active = true RETURN NONE;"
        } else {
            "UPDATE messages SET is_active = false WHERE conversation = $conv AND parent IS NONE AND is_active = true RETURN NONE;"
        };

        let sql = format!(
            r#"
            BEGIN TRANSACTION;
            {deactivate_clause}
            LET $updated = (UPDATE ONLY $id SET is_active = true RETURN AFTER);
            COMMIT TRANSACTION;
            SELECT *, ->scoped_to->sources AS selected_sources FROM ONLY $updated;
            "#
        );

        let mut res = self
            .db
            .query(sql)
            .bind(("conv", rid_str("conversations", conversation_id)))
            .bind(("parent", parent_rid))
            .bind(("id", rid_message(conversation_id, message_id)))
            .await?
            .check()?;

        let last_idx = res.num_statements().saturating_sub(1);
        let updated: Option<DbChatMessage> = res.take(last_idx)?;
        updated.map(ChatMessageRow::try_from).transpose()
    }

    pub async fn delete_by_conversation_id(&self, conversation_id: &str) -> AppResult<()> {
        self.db
            .query("DELETE FROM messages WHERE conversation = $conv RETURN NONE")
            .bind(("conv", rid_str("conversations", conversation_id)))
            .await?
            .check()?;
        Ok(())
    }

    async fn find_all_ordered(&self, conversation_id: &str) -> AppResult<Vec<ChatMessageRow>> {
        // KeyRangeScan over named array record ID `[conversation, seq]`
        let mut res = self
            .db
            .query(
                "SELECT *, ->scoped_to->sources AS selected_sources FROM messages WHERE conversation = $conv ORDER BY seq ASC",
            )
            .bind(("conv", rid_str("conversations", conversation_id)))
            .await?
            .check()?;
        let rows: Vec<DbChatMessage> = res.take(0)?;
        rows.into_iter().map(ChatMessageRow::try_from).collect()
    }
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

fn build_citation_edges(cited_sources: &[CitedSource]) -> Vec<CitationEdgeInput> {
    let mut seen = HashSet::new();
    let mut edges = Vec::new();
    for (rank, c) in cited_sources.iter().enumerate() {
        let Ok(chunk_uuid) = Uuid::parse_str(c.id.trim()) else {
            continue;
        };
        let Ok(source_uuid) = Uuid::parse_str(c.document_id.trim()) else {
            continue;
        };
        if seen.insert(chunk_uuid) {
            edges.push(CitationEdgeInput {
                chunk: rid("source_chunks", chunk_uuid),
                source: rid("sources", source_uuid),
                rank: rank as i32,
            });
        }
    }
    edges
}
