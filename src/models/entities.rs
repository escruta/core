use chrono::{DateTime, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Clone, FromRow)]
pub struct UserRow {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct FolderRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct NotebookRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub folder_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub summary: Option<String>,
    pub summary_topics: Option<String>,
    pub version: i64,
    pub last_activity_at: Option<NaiveDateTime>,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct NotebookWithUserRow {
    pub id: Uuid,
    pub user_id: Uuid,
    pub user_name: String,
    pub user_email: String,
    pub user_created_at: Option<NaiveDateTime>,
    pub user_updated_at: Option<NaiveDateTime>,
    pub folder_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
    pub last_activity_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct NoteGroupRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct NoteRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub note_group_id: Option<Uuid>,
    pub title: String,
    pub content: Option<String>,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct SourceGroupRow {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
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
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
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
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct SourceChunkRow {
    pub id: Uuid,
    pub source_id: Uuid,
    pub notebook_id: Uuid,
    pub chunk_index: i32,
    pub title: String,
    pub link: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct SourceJobRow {
    pub id: Uuid,
    pub source_id: Option<Uuid>,
    pub notebook_id: Option<Uuid>,
    pub r#type: String,
    pub status: String,
    pub result: Option<String>,
    pub error_message: Option<String>,
    pub file_path: Option<String>,
    pub file_name: Option<String>,
    pub version: i64,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ConversationRow {
    pub id: String,
    pub notebook_id: Uuid,
    pub title: String,
    pub mode: String,
    pub status: String,
    pub has_unseen_reply: bool,
    pub version: i64,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ChatMessageRow {
    pub id: i64,
    pub conversation_id: String,
    pub parent_id: Option<i64>,
    pub is_active: bool,
    pub role: String,
    pub content: String,
    pub selected_source_ids: Option<String>,
    pub cited_sources: Option<String>,
    pub thinking_steps: Option<String>,
    pub thinking_duration_ms: Option<i64>,
    pub created_at: NaiveDateTime,
}

#[derive(Debug, Clone, FromRow)]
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

#[derive(Debug, Clone, FromRow)]
pub struct LearningMemoryRow {
    pub notebook_id: Uuid,
    pub enabled: bool,
    pub proficiency_level: String,
    pub learning_goal: Option<String>,
    pub mastered_concepts: Option<String>,
    pub struggling_concepts: Option<String>,
    pub study_notes: Option<String>,
    pub flashcards_reviewed: i32,
    pub flashcards_known: i32,
    pub quiz_questions_answered: i32,
    pub quiz_questions_correct: i32,
    pub learning_turns_count: i32,
    pub version: i64,
    pub created_at: Option<NaiveDateTime>,
    pub updated_at: Option<NaiveDateTime>,
}

/// Redis-persisted opaque access token record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessTokenRecord {
    /// Hashed token in Redis; raw token only when returned directly from `create_token`.
    pub token: String,
    pub user_id: Uuid,
    pub session_id: String,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
}

/// Redis-persisted email OTP record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailAuthCodeRecord {
    pub email: String,
    pub code_hash: String,
    pub expires_at: DateTime<Utc>,
    pub attempts: i32,
}

/// Redis-persisted new-user registration verification token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailVerificationRecord {
    pub token: String,
    pub email: String,
    pub expires_at: DateTime<Utc>,
}

pub fn naive_to_utc(dt: Option<NaiveDateTime>) -> Option<DateTime<Utc>> {
    dt.map(|d| d.and_utc())
}
