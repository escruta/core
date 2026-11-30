use crate::error::AppError;
use crate::models::entities::*;
use crate::models::enums::*;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

// ======================== Auth & User DTOs ========================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessTokenResponse {
    pub token: String,
    pub expires_in: i64,
}

impl AccessTokenResponse {
    pub fn from_record(record: &AccessTokenRecord) -> Self {
        let now_ms = Utc::now().timestamp_millis();
        let exp_ms = record.expires_at.timestamp_millis();
        Self {
            token: record.token.clone(),
            expires_in: exp_ms - now_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BasicUser {
    pub id: Uuid,
    pub name: String,
    pub email: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&UserRow> for BasicUser {
    fn from(u: &UserRow) -> Self {
        Self {
            id: u.id,
            name: u.name.clone(),
            email: u.email.clone(),
            created_at: naive_to_utc(u.created_at),
            updated_at: naive_to_utc(u.updated_at),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestEmailCodeRequest {
    pub email: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyEmailCodeRequest {
    pub email: String,
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyEmailCodeResponse {
    pub new_user: bool,
    pub session: Option<AccessTokenResponse>,
    pub verification_token: Option<String>,
    pub user: Option<BasicUser>,
}

impl VerifyEmailCodeResponse {
    pub fn existing_user(session: AccessTokenResponse, user: BasicUser) -> Self {
        Self {
            new_user: false,
            session: Some(session),
            verification_token: None,
            user: Some(user),
        }
    }

    pub fn new_user(verification_token: String) -> Self {
        Self {
            new_user: true,
            session: None,
            verification_token: Some(verification_token),
            user: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteRegistrationRequest {
    pub email: String,
    pub verification_token: String,
    pub name: String,
}

// ======================== Session DTOs ========================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResponseDTO {
    pub session_id: String,
    pub user_agent: Option<String>,
    pub ip_address: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub current: bool,
}

// ======================== Folder DTOs ========================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderCreationDTO {
    pub title: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderUpdateDTO {
    pub title: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderResponseDTO {
    pub id: Uuid,
    pub user_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&FolderRow> for FolderResponseDTO {
    fn from(f: &FolderRow) -> Self {
        Self {
            id: f.id,
            user_id: f.user_id,
            title: f.title.clone(),
            color: f.color.clone(),
            created_at: naive_to_utc(f.created_at),
            updated_at: naive_to_utc(f.updated_at),
        }
    }
}

// ======================== Notebook DTOs ========================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookCreationDTO {
    pub icon: Option<String>,
    pub title: String,
    pub folder_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookUpdateDTO {
    pub id: String,
    pub icon: Option<String>,
    pub title: Option<String>,
    pub folder_id: Option<Uuid>,
    pub remove_folder: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookResponseDTO {
    pub id: Uuid,
    pub user: BasicUser,
    pub icon: Option<String>,
    pub title: String,
    pub folder_id: Option<Uuid>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub last_activity_at: Option<DateTime<Utc>>,
}

impl From<&NotebookWithUserRow> for NotebookResponseDTO {
    fn from(r: &NotebookWithUserRow) -> Self {
        Self {
            id: r.id,
            user: BasicUser {
                id: r.user_id,
                name: r.user_name.clone(),
                email: r.user_email.clone(),
                created_at: naive_to_utc(r.user_created_at),
                updated_at: naive_to_utc(r.user_updated_at),
            },
            icon: r.icon.clone(),
            title: r.title.clone(),
            folder_id: r.folder_id,
            created_at: naive_to_utc(r.created_at),
            updated_at: naive_to_utc(r.updated_at),
            last_activity_at: naive_to_utc(r.last_activity_at),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookWithDetailsDTO {
    pub id: Uuid,
    pub user: BasicUser,
    pub icon: Option<String>,
    pub title: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub last_activity_at: Option<DateTime<Utc>>,
    pub notes: Vec<NoteResponseDTO>,
    pub sources: Vec<SourceResponseDTO>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebooksPageResponse {
    pub notebooks: Vec<NotebookResponseDTO>,
    pub total: i64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotebookSummaryDTO {
    pub summary: String,
    #[serde(default)]
    pub topics: Vec<String>,
}

// ======================== Note & NoteGroup DTOs ========================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteCreationDTO {
    pub notebook_id: Uuid,
    pub title: String,
    pub content: Option<String>,
    pub group_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteUpdateDTO {
    pub id: String,
    pub title: Option<String>,
    pub content: Option<String>,
    pub group_id: Option<Uuid>,
    pub remove_group: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteResponseDTO {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub group_id: Option<Uuid>,
    pub title: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&NoteRow> for NoteResponseDTO {
    fn from(n: &NoteRow) -> Self {
        Self {
            id: n.id,
            notebook_id: n.notebook_id,
            group_id: n.note_group_id,
            title: n.title.clone(),
            created_at: naive_to_utc(n.created_at),
            updated_at: naive_to_utc(n.updated_at),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteWithContentDTO {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub group_id: Option<Uuid>,
    pub title: String,
    pub content: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&NoteRow> for NoteWithContentDTO {
    fn from(n: &NoteRow) -> Self {
        Self {
            id: n.id,
            notebook_id: n.notebook_id,
            group_id: n.note_group_id,
            title: n.title.clone(),
            content: n.content.clone(),
            created_at: naive_to_utc(n.created_at),
            updated_at: naive_to_utc(n.updated_at),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteGroupCreationDTO {
    pub title: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteGroupUpdateDTO {
    pub title: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteGroupResponseDTO {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&NoteGroupRow> for NoteGroupResponseDTO {
    fn from(g: &NoteGroupRow) -> Self {
        Self {
            id: g.id,
            notebook_id: g.notebook_id,
            title: g.title.clone(),
            color: g.color.clone(),
            created_at: naive_to_utc(g.created_at),
            updated_at: naive_to_utc(g.updated_at),
        }
    }
}

// ======================== Source & SourceGroup DTOs ========================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCreationDTO {
    pub link: String,
    pub group_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceFileCreationDTO {
    pub icon: Option<String>,
    pub title: String,
    pub group_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceTextCreationDTO {
    pub icon: Option<String>,
    pub title: String,
    pub content: String,
    pub group_id: Option<Uuid>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceUpdateDTO {
    pub id: String,
    pub icon: Option<String>,
    pub title: Option<String>,
    pub group_id: Option<Uuid>,
    pub remove_group: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceResponseDTO {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub group_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub is_converted_by_ai: bool,
    pub link: Option<String>,
    pub status: SourceStatus,
    #[serde(rename = "type")]
    pub source_type: Option<SourceType>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&SourceSummaryRow> for SourceResponseDTO {
    fn from(s: &SourceSummaryRow) -> Self {
        Self {
            id: s.id,
            notebook_id: s.notebook_id,
            group_id: s.source_group_id,
            icon: s.icon.clone(),
            title: s.title.clone(),
            is_converted_by_ai: s.is_converted_by_ai,
            link: s.link.clone(),
            status: SourceStatus::from_db_str(&s.status),
            source_type: s.r#type.as_deref().and_then(SourceType::from_db_str),
            created_at: naive_to_utc(s.created_at),
            updated_at: naive_to_utc(s.updated_at),
        }
    }
}

impl From<&SourceRow> for SourceResponseDTO {
    fn from(s: &SourceRow) -> Self {
        Self {
            id: s.id,
            notebook_id: s.notebook_id,
            group_id: s.source_group_id,
            icon: s.icon.clone(),
            title: s.title.clone(),
            is_converted_by_ai: s.is_converted_by_ai,
            link: s.link.clone(),
            status: SourceStatus::from_db_str(&s.status),
            source_type: s.r#type.as_deref().and_then(SourceType::from_db_str),
            created_at: naive_to_utc(s.created_at),
            updated_at: naive_to_utc(s.updated_at),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceWithContentDTO {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub group_id: Option<Uuid>,
    pub icon: Option<String>,
    pub title: String,
    pub content: String,
    pub is_converted_by_ai: bool,
    pub summary: Option<String>,
    pub link: Option<String>,
    pub status: SourceStatus,
    #[serde(rename = "type")]
    pub source_type: Option<SourceType>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&SourceRow> for SourceWithContentDTO {
    fn from(s: &SourceRow) -> Self {
        Self {
            id: s.id,
            notebook_id: s.notebook_id,
            group_id: s.source_group_id,
            icon: s.icon.clone(),
            title: s.title.clone(),
            content: s.content.clone(),
            is_converted_by_ai: s.is_converted_by_ai,
            summary: s.summary.clone(),
            link: s.link.clone(),
            status: SourceStatus::from_db_str(&s.status),
            source_type: s.r#type.as_deref().and_then(SourceType::from_db_str),
            created_at: naive_to_utc(s.created_at),
            updated_at: naive_to_utc(s.updated_at),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceGroupCreationDTO {
    pub title: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceGroupUpdateDTO {
    pub title: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceGroupResponseDTO {
    pub id: Uuid,
    pub notebook_id: Uuid,
    pub title: String,
    pub color: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&SourceGroupRow> for SourceGroupResponseDTO {
    fn from(g: &SourceGroupRow) -> Self {
        Self {
            id: g.id,
            notebook_id: g.notebook_id,
            title: g.title.clone(),
            color: g.color.clone(),
            created_at: naive_to_utc(g.created_at),
            updated_at: naive_to_utc(g.updated_at),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryResponse {
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtractorResponse {
    pub title: Option<String>,
    pub content: Option<String>,
}

// ======================== Search DTOs ========================

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    pub query: String,
    pub max_results: i32,
    pub notebook_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResult {
    pub title: String,
    pub link: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchResponse {
    pub results: Vec<SearchResult>,
}

// ======================== Chat & Conversation DTOs ========================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStep {
    pub id: String,
    #[serde(rename = "type")]
    pub step_type: String,
    pub title: String,
    pub detail: Option<String>,
    pub rationale: Option<String>,
    pub result: Option<String>,
    pub sources: Option<Vec<String>>,
    pub status: String,
    pub duration_ms: Option<i64>,
}

impl AgentStep {
    pub fn running(
        id: String,
        step_type: impl Into<String>,
        title: impl Into<String>,
        detail: Option<String>,
        rationale: Option<String>,
    ) -> Self {
        Self {
            id,
            step_type: step_type.into(),
            title: title.into(),
            detail,
            rationale,
            result: None,
            sources: None,
            status: "running".to_string(),
            duration_ms: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn done(
        id: String,
        step_type: impl Into<String>,
        title: impl Into<String>,
        detail: Option<String>,
        rationale: Option<String>,
        result: Option<String>,
        sources: Option<Vec<String>>,
        duration_ms: Option<i64>,
    ) -> Self {
        Self {
            id,
            step_type: step_type.into(),
            title: title.into(),
            detail,
            rationale,
            result,
            sources,
            status: "done".to_string(),
            duration_ms,
        }
    }

    pub fn with_detail(&self, new_detail: Option<String>) -> Self {
        let mut copy = self.clone();
        copy.detail = new_detail;
        copy
    }

    pub fn complete(
        &self,
        new_result: Option<String>,
        new_sources: Option<Vec<String>>,
        new_duration_ms: Option<i64>,
    ) -> Self {
        let mut copy = self.clone();
        copy.result = new_result;
        copy.sources = new_sources;
        copy.status = "done".to_string();
        copy.duration_ms = new_duration_ms;
        copy
    }

    pub fn fail(&self, error_message: Option<String>, new_duration_ms: Option<i64>) -> Self {
        let mut copy = self.clone();
        copy.result = error_message;
        copy.status = "error".to_string();
        copy.duration_ms = new_duration_ms;
        copy
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CitedSource {
    pub id: String,
    pub document_id: String,
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatReplyMessage {
    pub content: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub cited_sources: Vec<CitedSource>,
    pub thinking_steps: Vec<AgentStep>,
    pub thinking_duration_ms: i64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatRequest {
    pub user_input: String,
    pub conversation_id: Option<String>,
    pub selected_source_ids: Option<Vec<Uuid>>,
    pub mode: Option<ChatMode>,
    pub response_detail: Option<String>,
    pub custom_instructions: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditMessageRequest {
    pub user_input: String,
    pub selected_source_ids: Option<Vec<Uuid>>,
    pub mode: Option<ChatMode>,
    pub response_detail: Option<String>,
    pub custom_instructions: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegenerateMessageRequest {
    pub selected_source_ids: Option<Vec<Uuid>>,
    pub mode: Option<ChatMode>,
    pub response_detail: Option<String>,
    pub custom_instructions: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExampleQuestions {
    #[serde(default)]
    pub questions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationResponse {
    pub id: String,
    pub title: String,
    pub mode: ChatMode,
    pub status: ConversationStatus,
    pub has_unseen_reply: bool,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

impl From<&ConversationRow> for ConversationResponse {
    fn from(c: &ConversationRow) -> Self {
        Self {
            id: c.id.clone(),
            title: c.title.clone(),
            mode: ChatMode::from_db_str(&c.mode),
            status: ConversationStatus::from_db_str(&c.status),
            has_unseen_reply: c.has_unseen_reply,
            created_at: naive_to_utc(c.created_at),
            updated_at: naive_to_utc(c.updated_at),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationUpdateDTO {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationsPageResponse {
    pub conversations: Vec<ConversationResponse>,
    pub total: i64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageResponse {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub sibling_ids: Vec<i64>,
    pub content: String,
    #[serde(rename = "type")]
    pub message_type: String,
    pub cited_sources: Vec<CitedSource>,
    pub selected_sources_count: usize,
    pub thinking_steps: Vec<AgentStep>,
    pub thinking_duration_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationMessagesResponse {
    pub conversation_id: String,
    pub mode: ChatMode,
    pub status: ConversationStatus,
    pub has_unseen_reply: bool,
    pub messages: Vec<MessageResponse>,
}

// ======================== Learning Memory DTOs ========================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PracticeStats {
    pub flashcards_reviewed: i32,
    pub flashcards_known: i32,
    pub quiz_questions_answered: i32,
    pub quiz_questions_correct: i32,
    pub learning_turns_count: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningMemoryDTO {
    pub notebook_id: Uuid,
    pub enabled: bool,
    pub proficiency_level: ProficiencyLevel,
    pub learning_goal: Option<String>,
    pub mastered_concepts: Vec<String>,
    pub struggling_concepts: Vec<String>,
    pub study_notes: Option<String>,
    pub stats: PracticeStats,
    pub updated_at: Option<DateTime<Utc>>,
}

impl LearningMemoryDTO {
    pub fn empty(notebook_id: Uuid) -> Self {
        Self {
            notebook_id,
            enabled: true,
            proficiency_level: ProficiencyLevel::Auto,
            learning_goal: None,
            mastered_concepts: Vec::new(),
            struggling_concepts: Vec::new(),
            study_notes: None,
            stats: PracticeStats {
                flashcards_reviewed: 0,
                flashcards_known: 0,
                quiz_questions_answered: 0,
                quiz_questions_correct: 0,
                learning_turns_count: 0,
            },
            updated_at: None,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningMemoryUpdateDTO {
    pub enabled: Option<bool>,
    pub proficiency_level: Option<ProficiencyLevel>,
    pub learning_goal: Option<String>,
    pub mastered_concepts: Option<Vec<String>>,
    pub struggling_concepts: Option<Vec<String>>,
    pub study_notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearningSignalRequest {
    pub source: SignalSource,
    pub outcome: SignalOutcome,
    pub topic: String,
    pub detail: Option<String>,
}

// ======================== Tools Generation DTOs ========================

pub const VALID_QUESTION_TYPES: &[&str] = &["multiple_choice", "true_false", "short_answer"];
pub const VALID_STUDY_GUIDE_SECTIONS: &[&str] = &[
    "keyConcepts",
    "importantDetails",
    "connections",
    "reviewQuestions",
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationOptions {
    pub difficulty: Option<Difficulty>,
    pub detail_level: Option<DetailLevel>,
    pub item_count: Option<i32>,
    pub max_depth: Option<i32>,
    pub branch_count: Option<i32>,
    pub question_types: Option<Vec<String>>,
    pub sections: Option<Vec<String>>,
    pub focus_topic: Option<String>,
    pub selected_source_ids: Option<Vec<Uuid>>,
    pub source_count: Option<i32>,
}

impl GenerationOptions {
    pub fn normalize_for(
        job_type: JobType,
        raw: Option<&GenerationOptions>,
        ready_notebook_source_ids: &[Uuid],
    ) -> Result<Self, AppError> {
        let difficulty = raw.and_then(|r| r.difficulty).unwrap_or(Difficulty::Medium);
        let detail_level = raw
            .and_then(|r| r.detail_level)
            .unwrap_or(DetailLevel::Standard);

        let focus_topic = raw
            .and_then(|r| r.focus_topic.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| truncate_chars(s, 500));

        let mut selected_ids: Option<Vec<Uuid>> = None;
        let mut resolved_source_count = ready_notebook_source_ids.len() as i32;

        if let Some(requested) = raw
            .and_then(|r| r.selected_source_ids.as_ref())
            .filter(|v| !v.is_empty())
        {
            let allowed: HashSet<Uuid> = ready_notebook_source_ids.iter().copied().collect();
            let mut seen = HashSet::new();
            let filtered: Vec<Uuid> = requested
                .iter()
                .copied()
                .filter(|id| allowed.contains(id) && seen.insert(*id))
                .collect();

            if filtered.is_empty() && !allowed.is_empty() {
                return Err(AppError::status(
                    axum::http::StatusCode::BAD_REQUEST,
                    "None of the selected sources are ready",
                ));
            }
            resolved_source_count = filtered.len() as i32;
            if filtered.len() < ready_notebook_source_ids.len() {
                selected_ids = Some(filtered);
            }
        }

        Ok(match job_type {
            JobType::MindMap => {
                let default_branches = match detail_level {
                    DetailLevel::Concise => 4,
                    DetailLevel::Standard => 6,
                    DetailLevel::Detailed => 8,
                };
                let branches = raw
                    .and_then(|r| r.branch_count)
                    .map(|v| v.clamp(3, 10))
                    .unwrap_or(default_branches);
                let depth = raw
                    .and_then(|r| r.max_depth)
                    .map(|v| v.clamp(2, 4))
                    .unwrap_or(3);
                Self {
                    difficulty: Some(difficulty),
                    detail_level: Some(detail_level),
                    item_count: None,
                    max_depth: Some(depth),
                    branch_count: Some(branches),
                    question_types: None,
                    sections: None,
                    focus_topic,
                    selected_source_ids: selected_ids,
                    source_count: Some(resolved_source_count),
                }
            }
            JobType::StudyGuide => {
                let normalized_sections = filter_valid_list(
                    raw.and_then(|r| r.sections.as_deref()),
                    VALID_STUDY_GUIDE_SECTIONS,
                );
                Self {
                    difficulty: Some(difficulty),
                    detail_level: Some(detail_level),
                    item_count: None,
                    max_depth: None,
                    branch_count: None,
                    question_types: None,
                    sections: Some(normalized_sections),
                    focus_topic,
                    selected_source_ids: selected_ids,
                    source_count: Some(resolved_source_count),
                }
            }
            JobType::Flashcards => {
                let count = raw
                    .and_then(|r| r.item_count)
                    .map(|v| v.clamp(5, 30))
                    .unwrap_or(15);
                Self {
                    difficulty: Some(difficulty),
                    detail_level: Some(detail_level),
                    item_count: Some(count),
                    max_depth: None,
                    branch_count: None,
                    question_types: None,
                    sections: None,
                    focus_topic,
                    selected_source_ids: selected_ids,
                    source_count: Some(resolved_source_count),
                }
            }
            JobType::Questionnaire => {
                let count = raw
                    .and_then(|r| r.item_count)
                    .map(|v| v.clamp(3, 25))
                    .unwrap_or(10);
                let types = filter_valid_list(
                    raw.and_then(|r| r.question_types.as_deref()),
                    VALID_QUESTION_TYPES,
                );
                Self {
                    difficulty: Some(difficulty),
                    detail_level: Some(detail_level),
                    item_count: Some(count),
                    max_depth: None,
                    branch_count: None,
                    question_types: Some(types),
                    sections: None,
                    focus_topic,
                    selected_source_ids: selected_ids,
                    source_count: Some(resolved_source_count),
                }
            }
        })
    }
}

fn filter_valid_list(input: Option<&[String]>, allowed_ordered: &[&str]) -> Vec<String> {
    let Some(items) = input.filter(|i| !i.is_empty()) else {
        return allowed_ordered.iter().map(|s| (*s).to_string()).collect();
    };
    let requested: HashSet<&str> = items.iter().map(String::as_str).collect();
    let valid: Vec<String> = allowed_ordered
        .iter()
        .filter(|a| requested.contains(**a))
        .map(|s| (*s).to_string())
        .collect();
    if valid.is_empty() {
        allowed_ordered.iter().map(|s| (*s).to_string()).collect()
    } else {
        valid
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationRequest {
    #[serde(rename = "type")]
    pub job_type: JobType,
    pub title: Option<String>,
    pub options: Option<GenerationOptions>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationJobUpdateDTO {
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationJobResponse {
    pub id: Uuid,
    pub notebook_id: Uuid,
    #[serde(rename = "type")]
    pub job_type: JobType,
    pub title: String,
    pub status: JobStatus,
    pub options: Option<GenerationOptions>,
    pub result: Option<String>,
    pub error_message: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
}

impl GenerationJobResponse {
    pub fn from_row(job: &GenerationJobRow, parsed_options: Option<GenerationOptions>) -> Self {
        Self {
            id: job.id,
            notebook_id: job.notebook_id,
            job_type: JobType::from_db_str(&job.r#type).unwrap_or(JobType::StudyGuide),
            title: job.title.clone(),
            status: JobStatus::from_db_str(&job.status),
            options: parsed_options,
            result: job.result.clone(),
            error_message: job.error_message.clone(),
            created_at: job.created_at,
            updated_at: job.updated_at,
            completed_at: job.completed_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobStartedResponse {
    pub job_id: Uuid,
    pub message: String,
    pub job: Option<GenerationJobResponse>,
}

impl JobStartedResponse {
    pub fn simple(job_id: Uuid, message: impl Into<String>) -> Self {
        Self {
            job_id,
            message: message.into(),
            job: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MindMapBranch {
    pub label: String,
    pub description: Option<String>,
    #[serde(default)]
    pub children: Vec<MindMapBranch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MindMapResponse {
    pub central: String,
    pub description: Option<String>,
    #[serde(default)]
    pub branches: Vec<MindMapBranch>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyConcept {
    pub term: String,
    pub definition: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudyGuideResponse {
    pub title: String,
    #[serde(default)]
    pub overview: String,
    #[serde(default)]
    pub key_concepts: Vec<KeyConcept>,
    #[serde(default)]
    pub important_details: Vec<String>,
    #[serde(default)]
    pub connections: Vec<String>,
    #[serde(default)]
    pub review_questions: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Flashcard {
    pub front: String,
    pub back: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashcardsResponse {
    pub title: String,
    #[serde(default)]
    pub flashcards: Vec<Flashcard>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    #[serde(rename = "type")]
    pub question_type: String,
    pub question: String,
    pub options: Option<Vec<String>>,
    pub correct_answer_index: Option<i32>,
    pub correct_answer_boolean: Option<bool>,
    pub sample_answer: Option<String>,
    pub explanation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionnaireResponse {
    pub title: String,
    #[serde(default)]
    pub questions: Vec<Question>,
}

/// Simple email validation matching Jakarta `@Email` practical rules.
pub fn is_valid_email(email: &str) -> bool {
    let trimmed = email.trim();
    if trimmed.is_empty() || trimmed.len() > 254 || trimmed.contains(char::is_whitespace) {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    if local.len() > 64 || domain.starts_with('.') || domain.ends_with('.') || domain.contains("..") {
        return false;
    }
    domain.contains('.')
}

/// Validates an `https://` URL matching `@URL(protocol = "https")`.
pub fn is_valid_https_url(raw: &str) -> bool {
    match url::Url::parse(raw.trim()) {
        Ok(parsed) => parsed.scheme().eq_ignore_ascii_case("https") && parsed.host_str().is_some(),
        Err(_) => false,
    }
}
