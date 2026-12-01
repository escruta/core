use crate::db::{rid, take_count, Db};
use crate::models::{
    ChatMode, DbNotebook, DbSource, DbSourceChunk, DbSourceGroup, DbSourceSummary, NotebookRow,
    SourceChunkRow, SourceGroupRow, SourceResponseDTO, SourceRow, SourceStatus, SourceSummaryRow,
    SourceType,
};
use crate::services::agent_trace::AgentTraceRecorder;
use crate::services::ai::{AiFunctionDefinition, AiToolDefinition};
use crate::services::learning_memory::{normalize_concept_list, LearningMemoryService};
use crate::services::math_eval;
use crate::services::notebook_context::NotebookContextService;
use crate::services::retrieval::{RetrievalService, RetrievedDocument};
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use surrealdb::types::RecordId;
use uuid::Uuid;

const SEARCH_TOP_K: usize = 6;
const EXACT_SEARCH_TOP_K: i64 = 8;
const OPENING_CHUNKS_LIMIT: i64 = 3;
const DEFAULT_READ_CHUNKS_COUNT: i32 = 4;
const MAX_READ_CHUNKS_COUNT: i32 = 8;
const DEFAULT_SURROUNDING_WINDOW: i32 = 2;
const MAX_SURROUNDING_WINDOW: i32 = 4;
const MAX_LIST_SOURCES: usize = 50;
const MAX_EXACT_PHRASE_LENGTH: usize = 200;

/// Per-request toolset exposed to the chat model so conversations execute as an
/// observable, multistep research/tutoring agent grounded in notebook sources.
pub struct NotebookAgentToolset {
    notebook_id: Uuid,
    mode: ChatMode,
    memory_enabled: bool,
    selected_source_ids: Vec<Uuid>,
    db: Db,
    retrieval: RetrievalService,
    notebook_context: NotebookContextService,
    learning_memory: LearningMemoryService,
    trace_recorder: AgentTraceRecorder,
    collected_order: Mutex<Vec<String>>,
    collected_docs: Mutex<HashMap<String, RetrievedDocument>>,
}

