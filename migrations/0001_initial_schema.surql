BEGIN TRANSACTION;

-- ======================== Migration Tracking ========================

DEFINE TABLE IF NOT EXISTS _migrations SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS description ON TABLE _migrations TYPE string;
DEFINE FIELD IF NOT EXISTS applied_at ON TABLE _migrations TYPE datetime DEFAULT time::now();

-- ======================== Full-Text Search Analyzer ========================

DEFINE ANALYZER IF NOT EXISTS escruta_text
    TOKENIZERS blank, class, punct
    FILTERS lowercase, ascii;

-- ======================== Users ========================

DEFINE TABLE IF NOT EXISTS users SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS email ON TABLE users TYPE string VALUE string::lowercase($value);
DEFINE FIELD IF NOT EXISTS name ON TABLE users TYPE string;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE users TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE users TYPE option<datetime>;

-- ======================== Folders ========================

DEFINE TABLE IF NOT EXISTS folders SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS user ON TABLE folders TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE folders TYPE string;
DEFINE FIELD IF NOT EXISTS color ON TABLE folders TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE folders TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE folders TYPE option<datetime>;

-- ======================== Notebooks ========================

DEFINE TABLE IF NOT EXISTS notebooks SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS user ON TABLE notebooks TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS folder ON TABLE notebooks TYPE option<record<folders>> REFERENCE ON DELETE UNSET;
DEFINE FIELD IF NOT EXISTS icon ON TABLE notebooks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS title ON TABLE notebooks TYPE string;
DEFINE FIELD IF NOT EXISTS summary ON TABLE notebooks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS summary_topics ON TABLE notebooks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS version ON TABLE notebooks TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS last_activity_at ON TABLE notebooks TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE notebooks TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE notebooks TYPE option<datetime>;

-- ======================== Notebook Learning Memories ========================

DEFINE TABLE IF NOT EXISTS notebook_learning_memories SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE notebook_learning_memories TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS enabled ON TABLE notebook_learning_memories TYPE bool DEFAULT true;
DEFINE FIELD IF NOT EXISTS proficiency_level ON TABLE notebook_learning_memories TYPE string DEFAULT 'AUTO'
    ASSERT $value IN ['AUTO', 'BEGINNER', 'INTERMEDIATE', 'ADVANCED'];
DEFINE FIELD IF NOT EXISTS learning_goal ON TABLE notebook_learning_memories TYPE option<string>;
DEFINE FIELD IF NOT EXISTS mastered_concepts ON TABLE notebook_learning_memories TYPE option<string>;
DEFINE FIELD IF NOT EXISTS struggling_concepts ON TABLE notebook_learning_memories TYPE option<string>;
DEFINE FIELD IF NOT EXISTS study_notes ON TABLE notebook_learning_memories TYPE option<string>;
DEFINE FIELD IF NOT EXISTS flashcards_reviewed ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS flashcards_known ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS quiz_questions_answered ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS quiz_questions_correct ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS learning_turns_count ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS version ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE notebook_learning_memories TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE notebook_learning_memories TYPE option<datetime>;

-- ======================== Generation Jobs ========================

DEFINE TABLE IF NOT EXISTS generation_jobs SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE generation_jobs TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS user ON TABLE generation_jobs TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS job_type ON TABLE generation_jobs TYPE string
    ASSERT $value IN ['MIND_MAP', 'STUDY_GUIDE', 'FLASHCARDS', 'QUESTIONNAIRE'];
DEFINE FIELD IF NOT EXISTS title ON TABLE generation_jobs TYPE string DEFAULT 'Untitled';
DEFINE FIELD IF NOT EXISTS has_custom_title ON TABLE generation_jobs TYPE bool DEFAULT false;
DEFINE FIELD IF NOT EXISTS status ON TABLE generation_jobs TYPE string
    ASSERT $value IN ['PENDING', 'PROCESSING', 'COMPLETED', 'FAILED'];
