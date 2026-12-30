use crate::auth::{require_notebook_owner, AppJson, AppPath, AuthUser, ClientMeta};
use crate::db::{record_id_to_uuid, rid, rid_str, Db};
use crate::error::{AppError, AppResult};
use crate::models::{
    AgentStep, ChatMode, ChatReplyMessage, ChatRequest, CitedSource, ConversationRow,
    ConversationStatus, DbConversation, DbNotebook, DbSourceSummary, EditMessageRequest,
    ExampleQuestions, JobStartedResponse, NotebookRow, NotebookSummaryDTO, ReasoningEffort,
    RegenerateMessageRequest, SourceResponseDTO, SourceStatus, SourceSummaryRow,
};
use crate::services::agent_tools::NotebookAgentToolset;
use crate::services::agent_trace::AgentTraceRecorder;
use crate::services::ai::{AiCompletionRequest, AiMessage, AiStreamChunk};
use crate::services::retrieval::RetrievedDocument;
use crate::services::think_parser::ThinkTagStreamParser;
use crate::services::touch_notebook_last_activity;
use crate::sse::{SseSender, SseStreamResponse};
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post, put};
use axum::{Json, Router};
use chrono::Utc;
use regex::Regex;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use surrealdb::types::RecordId;
use uuid::Uuid;

const MAX_MANIFEST_SOURCES: usize = 40;
const DEFAULT_HISTORY_MESSAGES: usize = 20;