impl NotebookAgentToolset {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        notebook_id: Uuid,
        mode: ChatMode,
        memory_enabled: bool,
        selected_source_ids: Vec<Uuid>,
        db: Db,
        retrieval: RetrievalService,
        notebook_context: NotebookContextService,
        learning_memory: LearningMemoryService,
        trace_recorder: AgentTraceRecorder,
    ) -> Self {
        Self {
            notebook_id,
            mode,
            memory_enabled,
            selected_source_ids,
            db,
            retrieval,
            notebook_context,
            learning_memory,
            trace_recorder,
            collected_order: Mutex::new(Vec::new()),
            collected_docs: Mutex::new(HashMap::new()),
        }
    }

    pub fn tool_definitions(&self) -> Vec<AiToolDefinition> {
        let mut defs = vec![
            tool_def(
                "searchSources",
                "Search the selected notebook sources for passages relevant to a specific query. Use focused keywords, concepts, or questions. You can call this multiple times with different queries.",
                json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Focused search query with keywords or concepts"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of what you are looking for and why"
                        }
                    },
                    "required": ["query"]
                }),
            ),
            tool_def(
                "searchExactMatch",
                "Search the selected notebook sources for an exact literal phrase, acronym, code snippet, symbol, formula, or proper name (case-insensitive substring match). Use this when keyword search misses exact quotes, short terms, identifiers, or punctuation.",
                json!({
                    "type": "object",
                    "properties": {
                        "phrase": {
                            "type": "string",
                            "description": "Exact phrase, term, code identifier, or quote to match literally"
                        },
                        "sourceId": {
                            "type": "string",
                            "description": "Optional Document UUID of a specific source to search within"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of what exact match you are looking for"
                        }
                    },
                    "required": ["phrase"]
                }),
            ),
            tool_def(
                "getSourceOverview",
                "Read the summary and opening sections of a specific source by its Document UUID. Use this to understand the structure, main ideas, or overall content of a source.",
                json!({
                    "type": "object",
                    "properties": {
                        "sourceId": {
                            "type": "string",
                            "description": "The Document UUID of the source to inspect"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of why you are reading this source"
                        }
                    },
                    "required": ["sourceId"]
                }),
            ),
            tool_def(
                "readSourceChunks",
                "Read a sequential range of passages from a specific source by its Document UUID and 0-based starting chunk index. Use this after getSourceOverview or searchSources to read further into a document or inspect later sections.",
                json!({
                    "type": "object",
                    "properties": {
                        "sourceId": {
                            "type": "string",
                            "description": "The Document UUID of the source to read"
                        },
                        "startChunkIndex": {
                            "type": "integer",
                            "description": "0-based starting chunk index (for example 0, 3, or 10)"
                        },
                        "count": {
                            "type": "integer",
                            "description": "Number of consecutive chunks to read (1 to 8, default 4)"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of why you are reading these chunks"
                        }
                    },
                    "required": ["sourceId"]
                }),
            ),
            tool_def(
                "getSurroundingChunks",
                "Read passages immediately before and after a specific passage UUID (shown as 'Source ID: <uuid>' in search results) to recover full surrounding context.",
                json!({
                    "type": "object",
                    "properties": {
                        "passageId": {
                            "type": "string",
                            "description": "The passage UUID (Source ID from a search or read result)"
                        },
                        "window": {
                            "type": "integer",
                            "description": "Number of chunks to include before and after (1 to 4, default 2)"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of why you need surrounding context"
                        }
                    },
                    "required": ["passageId"]
                }),
            ),
            tool_def(
                "listSources",
                "List available sources and source groups in the current scope, optionally filtering by title/URL keyword or source group UUID. Use this when the notebook has many sources or you want to discover sources organized in groups.",
                json!({
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Optional keyword to filter sources by title or URL"
                        },
                        "groupId": {
                            "type": "string",
                            "description": "Optional UUID of a source group to filter by"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of why you are listing sources"
                        }
                    }
                }),
            ),
            tool_def(
                "getNotebookOverview",
                "Get the high-level overview summary and main topics of the entire notebook.",
                json!({
                    "type": "object",
                    "properties": {
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of why you are checking the notebook overview"
                        }
                    }
                }),
            ),
            tool_def(
                "calculate",
                "Evaluate a mathematical expression deterministically with exact decimal arithmetic and scientific functions. Supports +, -, *, /, % (modulo), ^ (power), parentheses, constants (pi, e, tau), and functions: sqrt, cbrt, abs, round, floor, ceil, sign, sin, cos, tan, asin, acos, atan, atan2, sinh, cosh, tanh, ln, log, log10, log2, exp, pow, mod, min, max, sum, avg, mean, factorial, deg, rad. Always use this instead of mental arithmetic for calculations.",
                json!({
                    "type": "object",
                    "properties": {
                        "expression": {
                            "type": "string",
                            "description": "Mathematical expression to evaluate, e.g. '(1250 * 0.18) / sqrt(16)' or 'avg(12, 15, 21)'"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of what this calculation computes"
                        }
                    },
                    "required": ["expression"]
                }),
            ),
        ];

        if self.memory_enabled {
            defs.push(tool_def(
                "getLearningMemory",
                "Inspect the user's learning memory for this notebook: proficiency level, learning goal, concepts already mastered, concepts needing review, tutoring notes, and practice stats. Call this when tailoring explanations, checking what the user already knows about a topic, or answering questions about what to study or review next.",
                json!({
                    "type": "object",
                    "properties": {
                        "topic": {
                            "type": "string",
                            "description": "Optional topic or concept keyword to prioritize matching concepts; omit to load the full notebook learning profile"
                        },
                        "rationale": {
                            "type": "string",
                            "description": "Brief explanation of why you are checking the learning memory"
                        }
                    }
                }),
            ));

            if self.mode == ChatMode::Learning {
                defs.push(tool_def(
                    "updateLearningProgress",
                    "Update the student's notebook learning memory when the conversation reveals clear evidence of concepts they have mastered, concepts they are struggling with, or a brief pedagogical observation about how they learn best. Call this sparingly and ONLY when there is clear signal from the student's response—never for greetings or simple factual lookups.",
                    json!({
                        "type": "object",
                        "properties": {
                            "masteredConcepts": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Optional short concept names (2-5 words each) the student clearly demonstrated understanding of"
                            },
                            "strugglingConcepts": {
                                "type": "array",
                                "items": { "type": "string" },
                                "description": "Optional short concept names (2-5 words each) the student struggled with or had misconceptions about"
                            },
                            "observedNote": {
                                "type": "string",
                                "description": "Optional concise pedagogical observation (1 short sentence, e.g. 'Prefers step-by-step numerical examples before formulas')"
                            },
                            "rationale": {
                                "type": "string",
                                "description": "Brief explanation of what progress signal you observed"
                            }
                        }
                    }),
                ));
            }
        }

        defs
    }

    pub async fn execute(&self, name: &str, raw_args: &str) -> String {
        let args: Value = serde_json::from_str(raw_args).unwrap_or(Value::Object(Default::default()));

        match name {
            "searchSources" => {
                let query = arg_str(&args, "query").unwrap_or_default();
                let rationale = arg_str(&args, "rationale");
                self.search_sources(&query, rationale.as_deref()).await
            }
            "searchExactMatch" => {
                let phrase = arg_str(&args, "phrase").unwrap_or_default();
                let source_id = arg_str(&args, "sourceId");
                let rationale = arg_str(&args, "rationale");
                self.search_exact_match(&phrase, source_id.as_deref(), rationale.as_deref())
                    .await
            }
            "getSourceOverview" => {
                let source_id = arg_str(&args, "sourceId").unwrap_or_default();
                let rationale = arg_str(&args, "rationale");
                self.get_source_overview(&source_id, rationale.as_deref())
                    .await
            }
            "readSourceChunks" => {
                let source_id = arg_str(&args, "sourceId").unwrap_or_default();
                let start = arg_i32(&args, "startChunkIndex");
                let count = arg_i32(&args, "count");
                let rationale = arg_str(&args, "rationale");
                self.read_source_chunks(&source_id, start, count, rationale.as_deref())
                    .await
            }
            "getSurroundingChunks" => {
                let passage_id = arg_str(&args, "passageId").unwrap_or_default();
                let window = arg_i32(&args, "window");
                let rationale = arg_str(&args, "rationale");
                self.get_surrounding_chunks(&passage_id, window, rationale.as_deref())
                    .await
            }
            "listSources" => {
                let query = arg_str(&args, "query");
                let group_id = arg_str(&args, "groupId");
                let rationale = arg_str(&args, "rationale");
                self.list_sources(query.as_deref(), group_id.as_deref(), rationale.as_deref())
                    .await
            }
            "getNotebookOverview" => {
                let rationale = arg_str(&args, "rationale");
                self.get_notebook_overview(rationale.as_deref()).await
            }
            "calculate" => {
                let expression = arg_str(&args, "expression").unwrap_or_default();
                let rationale = arg_str(&args, "rationale");
                self.calculate(&expression, rationale.as_deref())
            }
            "getLearningMemory" if self.memory_enabled => {
                let topic = arg_str(&args, "topic");
                let rationale = arg_str(&args, "rationale");
                self.get_learning_memory(topic.as_deref(), rationale.as_deref())
                    .await
            }
            "updateLearningProgress" if self.memory_enabled && self.mode == ChatMode::Learning => {
                let mastered = arg_str_list(&args, "masteredConcepts");
                let struggling = arg_str_list(&args, "strugglingConcepts");
                let observed_note = arg_str(&args, "observedNote");
                let rationale = arg_str(&args, "rationale");
                self.update_learning_progress(
                    mastered.as_deref(),
                    struggling.as_deref(),
                    observed_note.as_deref(),
                    rationale.as_deref(),
                )
                .await
            }
            _ => format!("Unknown or unavailable tool: {name}"),
        }
    }

    pub fn get_collected_documents(&self) -> Vec<RetrievedDocument> {
        let order = self.collected_order.lock();
        let docs = self.collected_docs.lock();
        order
            .iter()
            .filter_map(|id| docs.get(id).cloned())
            .collect()
    }

    pub async fn search_sources(&self, query: &str, rationale: Option<&str>) -> String {
        let clean_query = query.trim();
        let detail = if clean_query.is_empty() {
            "All selected sources".to_string()
        } else {
            clean_query.to_string()
        };
        let step_id = self.trace_recorder.start_step(
            "search",
            "Searching sources",
            Some(detail),
            clean_text(rationale),
        );

        let selected = (!self.selected_source_ids.is_empty())
            .then_some(self.selected_source_ids.as_slice());
        let docs = self
            .retrieval
            .search(self.notebook_id, selected, clean_query, SEARCH_TOP_K)
            .await;

        self.finish_search_step(
            &step_id,
            docs,
            "passage",
            "passages",
            "No matching passages found",
            &format!(
                "No matching passages were found for query: \"{clean_query}\". Try broader keywords, searchExactMatch for literal terms/phrases, or getSourceOverview to inspect a source directly."
            ),
            "Found {n} relevant passage(s):",
        )
    }

    pub async fn search_exact_match(
        &self,
        phrase: &str,
        source_id: Option<&str>,
        rationale: Option<&str>,
    ) -> String {
        let clean_phrase = phrase.trim();
        let detail = if clean_phrase.is_empty() {
            "Exact search".to_string()
        } else {
            clean_phrase.to_string()
        };
        let step_id = self.trace_recorder.start_step(
            "search",
            "Searching exact match",
            Some(detail),
            clean_text(rationale),
        );

        if clean_phrase.is_empty() {
            self.trace_recorder
                .fail_step(&step_id, Some("Empty search phrase".to_string()));
            return "Search phrase cannot be empty.".to_string();
        }
        if clean_phrase.chars().count() > MAX_EXACT_PHRASE_LENGTH {
            self.trace_recorder
                .fail_step(&step_id, Some("Phrase too long".to_string()));
            return format!(
                "Search phrase must be at most {MAX_EXACT_PHRASE_LENGTH} characters."
            );
        }

        let mut scoped_ids = self.selected_source_ids.clone();
        if let Some(clean_sid) = clean_text(source_id) {
            match self.parse_scoped_source_id(
                &step_id,
                &clean_sid,
                "Invalid sourceId format. Please pass a valid Document UUID.",
            ) {
                Ok(id) => scoped_ids = vec![id],
                Err(msg) => return msg,
            }
        }

        let lower_phrase = clean_phrase.to_lowercase();
        let chunks_res: Result<Vec<SourceChunkRow>, surrealdb::Error> = if scoped_ids.is_empty() {
            let mut res = match self
                .db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content
                    FROM source_chunks
                    WHERE notebook = $notebook
                      AND string::contains(string::lowercase(content), $lower_phrase)
                    ORDER BY source ASC, chunk_index ASC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", self.notebook_id)))
                .bind(("lower_phrase", lower_phrase))
                .bind(("limit", EXACT_SEARCH_TOP_K))
                .await
                .and_then(|r| r.check())
            {
                Ok(r) => r,
                Err(e) => {
                    self.trace_recorder
                        .fail_step(&step_id, Some("Exact search failed".to_string()));
                    return format!("Error searching exact match: {e}");
                }
            };
            res.take::<Vec<DbSourceChunk>>(0).map(|rows| {
                rows.into_iter()
                    .filter_map(|r| SourceChunkRow::try_from(r).ok())
                    .collect()
            })
        } else {
            let source_rids: Vec<RecordId> =
                scoped_ids.iter().map(|id| rid("sources", *id)).collect();
            let mut res = match self
                .db
                .query(
                    r#"
                    SELECT id, source, notebook, chunk_index, title, link, content
                    FROM source_chunks
                    WHERE notebook = $notebook
                      AND source IN $sources
                      AND string::contains(string::lowercase(content), $lower_phrase)
                    ORDER BY source ASC, chunk_index ASC
                    LIMIT $limit
                    "#,
                )
                .bind(("notebook", rid("notebooks", self.notebook_id)))
                .bind(("sources", source_rids))
                .bind(("lower_phrase", lower_phrase))
                .bind(("limit", EXACT_SEARCH_TOP_K))
                .await
                .and_then(|r| r.check())
            {
                Ok(r) => r,
                Err(e) => {
                    self.trace_recorder
                        .fail_step(&step_id, Some("Exact search failed".to_string()));
                    return format!("Error searching exact match: {e}");
                }
            };
            res.take::<Vec<DbSourceChunk>>(0).map(|rows| {
                rows.into_iter()
                    .filter_map(|r| SourceChunkRow::try_from(r).ok())
                    .collect()
            })
        };

        match chunks_res {
            Ok(chunks) => {
                let docs: Vec<RetrievedDocument> =
                    chunks.into_iter().map(RetrievedDocument::from).collect();
                self.finish_search_step(
                    &step_id,
                    docs,
                    "exact match",
                    "exact matches",
                    "No exact matches found",
                    &format!("No exact literal matches were found for: \"{clean_phrase}\"."),
                    &format!("Found {{n}} exact match(es) for \"{clean_phrase}\":"),
                )
            }
            Err(e) => {
                self.trace_recorder
                    .fail_step(&step_id, Some("Exact search failed".to_string()));
                format!("Error searching exact match: {e}")
            }
        }
    }

    pub async fn get_source_overview(&self, source_id: &str, rationale: Option<&str>) -> String {
        let clean_id = source_id.trim();
        let step_id = self.trace_recorder.start_step(
            "read",
            "Reading source",
            Some(clean_id.to_string()),
            clean_text(rationale),
        );

        let (source, title) = match self
            .resolve_scoped_source(
                &step_id,
                clean_id,
                "Invalid sourceId format. Please pass a valid UUID from the available sources list.",
            )
            .await
        {
            Ok(res) => res,
            Err(msg) => return msg,
        };

        let parsed_id = source.id;
        let total_chunks: i64 = match self
            .db
            .query(
                "SELECT count() FROM source_chunks WHERE notebook = $notebook AND source = $source GROUP ALL",
            )
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .bind(("source", rid("sources", parsed_id)))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => take_count(&mut res, 0).unwrap_or(0),
            Err(_) => 0,
        };

        let opening_chunks: Vec<SourceChunkRow> = match self
            .db
            .query(
                r#"
                SELECT id, source, notebook, chunk_index, title, link, content
                FROM source_chunks
                WHERE notebook = $notebook AND source = $source
                ORDER BY chunk_index ASC
                LIMIT $limit
                "#,
            )
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .bind(("source", rid("sources", parsed_id)))
            .bind(("limit", OPENING_CHUNKS_LIMIT))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => res
                .take::<Vec<DbSourceChunk>>(0)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| SourceChunkRow::try_from(r).ok())
                .collect(),
            Err(_) => Vec::new(),
        };

        let opening_docs: Vec<RetrievedDocument> = opening_chunks
            .into_iter()
            .map(RetrievedDocument::from)
            .collect();
        self.record_documents(&opening_docs);

        let type_str = source
            .r#type
            .as_deref()
            .and_then(SourceType::from_db_str)
            .map(|t| t.to_string())
            .unwrap_or_else(|| "null".to_string());

        let mut out = format!("Source: {title} ({type_str}) | Document ID: {parsed_id}");
        if total_chunks > 0 {
            out.push_str(&format!(" | Total chunks: {total_chunks}"));
        }
        out.push('\n');

        let has_summary = source
            .summary
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if let Some(summary) = source.summary.as_deref().filter(|s| !s.trim().is_empty()) {
            out.push_str(&format!("\nSummary:\n{}\n", summary.trim()));
        }
        if !opening_docs.is_empty() {
            out.push_str("\nOpening passages:\n");
            append_documents(&mut out, &opening_docs, None);
        }

        let summary_status = if has_summary {
            "Loaded summary & opening passages"
        } else if !opening_docs.is_empty() {
            "Loaded opening passages"
        } else {
            "No content available yet"
        };
        self.trace_recorder.complete_step_with_detail(
            &step_id,
            Some(title.clone()),
            Some(summary_status.to_string()),
            Some(vec![title]),
        );
        out
    }

    pub async fn read_source_chunks(
        &self,
        source_id: &str,
        start_chunk_index: Option<i32>,
        count: Option<i32>,
        rationale: Option<&str>,
    ) -> String {
        let clean_id = source_id.trim();
        let start = start_chunk_index.unwrap_or(0).max(0);
        let limit = count
            .unwrap_or(DEFAULT_READ_CHUNKS_COUNT)
            .clamp(1, MAX_READ_CHUNKS_COUNT);
        let end = start + limit - 1;

        let step_id = self.trace_recorder.start_step(
            "read",
            "Reading source chunks",
            Some(format!("{clean_id} [{start}-{end}]")),
            clean_text(rationale),
        );

        let (source, title) = match self
            .resolve_scoped_source(
                &step_id,
                clean_id,
                "Invalid sourceId format. Please pass a valid Document UUID.",
            )
            .await
        {
            Ok(res) => res,
            Err(msg) => return msg,
        };

        let parsed_id = source.id;
        let total_chunks: i64 = match self
            .db
            .query(
                "SELECT count() FROM source_chunks WHERE notebook = $notebook AND source = $source GROUP ALL",
            )
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .bind(("source", rid("sources", parsed_id)))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => take_count(&mut res, 0).unwrap_or(0),
            Err(_) => 0,
        };

        let chunks: Vec<SourceChunkRow> = match self
            .db
            .query(
                r#"
                SELECT id, source, notebook, chunk_index, title, link, content
                FROM source_chunks
                WHERE notebook = $notebook
                  AND source = $source
                  AND chunk_index >= $start
                  AND chunk_index <= $end
                ORDER BY chunk_index ASC
                "#,
            )
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .bind(("source", rid("sources", parsed_id)))
            .bind(("start", start))
            .bind(("end", end))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => res
                .take::<Vec<DbSourceChunk>>(0)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| SourceChunkRow::try_from(r).ok())
                .collect(),
            Err(_) => Vec::new(),
        };

        if chunks.is_empty() {
            let message = if total_chunks == 0 {
                "This source has no indexed chunks yet.".to_string()
            } else {
                format!(
                    "No chunks found in range [{start}-{end}]. Valid chunk indices for \"{title}\" are 0 to {}.",
                    total_chunks - 1
                )
            };
            self.trace_recorder.complete_step_with_detail(
                &step_id,
                Some(title.clone()),
                Some("No chunks in range".to_string()),
                Some(vec![title]),
            );
            return message;
        }

        let first_idx = chunks.first().unwrap().chunk_index;
        let last_idx = chunks.last().unwrap().chunk_index;
        let docs: Vec<RetrievedDocument> =
            chunks.into_iter().map(RetrievedDocument::from).collect();
        self.record_documents(&docs);

        let range_label = if first_idx == last_idx {
            format!("chunk {first_idx}")
        } else {
            format!("chunks {first_idx}-{last_idx}")
        };
        let detail_label = format!("{title} ({range_label})");
        let result_label = if total_chunks > 0 {
            format!("Loaded {} of {total_chunks} chunks", docs.len())
        } else {
            format!(
                "Loaded {} chunk{}",
                docs.len(),
                if docs.len() == 1 { "" } else { "s" }
            )
        };
        self.trace_recorder.complete_step_with_detail(
            &step_id,
            Some(detail_label),
            Some(result_label),
            Some(vec![title.clone()]),
        );

        let mut out = format!("Source: {title} | Document ID: {parsed_id} | Showing {range_label}");
        if total_chunks > 0 {
            out.push_str(&format!(" (total chunks: {total_chunks})"));
        }
        out.push_str("\n\n");
        append_documents(&mut out, &docs, None);
        out
    }

    pub async fn get_surrounding_chunks(
        &self,
        passage_id: &str,
        window: Option<i32>,
        rationale: Option<&str>,
    ) -> String {
        let clean_id = passage_id.trim();
        let clamped_window = window
            .unwrap_or(DEFAULT_SURROUNDING_WINDOW)
            .clamp(1, MAX_SURROUNDING_WINDOW);

        let step_id = self.trace_recorder.start_step(
            "read",
            "Reading surrounding context",
            Some(clean_id.to_string()),
            clean_text(rationale),
        );

        let Ok(parsed_chunk_id) = Uuid::parse_str(clean_id) else {
            self.trace_recorder
                .fail_step(&step_id, Some("Invalid passage ID".to_string()));
            return "Invalid passageId format. Please pass a valid passage UUID from a previous result.".to_string();
        };

        let anchor: Option<SourceChunkRow> = self
            .db
            .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
            .bind(("id", rid("source_chunks", parsed_chunk_id)))
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .await
            .ok()
            .and_then(|r| r.check().ok())
            .and_then(|mut r| r.take::<Option<DbSourceChunk>>(0).ok())
            .flatten()
            .and_then(|r| SourceChunkRow::try_from(r).ok());

        let Some(anchor) = anchor else {
            self.trace_recorder
                .fail_step(&step_id, Some("Passage not found".to_string()));
            return "Passage not found in this notebook.".to_string();
        };

        if !self.selected_source_ids.is_empty()
            && !self.selected_source_ids.contains(&anchor.source_id)
        {
            self.trace_recorder
                .fail_step(&step_id, Some("Source not in selection".to_string()));
            return "This passage belongs to a source outside the currently selected sources."
                .to_string();
        }

        let from = (anchor.chunk_index - clamped_window).max(0);
        let to = anchor.chunk_index + clamped_window;

        let chunks: Vec<SourceChunkRow> = match self
            .db
            .query(
                r#"
                SELECT id, source, notebook, chunk_index, title, link, content
                FROM source_chunks
                WHERE notebook = $notebook
                  AND source = $source
                  AND chunk_index >= $from
                  AND chunk_index <= $to
                ORDER BY chunk_index ASC
                "#,
            )
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .bind(("source", rid("sources", anchor.source_id)))
            .bind(("from", from))
            .bind(("to", to))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => res
                .take::<Vec<DbSourceChunk>>(0)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| SourceChunkRow::try_from(r).ok())
                .collect(),
            Err(_) => Vec::new(),
        };

        let first_idx = chunks
            .first()
            .map(|c| c.chunk_index)
            .unwrap_or(anchor.chunk_index);
        let last_idx = chunks
            .last()
            .map(|c| c.chunk_index)
            .unwrap_or(anchor.chunk_index);
        let docs: Vec<RetrievedDocument> =
            chunks.into_iter().map(RetrievedDocument::from).collect();
        self.record_documents(&docs);

        let title = resolve_title(Some(&anchor.title));
        self.trace_recorder.complete_step_with_detail(
            &step_id,
            Some(format!("{title} (around chunk {})", anchor.chunk_index)),
            Some(format!(
                "Loaded {} passage{}",
                docs.len(),
                if docs.len() == 1 { "" } else { "s" }
            )),
            Some(vec![title.clone()]),
        );

        let mut out = format!(
            "Surrounding passages from \"{title}\" | Document ID: {} | Chunks {first_idx}-{last_idx} (anchor chunk: {})\n\n",
            anchor.source_id, anchor.chunk_index
        );
        append_documents(&mut out, &docs, Some(&parsed_chunk_id.to_string()));
        out
    }

    pub async fn list_sources(
        &self,
        query: Option<&str>,
        group_id: Option<&str>,
        rationale: Option<&str>,
    ) -> String {
        let clean_query = clean_text(query);
        let clean_group_id = clean_text(group_id);
        let detail = clean_query
            .clone()
            .or_else(|| clean_group_id.as_ref().map(|g| format!("Group {g}")))
            .unwrap_or_else(|| "All scoped sources".to_string());

        let step_id = self.trace_recorder.start_step(
            "context",
            "Listing sources",
            Some(detail),
            clean_text(rationale),
        );

        let parsed_group_id = if let Some(ref g) = clean_group_id {
            match Uuid::parse_str(g) {
                Ok(id) => Some(id),
                Err(_) => {
                    self.trace_recorder
                        .fail_step(&step_id, Some("Invalid group ID".to_string()));
                    return "Invalid groupId format. Please pass a valid UUID or omit groupId."
                        .to_string();
                }
            }
        } else {
            None
        };

        let all_rows: Vec<SourceSummaryRow> = match self
            .db
            .query(
                r#"
                SELECT id, notebook, source_group, icon, title, is_converted_by_ai,
                       link, status, source_type, created_at, updated_at
                FROM sources
                WHERE notebook = $notebook
                ORDER BY created_at DESC
                "#,
            )
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => res
                .take::<Vec<DbSourceSummary>>(0)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| SourceSummaryRow::try_from(r).ok())
                .collect(),
            Err(e) => {
                self.trace_recorder
                    .fail_step(&step_id, Some("Failed to list sources".to_string()));
                return format!("Error listing sources: {e}");
            }
        };

        let all: Vec<SourceResponseDTO> = all_rows.iter().map(SourceResponseDTO::from).collect();
        let allowed: Option<HashSet<Uuid>> = if self.selected_source_ids.is_empty() {
            None
        } else {
            Some(self.selected_source_ids.iter().copied().collect())
        };

        let scoped: Vec<SourceResponseDTO> = all
            .into_iter()
            .filter(|s| s.status == SourceStatus::Ready)
            .filter(|s| allowed.as_ref().is_none_or(|set| set.contains(&s.id)))
            .collect();

        let groups: Vec<SourceGroupRow> = match self
            .db
            .query("SELECT * FROM source_groups WHERE notebook = $notebook ORDER BY created_at DESC")
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .await
            .and_then(|r| r.check())
        {
            Ok(mut res) => res
                .take::<Vec<DbSourceGroup>>(0)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|r| SourceGroupRow::try_from(r).ok())
                .collect(),
            Err(_) => Vec::new(),
        };

        let group_names: HashMap<Uuid, String> = groups
            .iter()
            .map(|g| (g.id, g.title.clone()))
            .collect();

        let lower_query = clean_query.as_deref().map(str::to_lowercase);
        let filtered: Vec<&SourceResponseDTO> = scoped
            .iter()
            .filter(|s| parsed_group_id.is_none() || s.group_id == parsed_group_id)
            .filter(|s| match &lower_query {
                None => true,
                Some(q) => {
                    s.title.to_lowercase().contains(q)
                        || s.link
                            .as_deref()
                            .map(|l| l.to_lowercase().contains(q))
                            .unwrap_or(false)
                }
            })
            .collect();

        let shown_count = filtered.len().min(MAX_LIST_SOURCES);
        self.trace_recorder.complete_step(
            &step_id,
            Some(format!(
                "Found {} source{}",
                filtered.len(),
                if filtered.len() == 1 { "" } else { "s" }
            )),
            Some(Vec::new()),
        );

        let mut out = String::new();
        if !groups.is_empty() {
            out.push_str(&format!("Source groups ({}):\n", groups.len()));
            for g in &groups {
                out.push_str(&format!(
                    "- Group ID: {} | Name: \"{}\"\n",
                    g.id, g.title
                ));
            }
            out.push('\n');
        }

        if filtered.is_empty() {
            out.push_str(&format!(
                "No matching sources found in scope (total scoped ready sources: {}).",
                scoped.len()
            ));
            return out;
        }

        out.push_str(&format!("Matching sources ({}):\n", filtered.len()));
        for s in filtered.iter().take(shown_count) {
            let type_str = s
                .source_type
                .map(|t| t.to_string())
                .unwrap_or_else(|| "null".to_string());
            out.push_str(&format!(
                "- Document ID: {} | Title: \"{}\" | Type: {}",
                s.id,
                resolve_title(Some(&s.title)),
                type_str
            ));
            if let Some(gid) = s.group_id {
                let gname = group_names
                    .get(&gid)
                    .cloned()
                    .unwrap_or_else(|| gid.to_string());
                out.push_str(&format!(" | Group: \"{gname}\" ({gid})"));
            }
            if let Some(link) = s.link.as_deref().filter(|l| !l.trim().is_empty()) {
                out.push_str(&format!(" | Link: {link}"));
            }
            out.push('\n');
        }
        if filtered.len() > shown_count {
            out.push_str(&format!(
                "... and {} more. Narrow your query or groupId to inspect the rest.\n",
                filtered.len() - shown_count
            ));
        }
        out
    }

    pub async fn get_notebook_overview(&self, rationale: Option<&str>) -> String {
        let step_id = self.trace_recorder.start_step(
            "context",
            "Checking notebook overview",
            None,
            clean_text(rationale),
        );

        let notebook: Option<NotebookRow> = self
            .db
            .query("SELECT * FROM ONLY $id")
            .bind(("id", rid("notebooks", self.notebook_id)))
            .await
            .ok()
            .and_then(|r| r.check().ok())
            .and_then(|mut r| r.take::<Option<DbNotebook>>(0).ok())
            .flatten()
            .and_then(|r| NotebookRow::try_from(r).ok());

        if let Some(nb) = notebook
            && let Some(summary) = nb.summary.as_deref().filter(|s| !s.trim().is_empty()) {
                self.trace_recorder.complete_step(
                    &step_id,
                    Some("Loaded notebook summary".to_string()),
                    Some(Vec::new()),
                );
                let mut sb = format!("Notebook summary:\n{}", summary.trim());
                if let Some(topics) = nb
                    .summary_topics
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                {
                    sb.push_str(&format!("\n\nMain topics: {topics}"));
                }
                return sb;
            }

        let fallback = self.notebook_context.get_context(self.notebook_id, 5).await;
        if !fallback.trim().is_empty() {
            self.trace_recorder.complete_step(
                &step_id,
                Some("Loaded key excerpts".to_string()),
                Some(Vec::new()),
            );
            return format!("Notebook key excerpts:\n{fallback}");
        }

        self.trace_recorder.complete_step(
            &step_id,
            Some("No overview available".to_string()),
            Some(Vec::new()),
        );
        "No notebook overview summary is available yet.".to_string()
    }

    pub fn calculate(&self, expression: &str, rationale: Option<&str>) -> String {
        let clean_expr = expression.trim();
        let detail = if clean_expr.is_empty() {
            "Expression".to_string()
        } else {
            clean_expr.to_string()
        };
        let step_id = self.trace_recorder.start_step(
            "calculate",
            "Calculating",
            Some(detail),
            clean_text(rationale),
        );

        match math_eval::evaluate(clean_expr) {
            Ok(eval) => {
                self.trace_recorder.complete_step(
                    &step_id,
                    Some(format!("= {}", eval.formatted)),
                    Some(Vec::new()),
                );
                format!("Expression: {clean_expr}\nResult: {}", eval.formatted)
            }
            Err(err) => {
                self.trace_recorder.fail_step(&step_id, Some(err.clone()));
                format!("Could not evaluate expression: {err}")
            }
        }
    }

    pub async fn get_learning_memory(
        &self,
        topic: Option<&str>,
        rationale: Option<&str>,
    ) -> String {
        let clean_topic = clean_text(topic);
        let clean_rationale = clean_text(rationale);
        let step_id = self.trace_recorder.start_step(
            "memory",
            "Checking learning memory",
            clean_topic.clone(),
            clean_rationale,
        );

        let result = self
            .learning_memory
            .query_memory_for_tool(self.notebook_id, clean_topic.as_deref())
            .await;
        self.trace_recorder
            .complete_step(&step_id, Some(result.step_summary), Some(Vec::new()));
        result.content
    }

    pub async fn update_learning_progress(
        &self,
        mastered_concepts: Option<&[String]>,
        struggling_concepts: Option<&[String]>,
        observed_note: Option<&str>,
        rationale: Option<&str>,
    ) -> String {
        let clean_mastered = normalize_concept_list(mastered_concepts);
        let clean_struggling = normalize_concept_list(struggling_concepts);
        let clean_note = clean_text(observed_note);

        if clean_mastered.is_empty() && clean_struggling.is_empty() && clean_note.is_none() {
            return "No learning progress changes were provided.".to_string();
        }

        let mut summary_parts = Vec::new();
        if !clean_mastered.is_empty() {
            summary_parts.push(format!("mastered: {}", clean_mastered.join(", ")));
        }
        if !clean_struggling.is_empty() {
            summary_parts.push(format!("needs review: {}", clean_struggling.join(", ")));
        }
        if clean_note.is_some() && summary_parts.is_empty() {
            summary_parts.push("saved study note".to_string());
        }
        let detail = summary_parts.join(" · ");

        let step_id = self.trace_recorder.start_step(
            "memory",
            "Updating learning memory",
            Some(detail.clone()),
            clean_text(rationale),
        );

        match self
            .learning_memory
            .apply_tutor_observation(
                self.notebook_id,
                Some(&clean_mastered),
                Some(&clean_struggling),
                clean_note.as_deref(),
            )
            .await
        {
            Ok(_) => {
                let total = clean_mastered.len() + clean_struggling.len();
                let label = if total > 0 {
                    format!("Saved {total} concept{}", if total == 1 { "" } else { "s" })
                } else {
                    "Saved note".to_string()
                };
                self.trace_recorder
                    .complete_step(&step_id, Some(label), Some(Vec::new()));
                format!("Learning memory updated ({detail}).")
            }
            Err(e) => {
                self.trace_recorder
                    .fail_step(&step_id, Some("Could not update learning memory".to_string()));
                format!("Could not update learning memory: {e}")
            }
        }
    }

    fn parse_scoped_source_id(
        &self,
        step_id: &str,
        clean_id: &str,
        invalid_msg: &str,
    ) -> Result<Uuid, String> {
        let Ok(parsed_id) = Uuid::parse_str(clean_id) else {
            self.trace_recorder
                .fail_step(step_id, Some("Invalid source ID".to_string()));
            return Err(invalid_msg.to_string());
        };
        if !self.selected_source_ids.is_empty() && !self.selected_source_ids.contains(&parsed_id) {
            self.trace_recorder
                .fail_step(step_id, Some("Source not in selection".to_string()));
            return Err("This source is not among the currently selected sources.".to_string());
        }
        Ok(parsed_id)
    }

    async fn resolve_scoped_source(
        &self,
        step_id: &str,
        clean_id: &str,
        invalid_msg: &str,
    ) -> Result<(SourceRow, String), String> {
        let parsed_id = self.parse_scoped_source_id(step_id, clean_id, invalid_msg)?;
        let source: Option<SourceRow> = self
            .db
            .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
            .bind(("id", rid("sources", parsed_id)))
            .bind(("notebook", rid("notebooks", self.notebook_id)))
            .await
            .ok()
            .and_then(|r| r.check().ok())
            .and_then(|mut r| r.take::<Option<DbSource>>(0).ok())
            .flatten()
            .and_then(|r| SourceRow::try_from(r).ok());

        let Some(source) = source else {
            self.trace_recorder
                .fail_step(step_id, Some("Source not found".to_string()));
            return Err("Source not found in this notebook.".to_string());
        };
        let title = resolve_title(Some(&source.title));
        Ok((source, title))
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_search_step(
        &self,
        step_id: &str,
        docs: Vec<RetrievedDocument>,
        noun_singular: &str,
        noun_plural: &str,
        empty_step_result: &str,
        empty_response: &str,
        header_template: &str,
    ) -> String {
        self.record_documents(&docs);

        let source_titles = extract_distinct_titles(&docs);
        let result_summary = if docs.is_empty() {
            empty_step_result.to_string()
        } else {
            format!(
                "Found {} {}",
                docs.len(),
                if docs.len() == 1 {
                    noun_singular
                } else {
                    noun_plural
                }
            )
        };
        self.trace_recorder
            .complete_step(step_id, Some(result_summary), Some(source_titles));

        if docs.is_empty() {
            return empty_response.to_string();
        }

        let header = header_template.replace("{n}", &docs.len().to_string());
        let mut out = format!("{header}\n\n");
        append_documents(&mut out, &docs, None);
        out
    }

    fn record_documents(&self, docs: &[RetrievedDocument]) {
        let mut order = self.collected_order.lock();
        let mut map = self.collected_docs.lock();
        for doc in docs {
            if !map.contains_key(&doc.id) {
                order.push(doc.id.clone());
                map.insert(doc.id.clone(), doc.clone());
            }
        }
    }
}