DEFINE FIELD IF NOT EXISTS options ON TABLE generation_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS result ON TABLE generation_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS error_message ON TABLE generation_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS version ON TABLE generation_jobs TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE generation_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE generation_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS completed_at ON TABLE generation_jobs TYPE option<datetime>;

-- ======================== Source Groups ========================

DEFINE TABLE IF NOT EXISTS source_groups SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE source_groups TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE source_groups TYPE string;
DEFINE FIELD IF NOT EXISTS color ON TABLE source_groups TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE source_groups TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE source_groups TYPE option<datetime>;

-- ======================== Sources ========================

DEFINE TABLE IF NOT EXISTS sources SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE sources TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS source_group ON TABLE sources TYPE option<record<source_groups>> REFERENCE ON DELETE UNSET;
DEFINE FIELD IF NOT EXISTS icon ON TABLE sources TYPE option<string>;
DEFINE FIELD IF NOT EXISTS title ON TABLE sources TYPE string;
DEFINE FIELD IF NOT EXISTS content ON TABLE sources TYPE string DEFAULT '';
DEFINE FIELD IF NOT EXISTS is_converted_by_ai ON TABLE sources TYPE bool DEFAULT false;
DEFINE FIELD IF NOT EXISTS summary ON TABLE sources TYPE option<string>;
DEFINE FIELD IF NOT EXISTS status ON TABLE sources TYPE string DEFAULT 'PENDING'
    ASSERT $value IN ['PENDING', 'READY', 'FAILED'];
DEFINE FIELD IF NOT EXISTS source_type ON TABLE sources TYPE option<string>
    ASSERT $value == NONE OR $value IN ['WEBSITE', 'FILE', 'TEXT'];
DEFINE FIELD IF NOT EXISTS link ON TABLE sources TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE sources TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE sources TYPE option<datetime>;

-- ======================== Source Chunks ========================

DEFINE TABLE IF NOT EXISTS source_chunks SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS source ON TABLE source_chunks TYPE record<sources> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE source_chunks TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS chunk_index ON TABLE source_chunks TYPE int;
DEFINE FIELD IF NOT EXISTS title ON TABLE source_chunks TYPE string;
DEFINE FIELD IF NOT EXISTS link ON TABLE source_chunks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS content ON TABLE source_chunks TYPE string;

-- ======================== Source Jobs ========================

DEFINE TABLE IF NOT EXISTS source_jobs SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS source ON TABLE source_jobs TYPE option<record<sources>> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE source_jobs TYPE option<record<notebooks>> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS job_type ON TABLE source_jobs TYPE string
    ASSERT $value IN ['EXTRACT', 'SOURCE_SUMMARY', 'NOTEBOOK_SUMMARY'];
DEFINE FIELD IF NOT EXISTS status ON TABLE source_jobs TYPE string
    ASSERT $value IN ['PENDING', 'PROCESSING', 'COMPLETED', 'FAILED'];
DEFINE FIELD IF NOT EXISTS result ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS error_message ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS file_path ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS file_name ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS version ON TABLE source_jobs TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE source_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE source_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS completed_at ON TABLE source_jobs TYPE option<datetime>;

-- ======================== Note Groups ========================

DEFINE TABLE IF NOT EXISTS note_groups SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE note_groups TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE note_groups TYPE string;
DEFINE FIELD IF NOT EXISTS color ON TABLE note_groups TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE note_groups TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE note_groups TYPE option<datetime>;

-- ======================== Notes ========================

DEFINE TABLE IF NOT EXISTS notes SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE notes TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS note_group ON TABLE notes TYPE option<record<note_groups>> REFERENCE ON DELETE UNSET;
DEFINE FIELD IF NOT EXISTS title ON TABLE notes TYPE string;
DEFINE FIELD IF NOT EXISTS content ON TABLE notes TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE notes TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE notes TYPE option<datetime>;

