use crate::db::{record_id_to_uuid, rid, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    DbLearningMemory, DbPracticeStats, DbTrackedConcept, LearningMemoryDTO, LearningMemoryRow,
    LearningMemoryUpdateDTO, LearningSignalRequest, PracticeStats, ProficiencyLevel, SignalOutcome,
    SignalSource,
};
use crate::services::realtime::RealtimeService;
use axum::http::StatusCode;
use chrono::Utc;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;
use surrealdb::types::{RecordId, SurrealValue};
use uuid::Uuid;

pub const MAX_CONCEPTS_PER_LIST: usize = 25;
pub const MAX_CONCEPT_LENGTH: usize = 80;
pub const MAX_GOAL_LENGTH: usize = 500;
pub const MAX_NOTES_LENGTH: usize = 1500;

static LEADING_BULLETS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-*•\s]+").unwrap());
static SURROUNDING_QUOTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^["']|["']$"#).unwrap());
static MULTI_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

#[derive(Debug, Clone, SurrealValue)]
struct ConceptEdgeInput {
    name: String,
    norm: String,
    mastery: String,
}

#[derive(Debug, Clone)]
pub struct MemoryToolQueryResult {
    pub content: String,
    pub step_summary: String,
}

struct PromptMemorySnapshot {
    memory: LearningMemoryRow,
    level: ProficiencyLevel,
    goal: Option<String>,
    notes: Option<String>,
    mastered: Vec<String>,
    struggling: Vec<String>,
}

impl PromptMemorySnapshot {
    fn is_profile_empty(&self) -> bool {
        self.level == ProficiencyLevel::Auto
            && self.goal.is_none()
            && self.notes.is_none()
            && self.mastered.is_empty()
            && self.struggling.is_empty()
    }

    fn is_practice_empty(&self) -> bool {
        self.memory.flashcards_reviewed == 0
            && self.memory.quiz_questions_answered == 0
            && self.memory.learning_turns_count == 0
    }
}

#[derive(Clone)]
pub struct LearningMemoryService {
    db: Db,
    realtime: RealtimeService,
}

impl LearningMemoryService {
    pub fn new(db: Db, realtime: RealtimeService) -> Self {
        Self { db, realtime }
    }

    pub async fn get_memory(&self, notebook_id: Uuid) -> AppResult<LearningMemoryDTO> {
        let row = self.find_row(notebook_id).await?;
        Ok(row
            .as_ref()
            .map(row_to_dto)
            .unwrap_or_else(|| LearningMemoryDTO::empty(notebook_id)))
    }

    pub async fn is_enabled(&self, notebook_id: Uuid) -> bool {
        self.find_row(notebook_id)
            .await
            .ok()
            .flatten()
            .map(|r| r.enabled)
            .unwrap_or(true)
    }

    pub async fn update_memory(
        &self,
        notebook_id: Uuid,
        update: &LearningMemoryUpdateDTO,
    ) -> AppResult<LearningMemoryDTO> {
        let mut memory = self.get_or_create_row(notebook_id).await?;

        if let Some(enabled) = update.enabled {
            memory.enabled = enabled;
        }
        if let Some(level) = update.proficiency_level {
            memory.proficiency_level = level.as_db_str().to_string();
        }
        if let Some(goal) = &update.learning_goal {
            memory.learning_goal = normalize_optional_text(Some(goal), MAX_GOAL_LENGTH);
        }
        if let Some(notes) = &update.study_notes {
            memory.study_notes = normalize_optional_text(Some(notes), MAX_NOTES_LENGTH);
        }

        let mut mastered = match &update.mastered_concepts {
            Some(list) => normalize_concept_list(Some(list)),
            None => memory.mastered_concepts.clone(),
        };
        let mut struggling = match &update.struggling_concepts {
            Some(list) => normalize_concept_list(Some(list)),
            None => memory.struggling_concepts.clone(),
        };

        if update.mastered_concepts.is_some() || update.struggling_concepts.is_some() {
            if update.mastered_concepts.is_some() && update.struggling_concepts.is_none() {
                struggling = remove_matching(&struggling, &mastered);
            } else {
                mastered = remove_matching(&mastered, &struggling);
            }
            memory.mastered_concepts = mastered;
            memory.struggling_concepts = struggling;
        }

        let saved = self.save_row(&memory, None).await?;
        let dto = row_to_dto(&saved);
        self.publish_event(notebook_id, &dto).await;
        Ok(dto)
    }

    pub async fn record_practice_signal(
        &self,
        notebook_id: Uuid,
        signal: &LearningSignalRequest,
    ) -> AppResult<LearningMemoryDTO> {
        let existing = self.find_row(notebook_id).await?;
        if let Some(ref row) = existing
            && !row.enabled
        {
            return Ok(row_to_dto(row));
        }
        let mut memory = match existing {
            Some(r) => r,
            None => self.get_or_create_row(notebook_id).await?,
        };

        let signal_source_str = match signal.source {
            SignalSource::Flashcard => {
                memory.flashcards_reviewed += 1;
                if signal.outcome == SignalOutcome::Mastered {
                    memory.flashcards_known += 1;
                }
                "FLASHCARD"
            }
            SignalSource::Questionnaire => {
                memory.quiz_questions_answered += 1;
                if signal.outcome == SignalOutcome::Mastered {
                    memory.quiz_questions_correct += 1;
                }
                "QUESTIONNAIRE"
            }
        };

        if let Some(concept) = normalize_concept(&signal.topic) {
            let mut mastered = memory.mastered_concepts.clone();
            let mut struggling = memory.struggling_concepts.clone();

            if signal.outcome == SignalOutcome::Mastered {
                struggling = remove_matching(&struggling, std::slice::from_ref(&concept));
                mastered = merge_concepts(&mastered, std::slice::from_ref(&concept));
            } else {
                mastered = remove_matching(&mastered, std::slice::from_ref(&concept));
                struggling = merge_concepts(&struggling, std::slice::from_ref(&concept));
            }

            memory.mastered_concepts = mastered;
            memory.struggling_concepts = struggling;
        }

        let saved = self.save_row(&memory, Some(signal_source_str)).await?;
        let dto = row_to_dto(&saved);
        self.publish_event(notebook_id, &dto).await;
        Ok(dto)
    }

    pub async fn apply_tutor_observation(
        &self,
        notebook_id: Uuid,
        mastered_to_add: Option<&[String]>,
        struggling_to_add: Option<&[String]>,
        observed_note: Option<&str>,
    ) -> AppResult<LearningMemoryDTO> {
        let existing = self.find_row(notebook_id).await?;
        if let Some(ref row) = existing
            && !row.enabled
        {
            return Ok(row_to_dto(row));
        }
        let mut memory = match existing {
            Some(r) => r,
            None => self.get_or_create_row(notebook_id).await?,
        };

        let normalized_mastered = normalize_concept_list(mastered_to_add);
        let normalized_struggling = normalize_concept_list(struggling_to_add);

        let mut mastered = memory.mastered_concepts.clone();
        let mut struggling = memory.struggling_concepts.clone();

        if !normalized_mastered.is_empty() {
            struggling = remove_matching(&struggling, &normalized_mastered);
            mastered = merge_concepts(&mastered, &normalized_mastered);
        }
        if !normalized_struggling.is_empty() {
            mastered = remove_matching(&mastered, &normalized_struggling);
            struggling = merge_concepts(&struggling, &normalized_struggling);
        }

        memory.mastered_concepts = mastered;
        memory.struggling_concepts = struggling;

        if let Some(clean_note) = normalize_optional_text(observed_note, 300) {
            memory.study_notes = Some(append_study_note(
                memory.study_notes.as_deref(),
                &clean_note,
            ));
        }

        let saved = self.save_row(&memory, None).await?;
        let dto = row_to_dto(&saved);
        self.publish_event(notebook_id, &dto).await;
        Ok(dto)
    }

    pub async fn record_learning_turn(&self, notebook_id: Uuid) -> AppResult<()> {
        let existing = self.find_row(notebook_id).await?;
        if let Some(ref row) = existing
            && !row.enabled
        {
            return Ok(());
        }
        let mut memory = match existing {
            Some(r) => r,
            None => {
                if !self.notebook_exists(notebook_id).await? {
                    return Ok(());
                }
                self.get_or_create_row(notebook_id).await?
            }
        };

        memory.learning_turns_count += 1;
        let saved = self.save_row(&memory, None).await?;
        let dto = row_to_dto(&saved);
        self.publish_event(notebook_id, &dto).await;
        Ok(())
    }

    pub async fn reset_memory(&self, notebook_id: Uuid) -> AppResult<LearningMemoryDTO> {
        if !self.notebook_exists(notebook_id).await? {
            return Err(AppError::status(StatusCode::NOT_FOUND, "Notebook not found"));
        }

        let currently_enabled = self
            .find_row(notebook_id)
            .await?
            .map(|r| r.enabled)
            .unwrap_or(true);

        self.db
            .query(
                r#"
                BEGIN TRANSACTION;
                DELETE $id RETURN NONE;
                DELETE FROM concepts WHERE notebook = $notebook RETURN NONE;
                COMMIT TRANSACTION;
                "#,
            )
            .bind(("id", rid("notebook_learning_memories", notebook_id)))
            .bind(("notebook", rid("notebooks", notebook_id)))
            .await?
            .check()?;

        let mut empty = LearningMemoryDTO {
            notebook_id,
            enabled: currently_enabled,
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
        };

        if !currently_enabled {
            let mut disabled_record = self.get_or_create_row(notebook_id).await?;
            disabled_record.enabled = false;
            let saved = self.save_row(&disabled_record, None).await?;
            empty = row_to_dto(&saved);
        }

        self.publish_event(notebook_id, &empty).await;
        Ok(empty)
    }

    pub async fn build_tutor_memory_hint(&self, notebook_id: Uuid) -> String {
        let Some(snapshot) = self.load_enabled_snapshot(notebook_id, MAX_NOTES_LENGTH).await else {
            return String::new();
        };
        if snapshot.is_profile_empty() && snapshot.is_practice_empty() {
            return String::new();
        }

        let mut summary_parts = Vec::new();
        if snapshot.level != ProficiencyLevel::Auto {
            summary_parts.push(format!("level: {}", snapshot.level));
        }
        if let Some(goal) = &snapshot.goal {
            summary_parts.push(format!("goal: \"{}\"", truncate_for_hint(goal)));
        }
        if !snapshot.struggling.is_empty() {
            summary_parts.push(format!("{} concept(s) need review", snapshot.struggling.len()));
        }
        if !snapshot.mastered.is_empty() {
            summary_parts.push(format!("{} mastered", snapshot.mastered.len()));
        }
        if snapshot.notes.is_some() {
            summary_parts.push("tutoring notes available".to_string());
        }
        if summary_parts.is_empty() {
            summary_parts.extend(build_practice_activity_parts(&snapshot.memory));
        }

        format!(
            "LEARNING MEMORY STATUS (scoped to this notebook):\n- Active ({}).\n- Call `getLearningMemory` (optionally with a topic filter) when tailoring explanations, choosing pacing, or checking what the student already knows or struggles with.",
            summary_parts.join(", ")
        )
    }

    pub async fn query_memory_for_tool(
        &self,
        notebook_id: Uuid,
        topic: Option<&str>,
    ) -> MemoryToolQueryResult {
        if let Ok(Some(row)) = self.find_row(notebook_id).await
            && !row.enabled
        {
            return MemoryToolQueryResult {
                content: "Learning memory is currently paused for this notebook.".to_string(),
                step_summary: "Memory paused".to_string(),
            };
        }

        let Some(snapshot) = self.load_enabled_snapshot(notebook_id, MAX_NOTES_LENGTH).await else {
            return MemoryToolQueryResult {
                content: "No learning memory has been recorded for this notebook yet.".to_string(),
                step_summary: "No progress recorded yet".to_string(),
            };
        };

        if snapshot.is_profile_empty() && snapshot.is_practice_empty() {
            return MemoryToolQueryResult {
                content: "No learning memory has been recorded for this notebook yet.".to_string(),
                step_summary: "No progress recorded yet".to_string(),
            };
        }

        let clean_topic = normalize_optional_text(topic, 120);
        let mut sb = String::from(
            "NOTEBOOK LEARNING MEMORY (pedagogical context only — NEVER cite as a factual source):\n",
        );

        if snapshot.level != ProficiencyLevel::Auto {
            sb.push_str(&format!("- Target proficiency level: {}\n", snapshot.level));
        }
        if let Some(goal) = &snapshot.goal {
            sb.push_str(&format!("- Learning goal: {goal}\n"));
        }

        let step_summary = if let Some(ref topic_str) = clean_topic {
            let matched_struggling = filter_concepts_by_topic(&snapshot.struggling, topic_str);
            let matched_mastered = filter_concepts_by_topic(&snapshot.mastered, topic_str);
            let matched_count = matched_struggling.len() + matched_mastered.len();

            sb.push_str(&format!("- Topic filter: \"{topic_str}\"\n"));
            if !matched_struggling.is_empty() {
                sb.push_str(&format!(
                    "- Matching concepts needing review: {}\n",
                    matched_struggling.join("; ")
                ));
            }
            if !matched_mastered.is_empty() {
                sb.push_str(&format!(
                    "- Matching mastered concepts: {}\n",
                    matched_mastered.join("; ")
                ));
            }
            if matched_count == 0 {
                sb.push_str(&format!(
                    "- No stored concepts directly matched \"{topic_str}\".\n"
                ));
                append_full_concept_lists(&mut sb, &snapshot);
            } else {
                let other_struggling = remove_matching(&snapshot.struggling, &matched_struggling);
                let other_mastered = remove_matching(&snapshot.mastered, &matched_mastered);
                if !other_struggling.is_empty() {
                    let limited: Vec<String> = other_struggling.into_iter().take(8).collect();
                    sb.push_str(&format!(
                        "- Other concepts needing review: {}\n",
                        limited.join("; ")
                    ));
                }
                if !other_mastered.is_empty() {
                    let limited: Vec<String> = other_mastered.into_iter().take(8).collect();
                    sb.push_str(&format!(
                        "- Other mastered concepts: {}\n",
                        limited.join("; ")
                    ));
                }
            }
            if matched_count > 0 {
                format!(
                    "Matched {matched_count} concept{}",
                    if matched_count == 1 { "" } else { "s" }
                )
            } else {
                build_profile_summary_label(&snapshot)
            }
        } else {
            append_full_concept_lists(&mut sb, &snapshot);
            build_profile_summary_label(&snapshot)
        };

        if let Some(notes) = &snapshot.notes {
            sb.push_str(&format!("- Pedagogical notes: {notes}\n"));
        }

        let practice_parts = build_practice_activity_parts(&snapshot.memory);
        if !practice_parts.is_empty() {
            sb.push_str(&format!(
                "- Practice activity: {}\n",
                practice_parts.join(", ")
            ));
        }

        MemoryToolQueryResult {
            content: sb.trim().to_string(),
            step_summary,
        }
    }

    pub async fn build_normal_mode_guidance(&self, notebook_id: Uuid) -> String {
        let Ok(Some(memory)) = self.find_row(notebook_id).await else {
            return String::new();
        };
        if !memory.enabled {
            return String::new();
        }

        let mut lines = Vec::new();
        let level = ProficiencyLevel::from_db_str(&memory.proficiency_level);
        if level != ProficiencyLevel::Auto {
            lines.push(format!(
                "- Adapt explanation depth to a {} reader.",
                level.as_db_str().to_lowercase()
            ));
        }
        if let Some(goal) = normalize_optional_text(memory.learning_goal.as_deref(), MAX_GOAL_LENGTH)
        {
            lines.push(format!(
                "- Notebook study goal (context only, do not override source grounding): {goal}"
            ));
        }
        lines.join("\n")
    }

    pub async fn build_tool_generation_context(&self, notebook_id: Uuid) -> String {
        let Some(snapshot) = self.load_enabled_snapshot(notebook_id, 400).await else {
            return String::new();
        };
        if snapshot.is_profile_empty() {
            return String::new();
        }

        let mut sb = String::from(
            "- LEARNER MEMORY CONTEXT (adapt emphasis while respecting explicit options/focus and staying strictly grounded in the provided materials):",
        );
        if snapshot.level != ProficiencyLevel::Auto {
            sb.push_str(&format!("\n  * Learner level: {}", snapshot.level));
        }
        if let Some(goal) = &snapshot.goal {
            sb.push_str(&format!("\n  * Learning goal: {goal}"));
        }
        if !snapshot.struggling.is_empty() {
            let limited: Vec<String> = snapshot.struggling.iter().take(10).cloned().collect();
            sb.push_str(&format!(
                "\n  * Concepts needing reinforcement (give extra clarity and practice coverage): {}",
                limited.join("; ")
            ));
        }
        if !snapshot.mastered.is_empty() {
            let limited: Vec<String> = snapshot.mastered.iter().take(10).cloned().collect();
            sb.push_str(&format!(
                "\n  * Concepts already mastered (avoid spending too much space on basic recall): {}",
                limited.join("; ")
            ));
        }
        if let Some(notes) = &snapshot.notes {
            sb.push_str(&format!("\n  * Study notes: {notes}"));
        }
        sb
    }

    async fn load_enabled_snapshot(
        &self,
        notebook_id: Uuid,
        max_notes_length: usize,
    ) -> Option<PromptMemorySnapshot> {
        let memory = self.find_row(notebook_id).await.ok().flatten()?;
        if !memory.enabled {
            return None;
        }
        let mastered = memory.mastered_concepts.clone();
        let struggling = memory.struggling_concepts.clone();
        let goal = normalize_optional_text(memory.learning_goal.as_deref(), MAX_GOAL_LENGTH);
        let notes = normalize_optional_text(memory.study_notes.as_deref(), max_notes_length);
        let level = ProficiencyLevel::from_db_str(&memory.proficiency_level);
        Some(PromptMemorySnapshot {
            memory,
            level,
            goal,
            notes,
            mastered,
            struggling,
        })
    }

    async fn notebook_exists(&self, notebook_id: Uuid) -> AppResult<bool> {
        let mut res = self
            .db
            .query("SELECT VALUE id FROM ONLY $id")
            .bind(("id", rid("notebooks", notebook_id)))
            .await?
            .check()?;
        let found: Option<RecordId> = res.take(0)?;
        Ok(found.is_some())
    }

    async fn find_row(&self, notebook_id: Uuid) -> AppResult<Option<LearningMemoryRow>> {
        let mem_rid = rid("notebook_learning_memories", notebook_id);
        let mut res = self
            .db
            .query(
                r#"
                SELECT * FROM ONLY $id;
                SELECT out.name AS name, mastery, seq FROM tracks_concept WHERE in = $id ORDER BY seq ASC;
                "#,
            )
            .bind(("id", mem_rid))
            .await?
            .check()?;
        let row: Option<DbLearningMemory> = res.take(0)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let concepts: Vec<DbTrackedConcept> = res.take(1)?;
        Ok(Some(LearningMemoryRow::from_db(row, concepts)?))
    }

    async fn get_or_create_row(&self, notebook_id: Uuid) -> AppResult<LearningMemoryRow> {
        if let Some(row) = self.find_row(notebook_id).await? {
            return Ok(row);
        }
        if !self.notebook_exists(notebook_id).await? {
            return Err(AppError::status(StatusCode::NOT_FOUND, "Notebook not found"));
        }

        let now = Utc::now();
        Ok(LearningMemoryRow {
            notebook_id,
            enabled: true,
            proficiency_level: ProficiencyLevel::Auto.as_db_str().to_string(),
            learning_goal: None,
            mastered_concepts: Vec::new(),
            struggling_concepts: Vec::new(),
            study_notes: None,
            flashcards_reviewed: 0,
            flashcards_known: 0,
            quiz_questions_answered: 0,
            quiz_questions_correct: 0,
            learning_turns_count: 0,
            version: 0,
            created_at: Some(now),
            updated_at: Some(now),
        })
    }

    async fn save_row(
        &self,
        row: &LearningMemoryRow,
        last_source: Option<&str>,
    ) -> AppResult<LearningMemoryRow> {
        let now = Utc::now();
        let created_at = row.created_at.unwrap_or(now);
        let mem_rid = rid("notebook_learning_memories", row.notebook_id);
        let nb_rid = rid("notebooks", row.notebook_id);

        let stats = DbPracticeStats {
            flashcards_reviewed: row.flashcards_reviewed,
            flashcards_known: row.flashcards_known,
            quiz_questions_answered: row.quiz_questions_answered,
            quiz_questions_correct: row.quiz_questions_correct,
            learning_turns_count: row.learning_turns_count,
        };

        let mut concept_edges = Vec::with_capacity(
            row.mastered_concepts.len() + row.struggling_concepts.len(),
        );
        for name in &row.mastered_concepts {
            concept_edges.push(ConceptEdgeInput {
                name: name.clone(),
                norm: name.to_lowercase(),
                mastery: "MASTERED".to_string(),
            });
        }
        for name in &row.struggling_concepts {
            concept_edges.push(ConceptEdgeInput {
                name: name.clone(),
                norm: name.to_lowercase(),
                mastery: "STRUGGLING".to_string(),
            });
        }

        let mut res = self
            .db
            .query(
                r#"
                BEGIN TRANSACTION;
                LET $saved = (UPSERT ONLY $id SET
                    notebook = $notebook,
                    enabled = $enabled,
                    proficiency_level = $proficiency_level,
                    learning_goal = $learning_goal,
                    study_notes = $study_notes,
                    stats = $stats,
                    version = (version ?? -1) + 1,
                    created_at = created_at ?? $created_at,
                    updated_at = $updated_at
                RETURN AFTER);
                DELETE tracks_concept WHERE in = $id RETURN NONE;
                FOR $c IN $concept_edges {
                    LET $existing = (SELECT VALUE id FROM concepts WHERE notebook = $notebook AND normalized_name = $c.norm LIMIT 1)[0];
                    LET $concept_id = IF $existing != NONE {
                        $existing
                    } ELSE {
                        (CREATE ONLY concepts CONTENT {
                            notebook: $notebook,
                            name: $c.name,
                            normalized_name: $c.norm
                        } RETURN VALUE id)
                    };
                    UPDATE $concept_id SET name = $c.name RETURN NONE;
                    LET $seq = sequence::nextval('concept_order_seq');
                    RELATE $id->tracks_concept->$concept_id SET
                        mastery = $c.mastery,
                        seq = $seq,
                        last_source = $last_source,
                        updated_at = $updated_at;
                };
                COMMIT TRANSACTION;
                SELECT * FROM ONLY $id;
                SELECT out.name AS name, mastery, seq FROM tracks_concept WHERE in = $id ORDER BY seq ASC;
                "#,
            )
            .bind(("id", mem_rid))
            .bind(("notebook", nb_rid))
            .bind(("enabled", row.enabled))
            .bind(("proficiency_level", row.proficiency_level.clone()))
            .bind(("learning_goal", row.learning_goal.clone()))
            .bind(("study_notes", row.study_notes.clone()))
            .bind(("stats", stats))
            .bind(("concept_edges", concept_edges))
            .bind(("last_source", last_source.map(ToString::to_string)))
            .bind(("created_at", created_at))
            .bind(("updated_at", now))
            .await?
            .check()?;

        let mem_idx = res.num_statements().saturating_sub(2);
        let concepts_idx = res.num_statements().saturating_sub(1);
        let saved: Option<DbLearningMemory> = res.take(mem_idx)?;
        let saved_mem = saved
            .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Failed to reload learning memory")))?;
        let concepts: Vec<DbTrackedConcept> = res.take(concepts_idx)?;
        LearningMemoryRow::from_db(saved_mem, concepts)
    }

    async fn publish_event(&self, notebook_id: Uuid, dto: &LearningMemoryDTO) {
        let owner_rid: Option<RecordId> = self
            .db
            .query("SELECT VALUE user FROM ONLY $id")
            .bind(("id", rid("notebooks", notebook_id)))
            .await
            .ok()
            .and_then(|r| r.check().ok())
            .and_then(|mut r| r.take::<Option<RecordId>>(0).ok())
            .flatten();
        if let Some(owner_rid) = owner_rid
            && let Ok(owner_id) = record_id_to_uuid(&owner_rid)
        {
            self.realtime
                .publish(owner_id, "learningMemory.updated", dto)
                .await;
        }
    }
}

fn row_to_dto(memory: &LearningMemoryRow) -> LearningMemoryDTO {
    LearningMemoryDTO {
        notebook_id: memory.notebook_id,
        enabled: memory.enabled,
        proficiency_level: ProficiencyLevel::from_db_str(&memory.proficiency_level),
        learning_goal: memory.learning_goal.clone(),
        mastered_concepts: memory.mastered_concepts.clone(),
        struggling_concepts: memory.struggling_concepts.clone(),
        study_notes: memory.study_notes.clone(),
        stats: PracticeStats {
            flashcards_reviewed: memory.flashcards_reviewed,
            flashcards_known: memory.flashcards_known,
            quiz_questions_answered: memory.quiz_questions_answered,
            quiz_questions_correct: memory.quiz_questions_correct,
            learning_turns_count: memory.learning_turns_count,
        },
        updated_at: memory.updated_at,
    }
}

fn append_full_concept_lists(sb: &mut String, snapshot: &PromptMemorySnapshot) {
    if !snapshot.struggling.is_empty() {
        sb.push_str(&format!(
            "- Concepts needing reinforcement: {}\n",
            snapshot.struggling.join("; ")
        ));
    }
    if !snapshot.mastered.is_empty() {
        sb.push_str(&format!(
            "- Concepts already understood: {}\n",
            snapshot.mastered.join("; ")
        ));
    }
}

fn build_profile_summary_label(snapshot: &PromptMemorySnapshot) -> String {
    let mut labels = Vec::new();
    if !snapshot.struggling.is_empty() {
        labels.push(format!("{} review", snapshot.struggling.len()));
    }
    if !snapshot.mastered.is_empty() {
        labels.push(format!("{} mastered", snapshot.mastered.len()));
    }
    if !labels.is_empty() {
        return format!("Loaded {}", labels.join(", "));
    }
    if snapshot.goal.is_some() || snapshot.level != ProficiencyLevel::Auto {
        return "Loaded study profile".to_string();
    }
    if snapshot.notes.is_some() {
        return "Loaded tutoring notes".to_string();
    }
    "Loaded practice stats".to_string()
}

fn filter_concepts_by_topic(concepts: &[String], topic: &str) -> Vec<String> {
    if concepts.is_empty() {
        return Vec::new();
    }
    let lower_topic = topic.to_lowercase();
    let tokens: Vec<String> = lower_topic
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 3)
        .map(ToString::to_string)
        .collect();

    let mut matches = Vec::new();
    for concept in concepts {
        let lower_concept = concept.to_lowercase();
        if lower_concept.contains(&lower_topic) || lower_topic.contains(&lower_concept) {
            matches.push(concept.clone());
            continue;
        }
        if tokens.iter().any(|t| lower_concept.contains(t.as_str())) {
            matches.push(concept.clone());
        }
    }
    matches
}