fn tool_def(name: &str, description: &str, parameters: Value) -> AiToolDefinition {
    AiToolDefinition {
        tool_type: "function",
        function: AiFunctionDefinition {
            name: name.to_string(),
            description: description.to_string(),
            parameters,
        },
    }
}

fn append_documents(out: &mut String, docs: &[RetrievedDocument], anchor_passage_id: Option<&str>) {
    for doc in docs {
        out.push_str(&format!(
            "Source ID: {} | Document ID: {} | Chunk: {} | Title: {}",
            doc.id, doc.source_id, doc.chunk_index, doc.title
        ));
        if anchor_passage_id.is_some_and(|aid| aid == doc.id) {
            out.push_str(" [ANCHOR PASSAGE]");
        }
        out.push_str(&format!("\n{}\n---------------------\n", doc.text));
    }
}

fn extract_distinct_titles(docs: &[RetrievedDocument]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut titles = Vec::new();
    for doc in docs {
        let trimmed = doc.title.trim();
        if !trimmed.is_empty() && trimmed != "null" && seen.insert(trimmed.to_string()) {
            titles.push(trimmed.to_string());
            if titles.len() >= 4 {
                break;
            }
        }
    }
    titles
}

fn resolve_title(title: Option<&str>) -> String {
    title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or("Untitled")
        .to_string()
}

fn clean_text(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn arg_str(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn arg_i32(args: &Value, key: &str) -> Option<i32> {
    args.get(key)
        .and_then(|v| v.as_i64().map(|n| n as i32))
}

fn arg_str_list(args: &Value, key: &str) -> Option<Vec<String>> {
    args.get(key).and_then(Value::as_array).map(|arr| {
        arr.iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect()
    })
}