-- ======================== Conversations ========================

DEFINE TABLE IF NOT EXISTS conversations SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE conversations TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE conversations TYPE string;
DEFINE FIELD IF NOT EXISTS mode ON TABLE conversations TYPE string DEFAULT 'NORMAL'
    ASSERT $value IN ['NORMAL', 'LEARNING'];
DEFINE FIELD IF NOT EXISTS status ON TABLE conversations TYPE string DEFAULT 'IDLE'
    ASSERT $value IN ['IDLE', 'GENERATING', 'FAILED'];
DEFINE FIELD IF NOT EXISTS has_unseen_reply ON TABLE conversations TYPE bool DEFAULT false;
DEFINE FIELD IF NOT EXISTS version ON TABLE conversations TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE conversations TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE conversations TYPE option<datetime>;

-- ======================== Messages ========================

DEFINE SEQUENCE IF NOT EXISTS messages_seq BATCH 100 START 1;

DEFINE TABLE IF NOT EXISTS messages SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS conversation ON TABLE messages TYPE record<conversations> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS parent_id ON TABLE messages TYPE option<int>;
DEFINE FIELD IF NOT EXISTS is_active ON TABLE messages TYPE bool DEFAULT true;
DEFINE FIELD IF NOT EXISTS role ON TABLE messages TYPE string
    ASSERT $value IN ['USER', 'ASSISTANT'];
DEFINE FIELD IF NOT EXISTS content ON TABLE messages TYPE string;
DEFINE FIELD IF NOT EXISTS selected_source_ids ON TABLE messages TYPE option<string>;
DEFINE FIELD IF NOT EXISTS cited_sources ON TABLE messages TYPE option<string>;
DEFINE FIELD IF NOT EXISTS thinking_steps ON TABLE messages TYPE option<string>;
DEFINE FIELD IF NOT EXISTS thinking_duration_ms ON TABLE messages TYPE option<int>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE messages TYPE datetime;

-- ======================== Access Tokens & Sessions ========================

DEFINE TABLE IF NOT EXISTS access_tokens SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS user ON TABLE access_tokens TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS session_id ON TABLE access_tokens TYPE string;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE access_tokens TYPE datetime;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE access_tokens TYPE datetime;
DEFINE FIELD IF NOT EXISTS user_agent ON TABLE access_tokens TYPE option<string>;
DEFINE FIELD IF NOT EXISTS ip_address ON TABLE access_tokens TYPE option<string>;

-- ======================== Email Auth Codes (OTP) ========================

DEFINE TABLE IF NOT EXISTS email_auth_codes SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS email ON TABLE email_auth_codes TYPE string;
DEFINE FIELD IF NOT EXISTS code_hash ON TABLE email_auth_codes TYPE string;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE email_auth_codes TYPE datetime;
DEFINE FIELD IF NOT EXISTS attempts ON TABLE email_auth_codes TYPE int DEFAULT 0;

-- ======================== Email Registration Verifications ========================

DEFINE TABLE IF NOT EXISTS email_verifications SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS email ON TABLE email_verifications TYPE string;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE email_verifications TYPE datetime;

-- ======================== Rate Limits ========================

DEFINE TABLE IF NOT EXISTS rate_limits SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS count ON TABLE rate_limits TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE rate_limits TYPE datetime;

-- ======================== Real-Time SSE Events (LIVE SELECT) ========================

DEFINE TABLE IF NOT EXISTS sse_events SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS user_id ON TABLE sse_events TYPE string;
DEFINE FIELD IF NOT EXISTS event_name ON TABLE sse_events TYPE string;
DEFINE FIELD IF NOT EXISTS payload ON TABLE sse_events TYPE string;
DEFINE FIELD IF NOT EXISTS origin_node ON TABLE sse_events TYPE string;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE sse_events TYPE datetime;

COMMIT TRANSACTION;

-- ======================== Indexes (defined outside transaction per SurrealDB 4) ========================