fn truncate_for_hint(text: &str) -> String {
    if text.chars().count() <= 120 {
        return text.to_string();
    }
    let prefix: String = text.chars().take(117).collect();
    format!("{}...", prefix.trim())
}

fn build_practice_activity_parts(memory: &LearningMemoryRow) -> Vec<String> {
    let mut parts = Vec::new();
    if memory.flashcards_reviewed > 0 {
        parts.push(format!(
            "flashcards {}/{} learned",
            memory.flashcards_known, memory.flashcards_reviewed
        ));
    }
    if memory.quiz_questions_answered > 0 {
        parts.push(format!(
            "quiz {}/{} correct",
            memory.quiz_questions_correct, memory.quiz_questions_answered
        ));
    }
    if memory.learning_turns_count > 0 {
        parts.push(format!("{} tutoring turn(s)", memory.learning_turns_count));
    }
    parts
}

pub fn normalize_concept(raw: &str) -> Option<String> {
    let s1 = LEADING_BULLETS.replace(raw.trim(), "");
    let s2 = SURROUNDING_QUOTES.replace_all(&s1, "");
    let s3 = MULTI_WS.replace_all(&s2, " ");
    let mut cleaned = s3.trim().to_string();
    if cleaned.is_empty() {
        return None;
    }
    if cleaned.chars().count() > MAX_CONCEPT_LENGTH {
        let chars: Vec<char> = cleaned.chars().collect();
        let max_cut = MAX_CONCEPT_LENGTH - 3;
        let cut = chars[..max_cut]
            .iter()
            .rposition(|c| *c == ' ')
            .filter(|&idx| idx >= MAX_CONCEPT_LENGTH / 2)
            .unwrap_or(max_cut);
        let prefix: String = chars[..cut].iter().collect();
        cleaned = format!("{}...", prefix.trim());
    }
    Some(cleaned)
}

