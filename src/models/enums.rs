use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ChatMode {
    #[default]
    Normal,
    Learning,
}

impl ChatMode {
    pub fn as_db_str(self) -> &'static str {
        match self {
            ChatMode::Normal => "NORMAL",
            ChatMode::Learning => "LEARNING",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "LEARNING" => ChatMode::Learning,
            _ => ChatMode::Normal,
        }
    }
}

impl fmt::Display for ChatMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConversationStatus {
    #[default]
    Idle,
    Generating,
    Failed,
}

impl ConversationStatus {
    pub fn as_db_str(self) -> &'static str {
        match self {
            ConversationStatus::Idle => "IDLE",
            ConversationStatus::Generating => "GENERATING",
            ConversationStatus::Failed => "FAILED",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "GENERATING" => ConversationStatus::Generating,
            "FAILED" => ConversationStatus::Failed,
            _ => ConversationStatus::Idle,
        }
    }
}

impl fmt::Display for ConversationStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProficiencyLevel {
    #[default]
    Auto,
    Beginner,
    Intermediate,
    Advanced,
}

impl ProficiencyLevel {
    pub fn as_db_str(self) -> &'static str {
        match self {
            ProficiencyLevel::Auto => "AUTO",
            ProficiencyLevel::Beginner => "BEGINNER",
            ProficiencyLevel::Intermediate => "INTERMEDIATE",
            ProficiencyLevel::Advanced => "ADVANCED",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "BEGINNER" => ProficiencyLevel::Beginner,
            "INTERMEDIATE" => ProficiencyLevel::Intermediate,
            "ADVANCED" => ProficiencyLevel::Advanced,
            _ => ProficiencyLevel::Auto,
        }
    }
}

impl fmt::Display for ProficiencyLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceStatus {
    #[default]
    Pending,
    Ready,
    Failed,
}

impl SourceStatus {
    pub fn as_db_str(self) -> &'static str {
        match self {
            SourceStatus::Pending => "PENDING",
            SourceStatus::Ready => "READY",
            SourceStatus::Failed => "FAILED",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "READY" => SourceStatus::Ready,
            "FAILED" => SourceStatus::Failed,
            _ => SourceStatus::Pending,
        }
    }
}

impl fmt::Display for SourceStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

/// Note: In JSON, `SourceType` serializes using its display string (`"Website"`,
/// `"File"`, `"Text"`), matching Jackson `@JsonValue`, whereas in SurrealDB it is stored as
/// `'WEBSITE'`, `'FILE'`, `'TEXT'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SourceType {
    #[serde(rename = "Website", alias = "WEBSITE")]
    Website,
    /// Retained so historical `FILE` source rows remain readable.
    #[serde(rename = "File", alias = "FILE")]
    File,
    #[serde(rename = "Text", alias = "TEXT")]
    Text,
}

impl SourceType {
    pub fn as_db_str(self) -> &'static str {
        match self {
            SourceType::Website => "WEBSITE",
            SourceType::File => "FILE",
            SourceType::Text => "TEXT",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "WEBSITE" => Some(SourceType::Website),
            "FILE" => Some(SourceType::File),
            "TEXT" => Some(SourceType::Text),
            _ => None,
        }
    }

    pub fn as_json_str(self) -> &'static str {
        match self {
            SourceType::Website => "Website",
            SourceType::File => "File",
            SourceType::Text => "Text",
        }
    }
}

impl fmt::Display for SourceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Matches Java enum .toString() used in agent prompts (WEBSITE, FILE, TEXT)
        f.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobType {
    MindMap,
    StudyGuide,
    Flashcards,
    Questionnaire,
}

impl JobType {
    pub fn as_db_str(self) -> &'static str {
        match self {
            JobType::MindMap => "MIND_MAP",
            JobType::StudyGuide => "STUDY_GUIDE",
            JobType::Flashcards => "FLASHCARDS",
            JobType::Questionnaire => "QUESTIONNAIRE",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "MIND_MAP" => Some(JobType::MindMap),
            "STUDY_GUIDE" => Some(JobType::StudyGuide),
            "FLASHCARDS" => Some(JobType::Flashcards),
            "QUESTIONNAIRE" => Some(JobType::Questionnaire),
            _ => None,
        }
    }

    pub fn default_title(self) -> &'static str {
        match self {
            JobType::MindMap => "Mind Map",
            JobType::StudyGuide => "Study Guide",
            JobType::Flashcards => "Flashcards",
            JobType::Questionnaire => "Questionnaire",
        }
    }
}

impl fmt::Display for JobType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JobStatus {
    #[default]
    Pending,
    Processing,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn as_db_str(self) -> &'static str {
        match self {
            JobStatus::Pending => "PENDING",
            JobStatus::Processing => "PROCESSING",
            JobStatus::Completed => "COMPLETED",
            JobStatus::Failed => "FAILED",
        }
    }

    pub fn from_db_str(s: &str) -> Self {
        match s {
            "PROCESSING" => JobStatus::Processing,
            "COMPLETED" => JobStatus::Completed,
            "FAILED" => JobStatus::Failed,
            _ => JobStatus::Pending,
        }
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_db_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SourceJobType {
    Extract,
    EmbedSource,
    IndexGraph,
    SourceSummary,
    NotebookSummary,
}

impl SourceJobType {
    pub fn as_db_str(self) -> &'static str {
        match self {
            SourceJobType::Extract => "EXTRACT",
            SourceJobType::EmbedSource => "EMBED_SOURCE",
            SourceJobType::IndexGraph => "INDEX_GRAPH",
            SourceJobType::SourceSummary => "SOURCE_SUMMARY",
            SourceJobType::NotebookSummary => "NOTEBOOK_SUMMARY",
        }
    }

    pub fn from_db_str(s: &str) -> Option<Self> {
        match s {
            "EXTRACT" => Some(SourceJobType::Extract),
            "EMBED_SOURCE" => Some(SourceJobType::EmbedSource),
            "INDEX_GRAPH" => Some(SourceJobType::IndexGraph),
            "SOURCE_SUMMARY" => Some(SourceJobType::SourceSummary),
            "NOTEBOOK_SUMMARY" => Some(SourceJobType::NotebookSummary),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Difficulty {
    Easy,
    #[default]
    Medium,
    Hard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DetailLevel {
    Concise,
    #[default]
    Standard,
    Detailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SignalSource {
    Flashcard,
    Questionnaire,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    #[default]
    #[serde(alias = "LOW")]
    Low,
    #[serde(alias = "MEDIUM")]
    Medium,
    #[serde(alias = "HIGH")]
    High,
}

impl ReasoningEffort {
    pub fn as_api_str(self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
        }
    }

    pub fn max_tool_rounds(self) -> usize {
        match self {
            ReasoningEffort::Low => 10,
            ReasoningEffort::Medium => 16,
            ReasoningEffort::High => 24,
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_api_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SignalOutcome {
    Mastered,
    Struggling,
}