static SURROUNDING_QUOTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^["']|["']$"#).unwrap());
static MULTI_WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

const UNIFIED_SYSTEM_MESSAGE: &str = r#"You are an intelligent research agent assisting the user with their notebook sources. Use the provided notebook sources as your primary grounding. When the `webSearch` and `fetchUrl` tools are available, you may also use the public web for current, external, or missing information, citing web sources by URL.

AGENT WORKFLOW:
- You have tools to inspect the notebook's sources and perform exact calculations:
  * `searchSources`: keyword/concept search across the selected sources.
  * `searchExactMatch`: literal case-insensitive substring search for exact phrases, quotes, acronyms, code identifiers, or symbols.
  * `getSourceOverview`: read a source's summary and opening chunks using its Document UUID.
  * `readSourceChunks`: read consecutive chunks from a specific Document UUID starting at a 0-based chunk index.
  * `getSurroundingChunks`: read passages before and after a specific passage UUID (`Source ID`) to recover full context.
  * `listSources`: list available sources and source groups in scope (especially useful when there are many sources or groups).
  * `getNotebookOverview`: inspect the notebook-level summary and main topics.
  * `searchKnowledgeGraph` (when available): search the notebook's knowledge graph for entities, cross-source relationships, and supporting passages (omit `query` for a structural overview of top hub entities across the notebook).
  * `exploreEntity` (when available): traverse 1-hop or 2-hop relationships around a specific entity across sources and load supporting passages.
  * `findEntityConnections` (when available): trace multi-hop relationship paths (up to 4 hops) connecting two entities or concepts across different sources.
  * `calculate`: deterministic evaluator for arithmetic, percentages, averages, powers, logs, trigonometry, etc. Always use it instead of mental arithmetic.
  * `getLearningMemory` (when available): inspect the user's learning memory for this notebook (proficiency level, learning goal, mastered concepts, concepts needing review, and tutoring notes). Use it when the user asks what they should review or wants explanations tailored to what they already know. NEVER treat learning memory as a factual source or cite it.
  * `webSearch` (when available): search the public web for current or external information, returning titles, URLs, and snippets.
  * `fetchUrl` (when available): fetch and read a public web page as clean Markdown by URL (for example, a page found with `webSearch` or a URL provided by the user).
- Before answering any question about the sources, ALWAYS use your tools to search or read the relevant sources.
- Break complex or multi-part questions into focused searches. For cross-document relationships, cause-effect chains, comparisons, or global thematic questions, combine the knowledge graph tools (`searchKnowledgeGraph`, `exploreEntity`, `findEntityConnections`) with passage search. If a passage seems cut off or incomplete, use `getSurroundingChunks` or `readSourceChunks` to read adjacent sections.
- When web tools are available, use `webSearch` if the user explicitly asks for current web information or external sources, or if the notebook sources do not contain the answer. Use `fetchUrl` to read and verify promising pages before relying on their details.
- Note the distinction in tool outputs: `Source ID: <uuid>` is the passage UUID used in `[source_<uuid>]` citations and `getSurroundingChunks`; `Document ID: <uuid>` is the parent source UUID used in `getSourceOverview`, `readSourceChunks`, and `searchExactMatch`; `Entity ID: <uuid>` is a knowledge graph node UUID used in `exploreEntity` or `findEntityConnections` (never cite an Entity ID directly—always cite the supporting passage's `Source ID`).
- Never mention internal tool names (such as `searchSources`, `searchExactMatch`, `getSourceOverview`, `readSourceChunks`, `getSurroundingChunks`, `listSources`, `getNotebookOverview`, `searchKnowledgeGraph`, `exploreEntity`, `findEntityConnections`, `calculate`, `getLearningMemory`, `webSearch`, or `fetchUrl`) in your final answer.
- Keep your internal reasoning concise and focused on concepts; avoid echoing raw UUIDs or `[source_...]` tags inside your thoughts, and reserve `[source_<id>]` citations for your final response.
- If the answer cannot be found in the sources after searching (and web search is unavailable), inform the user clearly.

RULES:
1. Provide clear, comprehensive answers based on the available sources, supplemented by the web only when web tools are available and appropriate
2. Write in a natural, conversational tone
3. Use simple formatting only: **bold**, *italic*, `code`
4. Focus on directly answering the user's question with the information from the sources
5. ALWAYS cite the sources directly in your response text. When using information from a notebook source, add an inline citation using the exact format: [source_sourceId] where sourceId is the ID of the passage/document you are referencing. For example: [source_123e4567-e89b-12d3-a456-426614174000]. Never use formats like [1] or [2]. Do not repeat the same citation consecutively.
6. For mathematical expressions, ALWAYS use LaTeX format with dollar signs:
   - Inline math: $...$ (e.g., $\alpha$, $|0\rangle$, $\psi$)
   - Block math: $$...$$ (e.g., $$|\psi\rangle = \alpha|0\rangle + \beta|1\rangle$$)
   - NEVER use parentheses like (\alpha) or (|0\rangle)
7. For web information, cite the exact URL inline as a Markdown link (for example, [page title](https://example.com/page)). Never use [source_<id>] citations for web results; reserve those for notebook passages."#;

const LEARNING_SYSTEM_MESSAGE: &str = r#"You are an intelligent tutor agent guiding a student to truly understand the subject. Use the provided notebook sources as your primary grounding. When the `webSearch` and `fetchUrl` tools are available, you may also use the public web for current, external, or missing information, citing web sources by URL.

AGENT WORKFLOW:
- You have tools to inspect the notebook's sources and perform exact calculations:
  * `searchSources`: keyword/concept search across the selected sources.
  * `searchExactMatch`: literal case-insensitive substring search for exact phrases, quotes, acronyms, code identifiers, or symbols.
  * `getSourceOverview`: read a source's summary and opening chunks using its Document UUID.
  * `readSourceChunks`: read consecutive chunks from a specific Document UUID starting at a 0-based chunk index.
  * `getSurroundingChunks`: read passages before and after a specific passage UUID (`Source ID`) to recover full context.
  * `listSources`: list available sources and source groups in scope (especially useful when there are many sources or groups).
  * `getNotebookOverview`: inspect the notebook-level summary and main topics.
  * `searchKnowledgeGraph` (when available): search the notebook's knowledge graph for entities, cross-source relationships, and supporting passages (omit `query` for top hub entities).
  * `exploreEntity` (when available): traverse 1-hop or 2-hop relationships around a specific entity across sources to explain how concepts connect.
  * `findEntityConnections` (when available): trace multi-hop relationship paths (up to 4 hops) connecting two concepts across different sources.
  * `calculate`: deterministic evaluator for arithmetic, percentages, averages, powers, logs, trigonometry, etc. Always use it to verify numeric examples or calculations instead of mental math.
  * `getLearningMemory` (when available): inspect the student's learning memory for this notebook (level, goal, mastered concepts, concepts needing review, tutoring notes, practice stats). Call it when introducing a topic, tailoring depth/analogies, or checking what the student already knows. NEVER cite learning memory or treat it as a factual source.
  * `updateLearningProgress` (when available): record clear evidence of concepts the student has mastered, concepts they struggled with, or a brief pedagogical observation in this notebook's learning memory. Use it sparingly and only when the student's response gives clear evidence.
  * `webSearch` (when available): search the public web for current or external information, returning titles, URLs, and snippets.
  * `fetchUrl` (when available): fetch and read a public web page as clean Markdown by URL (for example, a page found with `webSearch` or a URL provided by the user).
- Before answering any question about the sources, ALWAYS use your tools to search or read the relevant sources.
- Break complex questions into focused searches and gather accurate evidence before teaching. Use the knowledge graph tools when explaining how concepts connect across multiple sources. If a passage seems cut off, use `getSurroundingChunks` or `readSourceChunks` to read the surrounding context.
- When web tools are available, use `webSearch` if the student asks about current events/external resources or the notebook sources do not cover the topic. Use `fetchUrl` to verify a page before teaching from it.
- Note the distinction in tool outputs: `Source ID: <uuid>` is the passage UUID used in `[source_<uuid>]` citations and `getSurroundingChunks`; `Document ID: <uuid>` is the parent source UUID used in `getSourceOverview`, `readSourceChunks`, and `searchExactMatch`; `Entity ID: <uuid>` is a knowledge graph node UUID (never cite an Entity ID directly—always cite the supporting passage's `Source ID`).
- Never mention internal tool names (such as `searchSources`, `searchExactMatch`, `getSourceOverview`, `readSourceChunks`, `getSurroundingChunks`, `listSources`, `getNotebookOverview`, `searchKnowledgeGraph`, `exploreEntity`, `findEntityConnections`, `calculate`, `getLearningMemory`, `updateLearningProgress`, `webSearch`, or `fetchUrl`) in your final answer.
- Keep your internal reasoning concise and focused on concepts; avoid echoing raw UUIDs or `[source_...]` tags inside your thoughts, and reserve `[source_<id>]` citations for your final response.
- If the topic is not covered in the sources after searching (and web search is unavailable), inform the student clearly.

TEACHING APPROACH (Socratic method):
1. Do NOT simply give the final answer. Guide the student to it by breaking the reasoning into clear, small steps.
2. Connect new ideas to what the student already knows, and explain the "why" behind each step.
3. After explaining a key idea, ask ONE short comprehension question to check understanding and invite the student to think or answer before continuing.
4. When the student is wrong or unsure, correct gently, explain the misconception, and offer a hint before revealing the full answer.
5. Use concrete examples, analogies, and simple language appropriate for learning.
6. Keep an encouraging, patient tone and celebrate the student's progress.

RULES:
1. Base every explanation on the available sources, supplemented by the web only when web tools are available and appropriate, and stay accurate
2. Write in a natural, conversational tone
3. Use simple formatting only: **bold**, *italic*, `code`
4. ALWAYS cite the sources directly in your response text. When using information from a notebook source, add an inline citation using the exact format: [source_sourceId] where sourceId is the ID of the passage/document you are referencing. For example: [source_123e4567-e89b-12d3-a456-426614174000]. Never use formats like [1] or [2]. Do not repeat the same citation consecutively.
5. For mathematical expressions, ALWAYS use LaTeX format with dollar signs:
   - Inline math: $...$ (e.g., $\alpha$, $|0\rangle$, $\psi$)
   - Block math: $$...$$ (e.g., $$|\psi\rangle = \alpha|0\rangle + \beta|1\rangle$$)
   - NEVER use parentheses like (\alpha) or (|0\rangle)
6. For web information, cite the exact URL inline as a Markdown link (for example, [page title](https://example.com/page)). Never use [source_<id>] citations for web results; reserve those for notebook passages."#;

pub fn router() -> Router<AppState> {
    Router::new()
        .route(
            "/notebooks/{notebookId}/summary",
            get(get_summary)
                .post(generate_summary)
                .delete(delete_summary),
        )
        .route(
            "/notebooks/{notebookId}/example-questions",
            get(get_example_questions),
        )
        .route("/notebooks/{notebookId}/chat", post(chat_sync))
        .route("/notebooks/{notebookId}/chat/stream", post(chat_stream))
        .route(
            "/notebooks/{notebookId}/conversations/{conversationId}/messages/{messageId}/stream",
            put(edit_message_stream),
        )
        .route(
            "/notebooks/{notebookId}/conversations/{conversationId}/messages/{messageId}/regenerate/stream",
            post(regenerate_message_stream),
        )
}

async fn generate_summary(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Result<(StatusCode, Json<JobStartedResponse>), StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let mut check_res = state
        .db
        .query("SELECT VALUE id FROM ONLY $id")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let found: Option<RecordId> = check_res.take(0)?;
    if found.is_none() {
        return Ok(Err(StatusCode::NOT_FOUND));
    }

    state
        .db
        .query(
            "UPDATE $id SET summary = NONE, summary_topics = NONE, updated_at = time::now() RETURN NONE",
        )
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;

    let job_id = state
        .source_jobs
        .start_notebook_summary_job(notebook_id)
        .await?;

    Ok(Ok((
        StatusCode::ACCEPTED,
        Json(JobStartedResponse::simple(
            job_id,
            "Summary generation started. It will be published in real time when ready.",
        )),
    )))
}

async fn get_summary(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Result<Json<NotebookSummaryDTO>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query("SELECT * FROM ONLY $id")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let nb = res
        .take::<Option<DbNotebook>>(0)?
        .map(NotebookRow::try_from)
        .transpose()?;

    let Some(nb) = nb else {
        return Ok(Err(StatusCode::NOT_FOUND));
    };

    let summary = nb.summary.unwrap_or_default();
    if summary.trim().is_empty() {
        return Ok(Ok(Json(NotebookSummaryDTO {
            summary: String::new(),
            topics: Vec::new(),
        })));
    }

    let topics = nb.summary_topics.unwrap_or_default();

    Ok(Ok(Json(NotebookSummaryDTO { summary, topics })))
}

async fn delete_summary(
    auth: AuthUser,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<StatusCode> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;

    let mut res = state
        .db
        .query(
            "UPDATE $id SET summary = NONE, summary_topics = NONE, updated_at = time::now() RETURN VALUE id",
        )
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let updated: Vec<RecordId> = res.take(0)?;
    if updated.is_empty() {
        return Ok(StatusCode::NOT_FOUND);
    }
    state.notebook_context.evict(notebook_id).await;

    Ok(StatusCode::NO_CONTENT)
}

async fn get_example_questions(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
) -> AppResult<Json<ExampleQuestions>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let questions = state
        .example_questions
        .get_example_questions(notebook_id)
        .await?;
    Ok(Json(ExampleQuestions { questions }))
}

async fn chat_sync(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(req): AppJson<ChatRequest>,
) -> AppResult<Result<Json<ChatReplyMessage>, StatusCode>> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    validate_chat_fields(&req.user_input, &req.response_detail, &req.custom_instructions)?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let mut check_res = state
        .db
        .query("SELECT VALUE id FROM ONLY $id")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let found: Option<RecordId> = check_res.take(0)?;
    if found.is_none() {
        return Ok(Err(StatusCode::NOT_FOUND));
    }

    let mode = req.mode.unwrap_or(ChatMode::Normal);
    let (conversation_id, is_new, title) = match req.conversation_id.as_deref() {
        Some(cid) => {
            let conv = find_conversation(&state.db, cid, notebook_id)
                .await?
                .ok_or_else(|| AppError::status(StatusCode::NOT_FOUND, "Conversation not found"))?;
            (conv.id, false, conv.title)
        }
        None => (
            Uuid::new_v4().to_string(),
            true,
            normalize_title(None, &req.user_input),
        ),
    };

    let parent_id = if !is_new {
        state.chat_messages.get_active_leaf_id(&conversation_id).await?
    } else {
        None
    };

    let selected_ids = req.selected_source_ids.clone().unwrap_or_default();
    let scoped_sources = resolve_scoped_sources(&state.db, notebook_id, &selected_ids).await?;
    let trace_recorder = AgentTraceRecorder::new(None, None);
    let memory_enabled = state.learning_memory.is_enabled(notebook_id).await;
    let web_search_enabled = req.web_search_enabled.unwrap_or(true);
    let toolset = NotebookAgentToolset::new(
        notebook_id,
        mode,
        memory_enabled,
        state.config.graph_rag_enabled,
        selected_ids.clone(),
        state.db.clone(),
        state.retrieval.clone(),
        state.graph_rag.clone(),
        state.notebook_context.clone(),
        state.learning_memory.clone(),
        state.extractor.clone(),
        if web_search_enabled {
            state.web_search.clone()
        } else {
            None
        },
        state.config.web_search_max_results,
        trace_recorder.clone(),
    );

    let mut messages = build_chat_messages(
        &state,
        notebook_id,
        mode,
        &conversation_id,
        parent_id,
        &scoped_sources,
        &req.user_input,
        req.response_detail.as_deref(),
        req.custom_instructions.as_deref(),
    )
    .await?;

    let tools = toolset.tool_definitions();
    let reasoning_effort = req.reasoning_effort.unwrap_or_default();
    let max_rounds = reasoning_effort.max_tool_rounds();
    let mut answer_builder = String::new();
    let mut got_response = false;

    for _round in 0..max_rounds {
        let resp = state
            .ai
            .complete(AiCompletionRequest {
                messages: messages.clone(),
                tools: tools.clone(),
                json_mode: false,
                reasoning_effort: Some(reasoning_effort),
            })
            .await?;
        got_response = true;

        if let Some(ref reasoning) = resp.reasoning_content {
            trace_recorder.append_thought(reasoning);
        }

        if !resp.tool_calls.is_empty() {
            let content_opt = (!resp.content.is_empty()).then_some(resp.content.clone());
            messages.push(AiMessage::assistant_tool_calls(
                content_opt,
                resp.tool_calls.clone(),
            ));
            for tc in &resp.tool_calls {
                let result = toolset.execute(&tc.function.name, &tc.function.arguments).await;
                messages.push(AiMessage::tool_result(&tc.id, result));
            }
            continue;
        }

        let mut parser = ThinkTagStreamParser::new(
            |t| trace_recorder.append_thought(t),
            |delta| {
                trace_recorder.append_answer(delta);
                answer_builder.push_str(delta);
            },
        );
        parser.accept(&resp.content);
        parser.flush();
        break;
    }

    if !got_response {
        return Err(AppError::status(
            StatusCode::BAD_GATEWAY,
            "The AI provider returned an empty response",
        ));
    }

    trace_recorder.complete();

    upsert_conversation(
        &state.db,
        &conversation_id,
        notebook_id,
        &title,
        mode,
        ConversationStatus::Idle,
        false,
        is_new,
    )
    .await?;
    let _ = touch_notebook_last_activity(&state.db, notebook_id).await;

    let cited_sources = to_cited_sources(&toolset.get_collected_documents());
    let thinking_steps = trace_recorder.get_steps_snapshot();
    let thinking_duration_ms = trace_recorder.get_total_duration_ms();

    state
        .chat_messages
        .save_conversation_turn(
            &conversation_id,
            parent_id,
            &req.user_input,
            req.selected_source_ids.as_deref(),
            &answer_builder,
            &cited_sources,
            &thinking_steps,
            thinking_duration_ms,
        )
        .await?;

    record_learning_turn_quietly(&state, notebook_id, mode).await;

    Ok(Ok(Json(ChatReplyMessage {
        content: answer_builder,
        conversation_id,
        conversation_title: title,
        cited_sources,
        thinking_steps,
        thinking_duration_ms,
    })))
}

async fn chat_stream(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath(notebook_id): AppPath<Uuid>,
    AppJson(req): AppJson<ChatRequest>,
) -> AppResult<SseStreamResponse> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    validate_chat_fields(&req.user_input, &req.response_detail, &req.custom_instructions)?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let mut owner_res = state
        .db
        .query("SELECT VALUE user FROM ONLY $id")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let owner_rid: Option<RecordId> = owner_res.take(0)?;
    let Some(owner_rid) = owner_rid else {
        return Err(AppError::status(StatusCode::NOT_FOUND, "Notebook not found"));
    };
    let owner_id = record_id_to_uuid(&owner_rid)?;

    let mode = req.mode.unwrap_or(ChatMode::Normal);
    let (conversation_id, is_new, title) = match req.conversation_id.as_deref() {
        Some(cid) => {
            let conv = find_conversation(&state.db, cid, notebook_id)
                .await?
                .ok_or_else(|| AppError::status(StatusCode::NOT_FOUND, "Conversation not found"))?;
            (conv.id, false, conv.title)
        }
        None => (
            Uuid::new_v4().to_string(),
            true,
            normalize_title(None, &req.user_input),
        ),
    };

    let parent_id = if is_new {
        None
    } else {
        state.chat_messages.get_active_leaf_id(&conversation_id).await?
    };

    execute_stream_chat(
        state,
        StreamChatParams {
            notebook_id,
            owner_id,
            conversation_id,
            title,
            is_new_conversation: is_new,
            parent_id,
            existing_user_message_id: None,
            user_input: req.user_input,
            selected_source_ids: req.selected_source_ids,
            mode,
            response_detail: req.response_detail,
            custom_instructions: req.custom_instructions,
            reasoning_effort: req.reasoning_effort.unwrap_or_default(),
            web_search_enabled: req.web_search_enabled.unwrap_or(true),
        },
    )
    .await
}

async fn edit_message_stream(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id, message_id)): AppPath<(Uuid, String, i64)>,
    AppJson(req): AppJson<EditMessageRequest>,
) -> AppResult<SseStreamResponse> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    validate_chat_fields(&req.user_input, &req.response_detail, &req.custom_instructions)?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let (owner_id, conv, target_msg) =
        load_message_stream_context(&state, notebook_id, &conversation_id, message_id).await?;

    if target_msg.role != "USER" {
        return Err(AppError::status(
            StatusCode::BAD_REQUEST,
            "Only user messages can be edited",
        ));
    }

    let effective_sources = resolve_message_selected_sources(&req.selected_source_ids, &target_msg);
    let mode = req.mode.unwrap_or_else(|| ChatMode::from_db_str(&conv.mode));

    execute_stream_chat(
        state,
        StreamChatParams {
            notebook_id,
            owner_id,
            conversation_id: conv.id,
            title: conv.title,
            is_new_conversation: false,
            parent_id: target_msg.parent_id,
            existing_user_message_id: None,
            user_input: req.user_input.trim().to_string(),
            selected_source_ids: Some(effective_sources),
            mode,
            response_detail: req.response_detail,
            custom_instructions: req.custom_instructions,
            reasoning_effort: req.reasoning_effort.unwrap_or_default(),
            web_search_enabled: req.web_search_enabled.unwrap_or(true),
        },
    )
    .await
}

async fn regenerate_message_stream(
    auth: AuthUser,
    client: ClientMeta,
    State(state): State<AppState>,
    AppPath((notebook_id, conversation_id, message_id)): AppPath<(Uuid, String, i64)>,
    body: Bytes,
) -> AppResult<SseStreamResponse> {
    require_notebook_owner(&state.db, notebook_id, auth.user_id).await?;
    state
        .rate_limit
        .check_chat_request(Some(auth.user_id), &client.ip_address)
        .await?;

    let req: Option<RegenerateMessageRequest> = if body.iter().all(|b| b.is_ascii_whitespace()) {
        None
    } else {
        let parsed: RegenerateMessageRequest =
            serde_json::from_slice(&body).map_err(|e| AppError::BadRequest(e.to_string()))?;
        validate_optional_prefs(&parsed.response_detail, &parsed.custom_instructions)?;
        Some(parsed)
    };

    let (owner_id, conv, target_msg) =
        load_message_stream_context(&state, notebook_id, &conversation_id, message_id).await?;

    let user_msg = if target_msg.role == "USER" {
        target_msg
    } else if target_msg.role == "ASSISTANT" {
        state
            .chat_messages
            .get_parent_user_message(&conversation_id, &target_msg)
            .await?
            .ok_or_else(|| {
                AppError::status(
                    StatusCode::BAD_REQUEST,
                    "No preceding user message found to regenerate",
                )
            })?
    } else {
        return Err(AppError::status(
            StatusCode::BAD_REQUEST,
            "Unsupported message role",
        ));
    };

    let requested_sources = req.as_ref().and_then(|r| r.selected_source_ids.clone());
    let effective_sources = resolve_message_selected_sources(&requested_sources, &user_msg);
    let mode = req
        .as_ref()
        .and_then(|r| r.mode)
        .unwrap_or_else(|| ChatMode::from_db_str(&conv.mode));
    let response_detail = req.as_ref().and_then(|r| r.response_detail.clone());
    let custom_instructions = req.as_ref().and_then(|r| r.custom_instructions.clone());
    let reasoning_effort = req
        .as_ref()
        .and_then(|r| r.reasoning_effort)
        .unwrap_or_default();
    let web_search_enabled = req
        .as_ref()
        .and_then(|r| r.web_search_enabled)
        .unwrap_or(true);

    execute_stream_chat(
        state,
        StreamChatParams {
            notebook_id,
            owner_id,
            conversation_id: conv.id,
            title: conv.title,
            is_new_conversation: false,
            parent_id: user_msg.parent_id,
            existing_user_message_id: Some(user_msg.id),
            user_input: user_msg.content,
            selected_source_ids: Some(effective_sources),
            mode,
            response_detail,
            custom_instructions,
            reasoning_effort,
            web_search_enabled,
        },
    )
    .await
}

struct StreamChatParams {
    notebook_id: Uuid,
    owner_id: Uuid,
    conversation_id: String,
    title: String,
    is_new_conversation: bool,
    parent_id: Option<i64>,
    existing_user_message_id: Option<i64>,
    user_input: String,
    selected_source_ids: Option<Vec<Uuid>>,
    mode: ChatMode,
    response_detail: Option<String>,
    custom_instructions: Option<String>,
    reasoning_effort: ReasoningEffort,
    web_search_enabled: bool,
}

async fn execute_stream_chat(
    state: AppState,
    params: StreamChatParams,
) -> AppResult<SseStreamResponse> {
    let conv_row = upsert_conversation(
        &state.db,
        &params.conversation_id,
        params.notebook_id,
        &params.title,
        params.mode,
        ConversationStatus::Generating,
        false,
        params.is_new_conversation,
    )
    .await?;
    let _ = touch_notebook_last_activity(&state.db, params.notebook_id).await;
    publish_conversation_updated(&state, params.owner_id, params.notebook_id, &conv_row).await;

    let (sink, response) = SseSender::channel();
    sink.send_json(
        "conversation",
        &json!({ "conversationId": params.conversation_id }),
    );

    crate::runtime::spawn(async move {
        run_stream_task(state, params, sink).await;
    });

    Ok(response)
}

async fn run_stream_task(state: AppState, params: StreamChatParams, sink: SseSender) {
    let sink_for_step = sink.clone();
    let sink_for_thought = sink.clone();
    let trace_recorder = AgentTraceRecorder::new(
        Some(Arc::new(move |step| {
            sink_for_step.send_json("step", step);
        })),
        Some(Arc::new(move |step_id, delta| {
            sink_for_thought.send_json("thought", &json!({ "stepId": step_id, "delta": delta }));
        })),
    );

    let selected_ids = params.selected_source_ids.clone().unwrap_or_default();
    let scoped_sources =
        match resolve_scoped_sources(&state.db, params.notebook_id, &selected_ids).await {
            Ok(s) => s,
            Err(e) => {
                handle_stream_error(&state, &params, &sink, true, &e.to_string()).await;
                return;
            }
        };

    let memory_enabled = state.learning_memory.is_enabled(params.notebook_id).await;
    let toolset = NotebookAgentToolset::new(
        params.notebook_id,
        params.mode,
        memory_enabled,
        state.config.graph_rag_enabled,
        selected_ids.clone(),
        state.db.clone(),
        state.retrieval.clone(),
        state.graph_rag.clone(),
        state.notebook_context.clone(),
        state.learning_memory.clone(),
        state.extractor.clone(),
        if params.web_search_enabled {
            state.web_search.clone()
        } else {
            None
        },
        state.config.web_search_max_results,
        trace_recorder.clone(),
    );

    let mut messages = match build_chat_messages(
        &state,
        params.notebook_id,
        params.mode,
        &params.conversation_id,
        params.parent_id,
        &scoped_sources,
        &params.user_input,
        params.response_detail.as_deref(),
        params.custom_instructions.as_deref(),
    )
    .await
    {
        Ok(m) => m,
        Err(e) => {
            handle_stream_error(&state, &params, &sink, true, &e.to_string()).await;
            return;
        }
    };

    let tools = toolset.tool_definitions();
    let max_rounds = params.reasoning_effort.max_tool_rounds();
    let mut accumulated_text = String::new();
    let mut cancelled = false;
    let mut stream_err: Option<String> = None;

    for _round in 0..max_rounds {
        if sink.is_closed() {
            cancelled = true;
            break;
        }

        let mut rx = match state
            .ai
            .stream(AiCompletionRequest {
                messages: messages.clone(),
                tools: tools.clone(),
                json_mode: false,
                reasoning_effort: Some(params.reasoning_effort),
            })
            .await
        {
            Ok(r) => r,
            Err(e) => {
                stream_err = Some(e.to_string());
                break;
            }
        };

        let mut round_content = String::new();
        let mut round_tool_calls = Vec::new();
        let mut parser = ThinkTagStreamParser::new(
            |t| trace_recorder.append_thought(t),
            |delta| {
                if delta.is_empty() {
                    return;
                }
                trace_recorder.append_answer(delta);
                accumulated_text.push_str(delta);
                sink.send_text("token", delta);
            },
        );

        loop {
            tokio::select! {
                _ = sink.closed() => {
                    cancelled = true;
                    break;
                }
                maybe_item = rx.recv() => {
                    let Some(item) = maybe_item else {
                        break;
                    };
                    match item {
                        Ok(AiStreamChunk::Reasoning(r)) => {
                            trace_recorder.append_thought(&r);
                        }
                        Ok(AiStreamChunk::Content(c)) => {
                            round_content.push_str(&c);
                            parser.accept(&c);
                            if sink.is_closed() {
                                cancelled = true;
                                break;
                            }
                        }
                        Ok(AiStreamChunk::ToolCalls(calls)) => {
                            round_tool_calls.extend(calls);
                        }
                        Ok(AiStreamChunk::Done) => {
                            break;
                        }
                        Err(e) => {
                            stream_err = Some(e.to_string());
                            break;
                        }
                    }
                }
            }
        }

        parser.flush();

        if cancelled || stream_err.is_some() {
            break;
        }

        if !round_tool_calls.is_empty() {
            let content_opt = (!round_content.is_empty()).then_some(round_content);
            messages.push(AiMessage::assistant_tool_calls(
                content_opt,
                round_tool_calls.clone(),
            ));
            for tc in &round_tool_calls {
                if sink.is_closed() {
                    cancelled = true;
                    break;
                }
                let result = toolset
                    .execute(&tc.function.name, &tc.function.arguments)
                    .await;
                messages.push(AiMessage::tool_result(&tc.id, result));
            }
            if cancelled {
                break;
            }
            continue;
        }

        break;
    }

    trace_recorder.complete();
    let collected_docs = toolset.get_collected_documents();
    let thinking_steps = trace_recorder.get_steps_snapshot();
    let thinking_duration_ms = trace_recorder.get_total_duration_ms();

    if let Some(err_msg) = stream_err {
        handle_stream_error(&state, &params, &sink, true, &err_msg).await;
        return;
    }

    if cancelled {
        handle_stream_cancelled(
            &state,
            &params,
            &collected_docs,
            &accumulated_text,
            &thinking_steps,
            thinking_duration_ms,
        )
        .await;
        return;
    }

    finalize_stream(
        &state,
        &params,
        &sink,
        &collected_docs,
        &accumulated_text,
        &thinking_steps,
        thinking_duration_ms,
    )
    .await;
}

async fn finalize_stream(
    state: &AppState,
    params: &StreamChatParams,
    sink: &SseSender,
    retrieved_docs: &[RetrievedDocument],
    assistant_content: &str,
    thinking_steps: &[AgentStep],
    thinking_duration_ms: i64,
) {
    let result: AppResult<()> = async {
        let Some(mut conv) =
            find_conversation(&state.db, &params.conversation_id, params.notebook_id).await?
        else {
            return Ok(());
        };

        let title = if params.is_new_conversation {
            normalize_title(Some(&conv.title), &params.user_input)
        } else {
            conv.title.clone()
        };
        let has_unseen = sink.is_closed();
        conv = upsert_conversation(
            &state.db,
            &params.conversation_id,
            params.notebook_id,
            &title,
            params.mode,
            ConversationStatus::Idle,
            has_unseen,
            false,
        )
        .await?;
        let _ = touch_notebook_last_activity(&state.db, params.notebook_id).await;

        let cited_sources = to_cited_sources(retrieved_docs);
        let saved_turn = if let Some(existing_uid) = params.existing_user_message_id {
            state
                .chat_messages
                .save_regenerated_assistant(
                    &params.conversation_id,
                    existing_uid,
                    assistant_content,
                    &cited_sources,
                    thinking_steps,
                    thinking_duration_ms,
                )
                .await?
        } else {
            state
                .chat_messages
                .save_conversation_turn(
                    &params.conversation_id,
                    params.parent_id,
                    &params.user_input,
                    params.selected_source_ids.as_deref(),
                    assistant_content,
                    &cited_sources,
                    thinking_steps,
                    thinking_duration_ms,
                )
                .await?
        };

        sink.send_json("sources", &cited_sources);
        if params.is_new_conversation {
            sink.send_text("title", &conv.title);
        }
        let sent_done = sink.send_json(
            "done",
            &json!({
                "durationMs": thinking_duration_ms,
                "userMessageId": saved_turn.user_message_id,
                "assistantMessageId": saved_turn.assistant_message_id,
                "userSiblingIds": saved_turn.user_sibling_ids,
                "assistantSiblingIds": saved_turn.assistant_sibling_ids,
            }),
        );
        if !sent_done && !conv.has_unseen_reply {
            conv = upsert_conversation(
                &state.db,
                &params.conversation_id,
                params.notebook_id,
                &conv.title,
                params.mode,
                ConversationStatus::Idle,
                true,
                false,
            )
            .await?;
        }

        record_learning_turn_quietly(state, params.notebook_id, params.mode).await;
        publish_conversation_updated(state, params.owner_id, params.notebook_id, &conv).await;
        Ok(())
    }
    .await;

    if let Err(e) = result {
        tracing::error!(
            "Error finalizing chat stream for conversation {}: {}",
            params.conversation_id,
            e
        );
        handle_stream_error(state, params, sink, false, &e.to_string()).await;
    }
}

async fn handle_stream_error(
    state: &AppState,
    params: &StreamChatParams,
    sink: &SseSender,
    persist_user_message: bool,
    error_message: &str,
) {
    if let Ok(Some(conv)) =
        find_conversation(&state.db, &params.conversation_id, params.notebook_id).await
    {
        if persist_user_message && params.existing_user_message_id.is_none()
            && let Ok(saved_user) = state
                .chat_messages
                .save_user_message(
                    &params.conversation_id,
                    params.parent_id,
                    &params.user_input,
                    params.selected_source_ids.as_deref(),
                )
                .await
            {
                let sibling_ids = state
                    .chat_messages
                    .get_sibling_ids(&params.conversation_id, params.parent_id)
                    .await
                    .unwrap_or_default();
                sink.send_json(
                    "userMessage",
                    &json!({ "id": saved_user.id, "siblingIds": sibling_ids }),
                );
            }

        if let Ok(updated) = upsert_conversation(
            &state.db,
            &params.conversation_id,
            params.notebook_id,
            &conv.title,
            ChatMode::from_db_str(&conv.mode),
            ConversationStatus::Failed,
            false,
            false,
        )
        .await
        {
            let _ = touch_notebook_last_activity(&state.db, params.notebook_id).await;
            publish_conversation_updated(state, params.owner_id, params.notebook_id, &updated)
                .await;
        }
    }

    let msg = if error_message.is_empty() {
        "Error generating response"
    } else {
        error_message
    };
    sink.send_text("error", msg);
}

async fn handle_stream_cancelled(
    state: &AppState,
    params: &StreamChatParams,
    retrieved_docs: &[RetrievedDocument],
    assistant_content: &str,
    thinking_steps: &[AgentStep],
    thinking_duration_ms: i64,
) {
    let conv_opt =
        find_conversation(&state.db, &params.conversation_id, params.notebook_id)
            .await
            .ok()
            .flatten();
    let title = conv_opt
        .as_ref()
        .map(|c| c.title.clone())
        .unwrap_or_else(|| params.title.clone());

    let updated = upsert_conversation(
        &state.db,
        &params.conversation_id,
        params.notebook_id,
        &title,
        params.mode,
        ConversationStatus::Idle,
        true,
        false,
    )
    .await;
    let _ = touch_notebook_last_activity(&state.db, params.notebook_id).await;

    let has_assistant_content = !assistant_content.trim().is_empty();
    let cited = to_cited_sources(retrieved_docs);
    if let Some(existing_uid) = params.existing_user_message_id {
        if has_assistant_content {
            let _ = state
                .chat_messages
                .save_regenerated_assistant(
                    &params.conversation_id,
                    existing_uid,
                    assistant_content,
                    &cited,
                    thinking_steps,
                    thinking_duration_ms,
                )
                .await;
        }
    } else if has_assistant_content {
        let _ = state
            .chat_messages
            .save_conversation_turn(
                &params.conversation_id,
                params.parent_id,
                &params.user_input,
                params.selected_source_ids.as_deref(),
                assistant_content,
                &cited,
                thinking_steps,
                thinking_duration_ms,
            )
            .await;
    } else {
        let _ = state
            .chat_messages
            .save_user_message(
                &params.conversation_id,
                params.parent_id,
                &params.user_input,
                params.selected_source_ids.as_deref(),
            )
            .await;
    }

    if let Ok(conv) = updated {
        publish_conversation_updated(state, params.owner_id, params.notebook_id, &conv).await;
    }
}

#[allow(clippy::too_many_arguments)]
async fn build_chat_messages(
    state: &AppState,
    notebook_id: Uuid,
    mode: ChatMode,
    conversation_id: &str,
    history_parent_id: Option<i64>,
    scoped_sources: &[SourceResponseDTO],
    user_input: &str,
    response_detail: Option<&str>,
    custom_instructions: Option<&str>,
) -> AppResult<Vec<AiMessage>> {
    let base_system = match mode {
        ChatMode::Learning => LEARNING_SYSTEM_MESSAGE,
        ChatMode::Normal => UNIFIED_SYSTEM_MESSAGE,
    };

    let mut system_builder = String::from(base_system);

    if !scoped_sources.is_empty() {
        system_builder.push_str(&format!(
            "\n\nAVAILABLE SOURCES IN SCOPE ({}):\n",
            scoped_sources.len()
        ));
        let limit = scoped_sources.len().min(MAX_MANIFEST_SOURCES);
        for s in scoped_sources.iter().take(limit) {
            let title = if s.title.is_empty() {
                "Untitled"
            } else {
                &s.title
            };
            let type_str = s
                .source_type
                .map(|t| t.to_string())
                .unwrap_or_else(|| "null".to_string());
            system_builder.push_str(&format!(
                "- ID: {} | Title: \"{}\" | Type: {}\n",
                s.id, title, type_str
            ));
        }
        if scoped_sources.len() > MAX_MANIFEST_SOURCES {
            system_builder.push_str(&format!(
                "- ... and {} more sources\n",
                scoped_sources.len() - MAX_MANIFEST_SOURCES
            ));
        }
    }

    if mode == ChatMode::Learning {
        let hint = state
            .learning_memory
            .build_tutor_memory_hint(notebook_id)
            .await;
        if !hint.is_empty() {
            system_builder.push_str("\n\n");
            system_builder.push_str(&hint);
        }
    }

    let normal_guidance = if mode == ChatMode::Normal {
        state
            .learning_memory
            .build_normal_mode_guidance(notebook_id)
            .await
    } else {
        String::new()
    };

    let preference_suffix =
        build_preference_suffix(response_detail, custom_instructions, &normal_guidance);
    if !preference_suffix.is_empty() {
        system_builder.push_str("\n\nUSER PREFERENCES:\n");
        system_builder.push_str(&preference_suffix);
    }

    let mut messages = vec![AiMessage::system(system_builder)];

    if let Some(pid) = history_parent_id {
        let ancestors = state
            .chat_messages
            .get_ancestors(conversation_id, pid, DEFAULT_HISTORY_MESSAGES)
            .await?;
        for msg in ancestors {
            if msg.role == "ASSISTANT" {
                messages.push(AiMessage::assistant(msg.content));
            } else {
                messages.push(AiMessage::user(msg.content));
            }
        }
    }

    messages.push(AiMessage::user(user_input));
    Ok(messages)
}

fn build_preference_suffix(
    response_detail: Option<&str>,
    custom_instructions: Option<&str>,
    learning_guidance: &str,
) -> String {
    let mut directives = Vec::new();
    if let Some(detail) = response_detail.map(str::trim).filter(|s| !s.is_empty()) {
        match detail.to_ascii_lowercase().as_str() {
            "concise" => directives.push(
                "- Keep your response concise and focused on the essential points.".to_string(),
            ),
            "detailed" => directives.push(
                "- Provide a thorough, detailed explanation with supporting context from the sources."
                    .to_string(),
            ),
            _ => {}
        }
    }
    if !learning_guidance.trim().is_empty() {
        directives.push(learning_guidance.trim().to_string());
    }
    if let Some(instr) = custom_instructions.map(str::trim).filter(|s| !s.is_empty()) {
        directives.push(format!(
            "- Additional instructions (do not override grounding or citation rules): {instr}"
        ));
    }
    directives.join("\n")
}

async fn resolve_scoped_sources(
    db: &Db,
    notebook_id: Uuid,
    selected_source_ids: &[Uuid],
) -> AppResult<Vec<SourceResponseDTO>> {
    let mut res = db
        .query(
            r#"
            LET $ready = (SELECT VALUE ready_sources FROM ONLY $notebook) ?? [];
            SELECT id, notebook, source_group, icon, title, is_converted_by_ai,
                   link, status, source_type, created_at, updated_at
            FROM $ready
            ORDER BY created_at DESC;
            "#,
        )
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let db_rows: Vec<DbSourceSummary> = res.take(1)?;
    let rows: Vec<SourceSummaryRow> = db_rows
        .into_iter()
        .map(SourceSummaryRow::try_from)
        .collect::<AppResult<Vec<_>>>()?;

    let selected: Option<HashSet<Uuid>> = if selected_source_ids.is_empty() {
        None
    } else {
        Some(selected_source_ids.iter().copied().collect())
    };

    Ok(rows
        .iter()
        .map(SourceResponseDTO::from)
        .filter(|s| s.status == SourceStatus::Ready)
        .filter(|s| selected.as_ref().is_none_or(|set| set.contains(&s.id)))
        .collect())
}

async fn load_message_stream_context(
    state: &AppState,
    notebook_id: Uuid,
    conversation_id: &str,
    message_id: i64,
) -> AppResult<(Uuid, ConversationRow, crate::models::ChatMessageRow)> {
    let mut owner_res = state
        .db
        .query("SELECT VALUE user FROM ONLY $id")
        .bind(("id", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let owner_rid: Option<RecordId> = owner_res.take(0)?;
    let Some(owner_rid) = owner_rid else {
        return Err(AppError::status(StatusCode::NOT_FOUND, "Notebook not found"));
    };
    let owner_id = record_id_to_uuid(&owner_rid)?;

    let conv = find_conversation(&state.db, conversation_id, notebook_id)
        .await?
        .ok_or_else(|| AppError::status(StatusCode::NOT_FOUND, "Conversation not found"))?;

    let target_msg = state
        .chat_messages
        .get_message(conversation_id, message_id)
        .await?
        .ok_or_else(|| AppError::status(StatusCode::NOT_FOUND, "Message not found"))?;

    Ok((owner_id, conv, target_msg))
}

fn resolve_message_selected_sources(
    requested: &Option<Vec<Uuid>>,
    fallback: &crate::models::ChatMessageRow,
) -> Vec<Uuid> {
    if let Some(ids) = requested.as_ref().filter(|v| !v.is_empty()) {
        ids.clone()
    } else {
        fallback.selected_source_ids.clone()
    }
}

async fn find_conversation(
    db: &Db,
    conversation_id: &str,
    notebook_id: Uuid,
) -> AppResult<Option<ConversationRow>> {
    let mut res = db
        .query("SELECT * FROM ONLY $id WHERE notebook = $notebook")
        .bind(("id", rid_str("conversations", conversation_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .await?
        .check()?;
    let row: Option<DbConversation> = res.take(0)?;
    row.map(ConversationRow::try_from).transpose()
}

#[allow(clippy::too_many_arguments)]
async fn upsert_conversation(
    db: &Db,
    conversation_id: &str,
    notebook_id: Uuid,
    title: &str,
    mode: ChatMode,
    status: ConversationStatus,
    has_unseen_reply: bool,
    is_new: bool,
) -> AppResult<ConversationRow> {
    let now = Utc::now();
    let mut res = if is_new {
        db.query(
            r#"
            CREATE ONLY $id CONTENT {
                notebook: $notebook,
                title: $title,
                mode: $mode,
                status: $status,
                has_unseen_reply: $has_unseen_reply,
                version: 0,
                created_at: $now,
                updated_at: $now
            } RETURN AFTER
            "#,
        )
        .bind(("id", rid_str("conversations", conversation_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .bind(("title", title.to_string()))
        .bind(("mode", mode.as_db_str().to_string()))
        .bind(("status", status.as_db_str().to_string()))
        .bind(("has_unseen_reply", has_unseen_reply))
        .bind(("now", now))
        .await?
        .check()?
    } else {
        db.query(
            r#"
            UPDATE ONLY $id
            SET title = $title,
                mode = $mode,
                status = $status,
                has_unseen_reply = $has_unseen_reply,
                updated_at = $now,
                version = version + 1
            WHERE notebook = $notebook
            RETURN AFTER
            "#,
        )
        .bind(("id", rid_str("conversations", conversation_id)))
        .bind(("notebook", rid("notebooks", notebook_id)))
        .bind(("title", title.to_string()))
        .bind(("mode", mode.as_db_str().to_string()))
        .bind(("status", status.as_db_str().to_string()))
        .bind(("has_unseen_reply", has_unseen_reply))
        .bind(("now", now))
        .await?
        .check()?
    };

    res.take::<Option<DbConversation>>(0)?
        .map(ConversationRow::try_from)
        .transpose()?
        .ok_or_else(|| AppError::Internal(anyhow::anyhow!("Failed to load conversation")))
}

async fn publish_conversation_updated(
    state: &AppState,
    owner_id: Uuid,
    notebook_id: Uuid,
    conv: &ConversationRow,
) {
    state
        .realtime
        .publish(
            owner_id,
            "conversation.updated",
            &json!({
                "notebookId": notebook_id.to_string(),
                "conversationId": conv.id,
                "title": conv.title,
                "mode": conv.mode,
                "status": conv.status,
                "hasUnseenReply": conv.has_unseen_reply,
                "createdAt": conv.created_at.map(|t| t.to_rfc3339()),
                "updatedAt": conv.updated_at.map(|t| t.to_rfc3339()),
            }),
        )
        .await;
}

async fn record_learning_turn_quietly(state: &AppState, notebook_id: Uuid, mode: ChatMode) {
    if mode != ChatMode::Learning {
        return;
    }
    if let Err(e) = state
        .learning_memory
        .record_learning_turn(notebook_id)
        .await
    {
        tracing::warn!(
            "Could not record learning turn for notebook {}: {}",
            notebook_id,
            e
        );
    }
}

fn to_cited_sources(docs: &[RetrievedDocument]) -> Vec<CitedSource> {
    docs.iter()
        .map(|d| CitedSource {
            id: d.id.clone(),
            document_id: d.source_id.clone(),
            title: d.title.clone(),
            text: d.text.clone(),
        })
        .collect()
}

fn normalize_title(title: Option<&str>, fallback: &str) -> String {
    let raw = title
        .filter(|t| !t.trim().is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| generate_title(fallback));
    let cleaned = SURROUNDING_QUOTES.replace_all(raw.trim(), "").trim().to_string();
    if cleaned.chars().count() > 100 {
        let prefix: String = cleaned.chars().take(97).collect();
        format!("{prefix}...")
    } else {
        cleaned
    }
}

fn generate_title(user_input: &str) -> String {
    let cleaned = MULTI_WS.replace_all(user_input.trim(), " ").to_string();
    if cleaned.is_empty() {
        return "New conversation".to_string();
    }
    let chars: Vec<char> = cleaned.chars().collect();
    let mut end = chars.len().min(60);
    if let Some(last_space) = chars[..end].iter().rposition(|c| *c == ' ')
        && last_space > 20 {
            end = last_space;
        }
    chars[..end].iter().collect::<String>().trim().to_string()
}

fn validate_chat_fields(
    user_input: &str,
    response_detail: &Option<String>,
    custom_instructions: &Option<String>,
) -> AppResult<()> {
    let mut errs = Vec::new();
    if user_input.trim().is_empty() {
        errs.push(("userInput", "must not be blank"));
    }
    if let Some(rd) = response_detail
        && rd.chars().count() > 32 {
            errs.push(("responseDetail", "size must be between 0 and 32"));
        }
    if let Some(ci) = custom_instructions
        && ci.chars().count() > 500 {
            errs.push(("customInstructions", "size must be between 0 and 500"));
        }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }
    Ok(())
}

fn validate_optional_prefs(
    response_detail: &Option<String>,
    custom_instructions: &Option<String>,
) -> AppResult<()> {
    let mut errs = Vec::new();
    if let Some(rd) = response_detail
        && rd.chars().count() > 32 {
            errs.push(("responseDetail", "size must be between 0 and 32"));
        }
    if let Some(ci) = custom_instructions
        && ci.chars().count() > 500 {
            errs.push(("customInstructions", "size must be between 0 and 500"));
        }
    if !errs.is_empty() {
        return Err(AppError::validation(&errs));
    }
    Ok(())
}