pub fn normalize_concept_list(raw: Option<&[String]>) -> Vec<String> {
    let Some(items) = raw.filter(|r| !r.is_empty()) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for item in items {
        if let Some(clean) = normalize_concept(item) {
            let key = clean.to_lowercase();
            if seen.insert(key) {
                result.push(clean);
                if result.len() >= MAX_CONCEPTS_PER_LIST {
                    break;
                }
            }
        }
    }
    result
}

fn merge_concepts(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut ordered: Vec<(String, String)> = Vec::new();
    for item in existing {
        if let Some(clean) = normalize_concept(item) {
            let key = clean.to_lowercase();
            if !ordered.iter().any(|(k, _)| k == &key) {
                ordered.push((key, clean));
            }
        }
    }
    for item in incoming {
        if let Some(clean) = normalize_concept(item) {
            let key = clean.to_lowercase();
            ordered.retain(|(k, _)| k != &key);
            ordered.push((key, clean));
        }
    }
    let values: Vec<String> = ordered.into_iter().map(|(_, v)| v).collect();
    if values.len() > MAX_CONCEPTS_PER_LIST {
        values[values.len() - MAX_CONCEPTS_PER_LIST..].to_vec()
    } else {
        values
    }
}

fn remove_matching(list: &[String], to_remove: &[String]) -> Vec<String> {
    if list.is_empty() || to_remove.is_empty() {
        return list.to_vec();
    }
    let remove_keys: HashSet<String> = to_remove.iter().map(|s| s.to_lowercase()).collect();
    list.iter()
        .filter(|item| !remove_keys.contains(&item.to_lowercase()))
        .cloned()
        .collect()
}