DEFINE INDEX IF NOT EXISTS idx_users_email ON TABLE users FIELDS email UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_folders_user_created ON TABLE folders FIELDS user, created_at;
DEFINE INDEX IF NOT EXISTS idx_notebooks_user_created ON TABLE notebooks FIELDS user, created_at;
DEFINE INDEX IF NOT EXISTS idx_notebooks_user_activity ON TABLE notebooks FIELDS user, last_activity_at;
DEFINE INDEX IF NOT EXISTS idx_notebooks_user_title ON TABLE notebooks FIELDS user, title;
DEFINE INDEX IF NOT EXISTS idx_learning_memories_notebook ON TABLE notebook_learning_memories FIELDS notebook UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_generation_jobs_notebook_user ON TABLE generation_jobs FIELDS notebook, user, created_at;
DEFINE INDEX IF NOT EXISTS idx_generation_jobs_lookup ON TABLE generation_jobs FIELDS notebook, user, job_type, status, created_at;
DEFINE INDEX IF NOT EXISTS idx_generation_jobs_notebook_user_title ON TABLE generation_jobs FIELDS notebook, user, title;
DEFINE INDEX IF NOT EXISTS idx_source_groups_notebook_created ON TABLE source_groups FIELDS notebook, created_at;
DEFINE INDEX IF NOT EXISTS idx_sources_notebook_group ON TABLE sources FIELDS notebook, source_group;
DEFINE INDEX IF NOT EXISTS idx_sources_notebook_created ON TABLE sources FIELDS notebook, created_at;
DEFINE INDEX IF NOT EXISTS idx_source_chunks_source ON TABLE source_chunks FIELDS source, chunk_index;
DEFINE INDEX IF NOT EXISTS idx_source_chunks_notebook ON TABLE source_chunks FIELDS notebook;
DEFINE INDEX IF NOT EXISTS idx_source_chunks_notebook_source ON TABLE source_chunks FIELDS notebook, source;
DEFINE INDEX IF NOT EXISTS ft_source_chunks_content ON TABLE source_chunks FIELDS content FULLTEXT ANALYZER escruta_text BM25;
DEFINE INDEX IF NOT EXISTS idx_source_jobs_source ON TABLE source_jobs FIELDS source, job_type, status;
DEFINE INDEX IF NOT EXISTS idx_source_jobs_notebook ON TABLE source_jobs FIELDS notebook, job_type, status;
DEFINE INDEX IF NOT EXISTS idx_source_jobs_status ON TABLE source_jobs FIELDS status;
DEFINE INDEX IF NOT EXISTS idx_note_groups_notebook_created ON TABLE note_groups FIELDS notebook, created_at;
DEFINE INDEX IF NOT EXISTS idx_notes_notebook_group ON TABLE notes FIELDS notebook, note_group;
DEFINE INDEX IF NOT EXISTS idx_conversations_notebook_updated ON TABLE conversations FIELDS notebook, updated_at;
DEFINE INDEX IF NOT EXISTS idx_conversations_notebook_title ON TABLE conversations FIELDS notebook, title;
DEFINE INDEX IF NOT EXISTS idx_messages_conversation ON TABLE messages FIELDS conversation;
DEFINE INDEX IF NOT EXISTS idx_messages_conversation_parent ON TABLE messages FIELDS conversation, parent_id;
DEFINE INDEX IF NOT EXISTS idx_access_tokens_user ON TABLE access_tokens FIELDS user;
DEFINE INDEX IF NOT EXISTS idx_access_tokens_session ON TABLE access_tokens FIELDS session_id UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_access_tokens_expires ON TABLE access_tokens FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_email_auth_codes_expires ON TABLE email_auth_codes FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_email_verifications_expires ON TABLE email_verifications FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_rate_limits_expires ON TABLE rate_limits FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_sse_events_created ON TABLE sse_events FIELDS created_at;
