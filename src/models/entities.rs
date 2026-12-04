use crate::db::{
    extract_message_seq, record_id_to_string, record_id_to_uuid, surreal_value_to_json_string,
};
use crate::error::AppError;
use crate::models::{AgentStep, CitedSource};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use surrealdb::types::{RecordId, SurrealValue, Value};
use uuid::Uuid;

// ======================== SurrealDB 4 Wire Records ========================

#[derive(Debug, Clone, SurrealValue)]
pub struct DbUser {
    pub id: RecordId,
    pub name: String,
    pub email: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbFolder {
    pub id: RecordId,
    pub user: RecordId,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbNotebook {
    pub id: RecordId,
    pub user: RecordId,
    pub folder: Option<RecordId>,
    pub icon: Option<String>,
    pub title: String,
    pub summary: Option<String>,
    pub summary_topics: Option<Vec<String>>,
    pub version: i64,
    pub last_activity_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

/// Deserialized from `SELECT * FROM notebooks ... FETCH user`.
#[derive(Debug, Clone, SurrealValue)]
pub struct DbNotebookWithUser {
    pub id: RecordId,
    pub user: DbUser,
    pub folder: Option<RecordId>,
    pub icon: Option<String>,
    pub title: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub last_activity_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbNoteGroup {
    pub id: RecordId,
    pub notebook: RecordId,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbNote {
    pub id: RecordId,
    pub notebook: RecordId,
    pub note_group: Option<RecordId>,
    pub title: String,
    pub content: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbSourceGroup {
    pub id: RecordId,
    pub notebook: RecordId,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbSource {
    pub id: RecordId,
    pub notebook: RecordId,
    pub source_group: Option<RecordId>,
    pub icon: Option<String>,
    pub title: String,
    pub content: String,
    pub is_converted_by_ai: bool,
    pub summary: Option<String>,
    pub status: String,
    pub source_type: Option<String>,
    pub link: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbSourceSummary {
    pub id: RecordId,
    pub notebook: RecordId,
    pub source_group: Option<RecordId>,
    pub icon: Option<String>,
    pub title: String,
    pub is_converted_by_ai: bool,
    pub link: Option<String>,
    pub status: String,
    pub source_type: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbSourceChunk {
    pub id: RecordId,
    pub source: RecordId,
    pub notebook: RecordId,
    pub chunk_index: i32,
    pub title: String,
    pub link: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbSourceJob {
    pub id: RecordId,
    pub source: Option<RecordId>,
    pub notebook: Option<RecordId>,
    pub job_type: String,
    pub status: String,
    pub result: Option<String>,
    pub error_message: Option<String>,
    pub storage_key: Option<String>,
    pub file_name: Option<String>,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbConversation {
    pub id: RecordId,
    pub notebook: RecordId,
    pub title: String,
    pub mode: String,
    pub status: String,
    pub has_unseen_reply: bool,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbCitedSource {
    pub id: String,
    pub document_id: String,
    pub title: String,
    pub text: String,
}

impl From<&CitedSource> for DbCitedSource {
    fn from(c: &CitedSource) -> Self {
        Self {
            id: c.id.clone(),
            document_id: c.document_id.clone(),
            title: c.title.clone(),
            text: c.text.clone(),
        }
    }
}

impl From<DbCitedSource> for CitedSource {
    fn from(c: DbCitedSource) -> Self {
        Self {
            id: c.id,
            document_id: c.document_id,
            title: c.title,
            text: c.text,
        }
    }
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbAgentStep {
    pub id: String,
    pub r#type: String,
    pub title: String,
    pub detail: Option<String>,
    pub rationale: Option<String>,
    pub result: Option<String>,
    pub sources: Option<Vec<String>>,
    pub status: String,
    pub duration_ms: Option<i64>,
}

impl From<&AgentStep> for DbAgentStep {
    fn from(s: &AgentStep) -> Self {
        Self {
            id: s.id.clone(),
            r#type: s.step_type.clone(),
            title: s.title.clone(),
            detail: s.detail.clone(),
            rationale: s.rationale.clone(),
            result: s.result.clone(),
            sources: s.sources.clone(),
            status: s.status.clone(),
            duration_ms: s.duration_ms,
        }
    }
}

impl From<DbAgentStep> for AgentStep {
    fn from(s: DbAgentStep) -> Self {
        Self {
            id: s.id,
            step_type: s.r#type,
            title: s.title,
            detail: s.detail,
            rationale: s.rationale,
            result: s.result,
            sources: s.sources,
            status: s.status,
            duration_ms: s.duration_ms,
        }
    }
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbChatMessage {
    pub id: RecordId,
    pub conversation: RecordId,
    pub seq: i64,
    pub parent: Option<RecordId>,
    pub is_active: bool,
    pub role: String,
    pub content: String,
    pub selected_sources: Option<Vec<RecordId>>,
    pub cited_sources: Vec<DbCitedSource>,
    pub thinking_steps: Vec<DbAgentStep>,
    pub thinking_duration_ms: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbGenerationJob {
    pub id: RecordId,
    pub notebook: RecordId,
    pub user: RecordId,
    pub job_type: String,
    pub title: String,
    pub has_custom_title: bool,
    pub status: String,
    pub options: Option<Value>,
    pub result: Option<Value>,
    pub error_message: Option<String>,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, SurrealValue)]
pub struct DbPracticeStats {
    pub flashcards_reviewed: i32,
    pub flashcards_known: i32,
    pub quiz_questions_answered: i32,
    pub quiz_questions_correct: i32,
    pub learning_turns_count: i32,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbTrackedConcept {
    pub name: String,
    pub mastery: String,
    pub seq: i64,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbLearningMemory {
    pub id: RecordId,
    pub notebook: RecordId,
    pub enabled: bool,
    pub proficiency_level: String,
    pub learning_goal: Option<String>,
    pub study_notes: Option<String>,
    pub stats: DbPracticeStats,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbAccessToken {
    pub id: RecordId,
    pub user: RecordId,
    pub session_id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbEmailAuthCode {
    pub id: RecordId,
    pub email: String,
    pub code_hash: String,
    pub expires_at: DateTime<Utc>,
    pub attempts: i32,
}

#[derive(Debug, Clone, SurrealValue)]
pub struct DbEmailVerification {
    pub id: RecordId,
    pub email: String,
    pub expires_at: DateTime<Utc>,
}

// ======================== Domain Row Models ========================

#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbUser> for UserRow {
    type Error = AppError;

    fn try_from(r: DbUser) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            name: r.name,
            email: r.email,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct FolderRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbFolder> for FolderRow {
    type Error = AppError;

    fn try_from(r: DbFolder) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            user_id: record_id_to_uuid(&r.user)?,
            title: r.title,
            color: r.color,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct NotebookRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub folder_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub summary: Option<String>,
    pub summary_topics: Option<Vec<String>>,
    pub version: i64,
    pub last_activity_at: Option<DateTime<Utc>>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbNotebook> for NotebookRow {
    type Error = AppError;

    fn try_from(r: DbNotebook) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            user_id: record_id_to_uuid(&r.user)?,
            folder_id: r.folder.as_ref().map(record_id_to_uuid).transpose()?,
            icon: r.icon,
            title: r.title,
            summary: r.summary,
            summary_topics: r.summary_topics,
            version: r.version,
            last_activity_at: r.last_activity_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct NotebookWithUserRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub user_name: String,
    pub user_email: String,
    pub user_created_at: Option<DateTime<Utc>>,
    pub user_updated_at: Option<DateTime<Utc>>,
    pub folder_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub last_activity_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbNotebookWithUser> for NotebookWithUserRow {
    type Error = AppError;

    fn try_from(r: DbNotebookWithUser) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            user_id: record_id_to_uuid(&r.user.id)?,
            user_name: r.user.name,
            user_email: r.user.email,
            user_created_at: r.user.created_at,
            user_updated_at: r.user.updated_at,
            folder_id: r.folder.as_ref().map(record_id_to_uuid).transpose()?,
            icon: r.icon,
            title: r.title,
            created_at: r.created_at,
            updated_at: r.updated_at,
            last_activity_at: r.last_activity_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct NoteGroupRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbNoteGroup> for NoteGroupRow {
    type Error = AppError;

    fn try_from(r: DbNoteGroup) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            title: r.title,
            color: r.color,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct NoteRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub note_group_id: Option<Uuid>,
    pub title: String,
    pub content: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbNote> for NoteRow {
    type Error = AppError;

    fn try_from(r: DbNote) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            note_group_id: r.note_group.as_ref().map(record_id_to_uuid).transpose()?,
            title: r.title,
            content: r.content,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceGroupRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbSourceGroup> for SourceGroupRow {
    type Error = AppError;

    fn try_from(r: DbSourceGroup) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            title: r.title,
            color: r.color,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub source_group_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub content: String,
    pub is_converted_by_ai: bool,
    pub summary: Option<String>,
    pub status: String,
    pub r#type: Option<String>,
    pub link: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbSource> for SourceRow {
    type Error = AppError;

    fn try_from(r: DbSource) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            source_group_id: r.source_group.as_ref().map(record_id_to_uuid).transpose()?,
            icon: r.icon,
            title: r.title,
            content: r.content,
            is_converted_by_ai: r.is_converted_by_ai,
            summary: r.summary,
            status: r.status,
            r#type: r.source_type,
            link: r.link,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceSummaryRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub source_group_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub is_converted_by_ai: bool,
    pub link: Option<String>,
    pub status: String,
    pub r#type: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbSourceSummary> for SourceSummaryRow {
    type Error = AppError;

    fn try_from(r: DbSourceSummary) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            source_group_id: r.source_group.as_ref().map(record_id_to_uuid).transpose()?,
            icon: r.icon,
            title: r.title,
            is_converted_by_ai: r.is_converted_by_ai,
            link: r.link,
            status: r.status,
            r#type: r.source_type,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceChunkRow {
    pub id: Uuid,
    pub source_id: Uuid,
    pub notebook_id: Uuid,
    pub chunk_index: i32,
    pub title: String,
    pub link: Option<String>,
    pub content: String,
}

impl TryFrom<DbSourceChunk> for SourceChunkRow {
    type Error = AppError;

    fn try_from(r: DbSourceChunk) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            source_id: record_id_to_uuid(&r.source)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            chunk_index: r.chunk_index,
            title: r.title,
            link: r.link,
            content: r.content,
        })
    }
}

#[derive(Debug, Clone)]
pub struct SourceJobRow {
    pub id: Uuid,
    pub source_id: Option<Uuid>,
    pub notebook_id: Option<Uuid>,
    pub r#type: String,
    pub status: String,
    pub result: Option<String>,
    pub error_message: Option<String>,
    pub storage_key: Option<String>,
    pub file_name: Option<String>,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbSourceJob> for SourceJobRow {
    type Error = AppError;

    fn try_from(r: DbSourceJob) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            source_id: r.source.as_ref().map(record_id_to_uuid).transpose()?,
            notebook_id: r.notebook.as_ref().map(record_id_to_uuid).transpose()?,
            r#type: r.job_type,
            status: r.status,
            result: r.result,
            error_message: r.error_message,
            storage_key: r.storage_key,
            file_name: r.file_name,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            completed_at: r.completed_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ConversationRow {
    pub id: String,
    pub notebook_id: Uuid,
    pub title: String,
    pub mode: String,
    pub status: String,
    pub has_unseen_reply: bool,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbConversation> for ConversationRow {
    type Error = AppError;

    fn try_from(r: DbConversation) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_string(&r.id),
            notebook_id: record_id_to_uuid(&r.notebook)?,
            title: r.title,
            mode: r.mode,
            status: r.status,
            has_unseen_reply: r.has_unseen_reply,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct ChatMessageRow {
    pub id: i64,
    pub conversation_id: String,
    pub parent_id: Option<i64>,
    pub is_active: bool,
    pub role: String,
    pub content: String,
    pub selected_source_ids: Vec<Uuid>,
    pub cited_sources: Vec<CitedSource>,
    pub thinking_steps: Vec<AgentStep>,
    pub thinking_duration_ms: Option<i64>,
    pub created_at: DateTime<Utc>,
}

impl TryFrom<DbChatMessage> for ChatMessageRow {
    type Error = AppError;

    fn try_from(r: DbChatMessage) -> Result<Self, Self::Error> {
        let selected_source_ids = r
            .selected_sources
            .unwrap_or_default()
            .iter()
            .filter_map(|rid| record_id_to_uuid(rid).ok())
            .collect();

        Ok(Self {
            id: r.seq,
            conversation_id: record_id_to_string(&r.conversation),
            parent_id: r.parent.as_ref().map(extract_message_seq).transpose()?,
            is_active: r.is_active,
            role: r.role,
            content: r.content,
            selected_source_ids,
            cited_sources: r.cited_sources.into_iter().map(CitedSource::from).collect(),
            thinking_steps: r.thinking_steps.into_iter().map(AgentStep::from).collect(),
            thinking_duration_ms: r.thinking_duration_ms,
            created_at: r.created_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct GenerationJobRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub user_id: Uuid,
    pub r#type: String,
    pub title: String,
    pub has_custom_title: bool,
    pub status: String,
    pub options: Option<String>,
    pub result: Option<String>,
    pub error_message: Option<String>,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

impl TryFrom<DbGenerationJob> for GenerationJobRow {
    type Error = AppError;

    fn try_from(r: DbGenerationJob) -> Result<Self, Self::Error> {
        Ok(Self {
            id: record_id_to_uuid(&r.id)?,
            notebook_id: record_id_to_uuid(&r.notebook)?,
            user_id: record_id_to_uuid(&r.user)?,
            r#type: r.job_type,
            title: r.title,
            has_custom_title: r.has_custom_title,
            status: r.status,
            options: r.options.and_then(surreal_value_to_json_string),
            result: r.result.and_then(surreal_value_to_json_string),
            error_message: r.error_message,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            completed_at: r.completed_at,
        })
    }
}

#[derive(Debug, Clone)]
pub struct LearningMemoryRow {
    pub notebook_id: Uuid,
    pub enabled: bool,
    pub proficiency_level: String,
    pub learning_goal: Option<String>,
    pub mastered_concepts: Vec<String>,
    pub struggling_concepts: Vec<String>,
    pub study_notes: Option<String>,
    pub flashcards_reviewed: i32,
    pub flashcards_known: i32,
    pub quiz_questions_answered: i32,
    pub quiz_questions_correct: i32,
    pub learning_turns_count: i32,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl LearningMemoryRow {
    pub fn from_db(r: DbLearningMemory, concepts: Vec<DbTrackedConcept>) -> Result<Self, AppError> {
        let mut mastered_concepts = Vec::new();
        let mut struggling_concepts = Vec::new();
        for c in concepts {
            if c.mastery == "MASTERED" {
                mastered_concepts.push(c.name);
            } else if c.mastery == "STRUGGLING" {
                struggling_concepts.push(c.name);
            }
        }
        Ok(Self {
            notebook_id: record_id_to_uuid(&r.notebook)?,
            enabled: r.enabled,
            proficiency_level: r.proficiency_level,
            learning_goal: r.learning_goal,
            mastered_concepts,
            struggling_concepts,
            study_notes: r.study_notes,
            flashcards_reviewed: r.stats.flashcards_reviewed,
            flashcards_known: r.stats.flashcards_known,
            quiz_questions_answered: r.stats.quiz_questions_answered,
            quiz_questions_correct: r.stats.quiz_questions_correct,
            learning_turns_count: r.stats.learning_turns_count,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
    }
}

/// SurrealDB-persisted opaque access token record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessTokenRecord {
    /// Hashed token in SurrealDB; raw token only when returned directly from `create_token`.
    pub token: String,
    pub user_id: Uuid,
    pub session_id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
}

impl TryFrom<DbAccessToken> for AccessTokenRecord {
    type Error = AppError;

    fn try_from(r: DbAccessToken) -> Result<Self, Self::Error> {
        Ok(Self {
            token: record_id_to_string(&r.id),
            user_id: record_id_to_uuid(&r.user)?,
            session_id: r.session_id,
            created_at: r.created_at,
            expires_at: r.expires_at,
            user_agent: r.user_agent,
            ip_address: r.ip_address,
        })
    }
}

/// SurrealDB-persisted email OTP record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailAuthCodeRecord {
    pub email: String,
    pub code_hash: String,
    pub expires_at: DateTime<Utc>,
    pub attempts: i32,
}

impl From<DbEmailAuthCode> for EmailAuthCodeRecord {
    fn from(r: DbEmailAuthCode) -> Self {
        Self {
            email: r.email,
            code_hash: r.code_hash,
            expires_at: r.expires_at,
            attempts: r.attempts,
        }
    }
}

/// SurrealDB-persisted new-user registration verification token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailVerificationRecord {
    pub token: String,
    pub email: String,
    pub expires_at: DateTime<Utc>,
}

impl From<DbEmailVerification> for EmailVerificationRecord {
    fn from(r: DbEmailVerification) -> Self {
        Self {
            token: record_id_to_string(&r.id),
            email: r.email,
            expires_at: r.expires_at,
        }
    }
}