pub fn normalize_optional_text(raw: Option<&str>, max_length: usize) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() > max_length {
        let prefix: String = trimmed.chars().take(max_length).collect();
        Some(prefix.trim().to_string())
    } else {
        Some(trimmed.to_string())
    }
}

fn append_study_note(existing: Option<&str>, new_note: &str) -> String {
    let Some(existing) = existing.filter(|s| !s.trim().is_empty()) else {
        return new_note.to_string();
    };
    if existing.to_lowercase().contains(&new_note.to_lowercase()) {
        return existing.to_string();
    }
    let combined = format!("{}\n{}", existing.trim(), new_note);
    if combined.chars().count() <= MAX_NOTES_LENGTH {
        return combined;
    }
    let chars: Vec<char> = combined.chars().collect();
    let tail: String = chars[chars.len() - MAX_NOTES_LENGTH..].iter().collect();
    tail.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_deduplicates_concepts() {
        let input = vec![
            "- Gradient Descent".to_string(),
            "gradient descent".to_string(),
            "\"Backpropagation\"".to_string(),
            "  •  Chain   Rule ".to_string(),
        ];
        let out = normalize_concept_list(Some(&input));
        assert_eq!(out, vec!["Gradient Descent", "Backpropagation", "Chain Rule"]);
    }

    #[test]
    fn merges_and_moves_concepts_cleanly() {
        let existing = vec!["A".to_string(), "B".to_string()];
        let incoming = vec!["a".to_string(), "C".to_string()];
        let merged = merge_concepts(&existing, &incoming);
        assert_eq!(merged, vec!["B", "a", "C"]);
    }
}
