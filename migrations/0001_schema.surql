BEGIN TRANSACTION;

-- ======================== Migration Tracking ========================

DEFINE TABLE IF NOT EXISTS _migrations TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS description ON TABLE _migrations TYPE string;
DEFINE FIELD IF NOT EXISTS applied_at ON TABLE _migrations TYPE datetime DEFAULT time::now();

-- ======================== SurrealDB 4 Named Types ========================

DEFINE TYPE IF NOT EXISTS chat_mode AS 'NORMAL' | 'LEARNING';
DEFINE TYPE IF NOT EXISTS conversation_status AS 'IDLE' | 'GENERATING' | 'FAILED';
DEFINE TYPE IF NOT EXISTS proficiency_level AS 'AUTO' | 'BEGINNER' | 'INTERMEDIATE' | 'ADVANCED';
DEFINE TYPE IF NOT EXISTS source_status AS 'PENDING' | 'READY' | 'FAILED';
DEFINE TYPE IF NOT EXISTS source_type AS 'WEBSITE' | 'FILE' | 'TEXT';
DEFINE TYPE IF NOT EXISTS generation_job_type AS 'MIND_MAP' | 'STUDY_GUIDE' | 'FLASHCARDS' | 'QUESTIONNAIRE';
DEFINE TYPE IF NOT EXISTS source_job_type AS 'EXTRACT' | 'EMBED_SOURCE' | 'SOURCE_SUMMARY' | 'NOTEBOOK_SUMMARY';
DEFINE TYPE IF NOT EXISTS job_status AS 'PENDING' | 'PROCESSING' | 'COMPLETED' | 'FAILED';
DEFINE TYPE IF NOT EXISTS message_role AS 'USER' | 'ASSISTANT';
DEFINE TYPE IF NOT EXISTS concept_mastery AS 'MASTERED' | 'STRUGGLING';
DEFINE TYPE IF NOT EXISTS signal_source AS 'FLASHCARD' | 'QUESTIONNAIRE';

DEFINE TYPE IF NOT EXISTS example_questions_cache AS {
    questions: array<string>,
    updated_at: datetime
};

DEFINE TYPE IF NOT EXISTS practice_stats AS {
    flashcards_reviewed: int,
    flashcards_known: int,
    quiz_questions_answered: int,
    quiz_questions_correct: int,
    learning_turns_count: int
};

DEFINE TYPE IF NOT EXISTS cited_source_item AS {
    id: string,
    document_id: string,
    title: string,
    text: string
};

DEFINE TYPE IF NOT EXISTS thinking_step_item AS {
    id: string,
    type: string,
    title: string,
    detail: option<string>,
    rationale: option<string>,
    result: option<string>,
    sources: option<array<string>>,
    status: string,
    duration_ms: option<int>
};

-- ======================== Full-Text Search Analyzer ========================

DEFINE ANALYZER IF NOT EXISTS escruta_text
    TOKENIZERS blank, class, punct
    FILTERS lowercase, ascii;

-- ======================== Users ========================

DEFINE TABLE IF NOT EXISTS users TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS email ON TABLE users TYPE string
    VALUE string::lowercase($value)
    ASSERT string::is_email($value);
DEFINE FIELD IF NOT EXISTS name ON TABLE users TYPE string;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE users TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE users TYPE option<datetime>;

-- ======================== Folders ========================

DEFINE TABLE IF NOT EXISTS folders TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS user ON TABLE folders TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE folders TYPE string;
DEFINE FIELD IF NOT EXISTS color ON TABLE folders TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE folders TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE folders TYPE option<datetime>;

-- ======================== Notebooks ========================

DEFINE TABLE IF NOT EXISTS notebooks TYPE NORMAL SCHEMAFULL INLINE EDGES 64 INLINE REFERENCES 64;
DEFINE FIELD IF NOT EXISTS user ON TABLE notebooks TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS folder ON TABLE notebooks TYPE option<record<folders>> REFERENCE ON DELETE UNSET;
DEFINE FIELD IF NOT EXISTS icon ON TABLE notebooks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS title ON TABLE notebooks TYPE string;
DEFINE FIELD IF NOT EXISTS summary ON TABLE notebooks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS summary_topics ON TABLE notebooks TYPE option<array<string>>;
DEFINE FIELD IF NOT EXISTS example_questions_cache ON TABLE notebooks TYPE option<example_questions_cache>;
DEFINE FIELD IF NOT EXISTS ready_sources ON TABLE notebooks TYPE array<record<sources>> DEFAULT [] READONLY;
DEFINE FIELD IF NOT EXISTS version ON TABLE notebooks TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS last_activity_at ON TABLE notebooks TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE notebooks TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE notebooks TYPE option<datetime>;

-- ======================== Learning Memory & Concept Graph ========================

DEFINE SEQUENCE IF NOT EXISTS concept_order_seq BATCH 100 START 1;

DEFINE TABLE IF NOT EXISTS notebook_learning_memories TYPE NORMAL SCHEMAFULL INLINE EDGES 64;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE notebook_learning_memories TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS enabled ON TABLE notebook_learning_memories TYPE bool DEFAULT true;
DEFINE FIELD IF NOT EXISTS proficiency_level ON TABLE notebook_learning_memories TYPE proficiency_level DEFAULT 'AUTO';
DEFINE FIELD IF NOT EXISTS learning_goal ON TABLE notebook_learning_memories TYPE option<string>;
DEFINE FIELD IF NOT EXISTS study_notes ON TABLE notebook_learning_memories TYPE option<string>;
DEFINE FIELD IF NOT EXISTS stats ON TABLE notebook_learning_memories TYPE practice_stats DEFAULT {
    flashcards_reviewed: 0,
    flashcards_known: 0,
    quiz_questions_answered: 0,
    quiz_questions_correct: 0,
    learning_turns_count: 0
};
DEFINE FIELD IF NOT EXISTS version ON TABLE notebook_learning_memories TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE notebook_learning_memories TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE notebook_learning_memories TYPE option<datetime>;

DEFINE TABLE IF NOT EXISTS concepts TYPE NORMAL SCHEMAFULL INLINE EDGES 32;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE concepts TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS name ON TABLE concepts TYPE string;
DEFINE FIELD IF NOT EXISTS normalized_name ON TABLE concepts TYPE string VALUE string::lowercase($value);
DEFINE FIELD IF NOT EXISTS created_at ON TABLE concepts TYPE datetime DEFAULT time::now();

DEFINE TABLE IF NOT EXISTS tracks_concept TYPE RELATION IN notebook_learning_memories OUT concepts ENFORCED SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS mastery ON TABLE tracks_concept TYPE concept_mastery INLINE;
DEFINE FIELD IF NOT EXISTS seq ON TABLE tracks_concept TYPE int DEFAULT sequence::nextval('concept_order_seq');
DEFINE FIELD IF NOT EXISTS last_source ON TABLE tracks_concept TYPE option<signal_source>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE tracks_concept TYPE datetime DEFAULT time::now();

-- ======================== Generation Jobs (Native Document Storage) ========================

DEFINE TABLE IF NOT EXISTS generation_jobs TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE generation_jobs TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS user ON TABLE generation_jobs TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS job_type ON TABLE generation_jobs TYPE generation_job_type;
DEFINE FIELD IF NOT EXISTS title ON TABLE generation_jobs TYPE string DEFAULT 'Untitled';
DEFINE FIELD IF NOT EXISTS has_custom_title ON TABLE generation_jobs TYPE bool DEFAULT false;
DEFINE FIELD IF NOT EXISTS status ON TABLE generation_jobs TYPE job_status DEFAULT 'PENDING';
DEFINE FIELD IF NOT EXISTS options ON TABLE generation_jobs TYPE option<object> FLEXIBLE;
DEFINE FIELD IF NOT EXISTS result ON TABLE generation_jobs TYPE option<object> FLEXIBLE;
DEFINE FIELD IF NOT EXISTS error_message ON TABLE generation_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS version ON TABLE generation_jobs TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE generation_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE generation_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS completed_at ON TABLE generation_jobs TYPE option<datetime>;

-- ======================== Source Groups, Sources & Chunks ========================

DEFINE TABLE IF NOT EXISTS source_groups TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE source_groups TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE source_groups TYPE string;
DEFINE FIELD IF NOT EXISTS color ON TABLE source_groups TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE source_groups TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE source_groups TYPE option<datetime>;

DEFINE TABLE IF NOT EXISTS sources TYPE NORMAL SCHEMAFULL INLINE EDGES 64;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE sources TYPE record<notebooks>
    REFERENCE ON DELETE CASCADE
    MATERIALIZE INTO notebooks.ready_sources WHERE status = 'READY';
DEFINE FIELD IF NOT EXISTS source_group ON TABLE sources TYPE option<record<source_groups>> REFERENCE ON DELETE UNSET;
DEFINE FIELD IF NOT EXISTS icon ON TABLE sources TYPE option<string>;
DEFINE FIELD IF NOT EXISTS title ON TABLE sources TYPE string;
DEFINE FIELD IF NOT EXISTS content ON TABLE sources TYPE string DEFAULT '';
DEFINE FIELD IF NOT EXISTS is_converted_by_ai ON TABLE sources TYPE bool DEFAULT false;
DEFINE FIELD IF NOT EXISTS summary ON TABLE sources TYPE option<string>;
DEFINE FIELD IF NOT EXISTS status ON TABLE sources TYPE source_status DEFAULT 'PENDING';
DEFINE FIELD IF NOT EXISTS source_type ON TABLE sources TYPE option<source_type>;
DEFINE FIELD IF NOT EXISTS link ON TABLE sources TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE sources TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE sources TYPE option<datetime>;

DEFINE TABLE IF NOT EXISTS source_chunks TYPE NORMAL SCHEMAFULL INLINE EDGES 32;
DEFINE FIELD IF NOT EXISTS source ON TABLE source_chunks TYPE record<sources> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE source_chunks TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS chunk_index ON TABLE source_chunks TYPE int;
DEFINE FIELD IF NOT EXISTS title ON TABLE source_chunks TYPE string;
DEFINE FIELD IF NOT EXISTS link ON TABLE source_chunks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS content ON TABLE source_chunks TYPE string;
DEFINE FIELD IF NOT EXISTS embedding ON TABLE source_chunks TYPE option<array<f32>>;
DEFINE FIELD IF NOT EXISTS embedding_model ON TABLE source_chunks TYPE option<string>;

DEFINE TABLE IF NOT EXISTS source_jobs TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS source ON TABLE source_jobs TYPE option<record<sources>> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE source_jobs TYPE option<record<notebooks>> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS job_type ON TABLE source_jobs TYPE source_job_type;
DEFINE FIELD IF NOT EXISTS status ON TABLE source_jobs TYPE job_status DEFAULT 'PENDING';
DEFINE FIELD IF NOT EXISTS result ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS error_message ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS storage_key ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS file_name ON TABLE source_jobs TYPE option<string>;
DEFINE FIELD IF NOT EXISTS version ON TABLE source_jobs TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE source_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE source_jobs TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS completed_at ON TABLE source_jobs TYPE option<datetime>;

-- ======================== Note Groups & Notes ========================

DEFINE TABLE IF NOT EXISTS note_groups TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE note_groups TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE note_groups TYPE string;
DEFINE FIELD IF NOT EXISTS color ON TABLE note_groups TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE note_groups TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE note_groups TYPE option<datetime>;

DEFINE TABLE IF NOT EXISTS notes TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE notes TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS note_group ON TABLE notes TYPE option<record<note_groups>> REFERENCE ON DELETE UNSET;
DEFINE FIELD IF NOT EXISTS title ON TABLE notes TYPE string;
DEFINE FIELD IF NOT EXISTS content ON TABLE notes TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE notes TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE notes TYPE option<datetime>;

-- ======================== Conversations, Composite-Key Messages & Graph Citations ========================

DEFINE TABLE IF NOT EXISTS conversations TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE conversations TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS title ON TABLE conversations TYPE string;
DEFINE FIELD IF NOT EXISTS mode ON TABLE conversations TYPE chat_mode DEFAULT 'NORMAL';
DEFINE FIELD IF NOT EXISTS status ON TABLE conversations TYPE conversation_status DEFAULT 'IDLE';
DEFINE FIELD IF NOT EXISTS has_unseen_reply ON TABLE conversations TYPE bool DEFAULT false;
DEFINE FIELD IF NOT EXISTS version ON TABLE conversations TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE conversations TYPE option<datetime>;
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE conversations TYPE option<datetime>;

DEFINE SEQUENCE IF NOT EXISTS messages_seq BATCH 100 START 1;

DEFINE TABLE IF NOT EXISTS messages TYPE NORMAL SCHEMAFULL INLINE EDGES 64;
DEFINE FIELD IF NOT EXISTS id ON TABLE messages TYPE [conversation: record<conversations>, seq: int];
DEFINE FIELD IF NOT EXISTS parent ON TABLE messages TYPE option<record<messages>> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS is_active ON TABLE messages TYPE bool DEFAULT true;
DEFINE FIELD IF NOT EXISTS role ON TABLE messages TYPE message_role;
DEFINE FIELD IF NOT EXISTS content ON TABLE messages TYPE string;
DEFINE FIELD IF NOT EXISTS cited_sources ON TABLE messages TYPE array<cited_source_item> DEFAULT [];
DEFINE FIELD IF NOT EXISTS thinking_steps ON TABLE messages TYPE array<thinking_step_item> DEFAULT [];
DEFINE FIELD IF NOT EXISTS thinking_duration_ms ON TABLE messages TYPE option<int>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE messages TYPE datetime;

-- Clean up key-ranged messages whenever a conversation is deleted (direct or cascaded)
DEFINE EVENT IF NOT EXISTS cascade_delete_messages ON TABLE conversations
    WHEN $event = 'DELETE' THEN {
        DELETE messages WHERE conversation = $before.id;
    };

-- Lightweight enforced edge connecting user messages to selected sources
DEFINE TABLE IF NOT EXISTS scoped_to TYPE RELATION IN messages OUT sources ENFORCED LIGHTWEIGHT;

-- Enforced citation edge connecting assistant messages to cited source chunks
DEFINE TABLE IF NOT EXISTS cited TYPE RELATION IN messages OUT source_chunks ENFORCED SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS source ON TABLE cited TYPE record<sources> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS rank ON TABLE cited TYPE int;

-- ======================== Access Tokens, Auth & Rate Limits ========================

DEFINE TABLE IF NOT EXISTS access_tokens TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS user ON TABLE access_tokens TYPE record<users> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS session_id ON TABLE access_tokens TYPE string;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE access_tokens TYPE datetime;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE access_tokens TYPE datetime;
DEFINE FIELD IF NOT EXISTS user_agent ON TABLE access_tokens TYPE option<string>;
DEFINE FIELD IF NOT EXISTS ip_address ON TABLE access_tokens TYPE option<string>;

DEFINE TABLE IF NOT EXISTS email_auth_codes TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS email ON TABLE email_auth_codes TYPE string;
DEFINE FIELD IF NOT EXISTS code_hash ON TABLE email_auth_codes TYPE string;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE email_auth_codes TYPE datetime;
DEFINE FIELD IF NOT EXISTS attempts ON TABLE email_auth_codes TYPE int DEFAULT 0;

DEFINE TABLE IF NOT EXISTS email_verifications TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS email ON TABLE email_verifications TYPE string;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE email_verifications TYPE datetime;

DEFINE TABLE IF NOT EXISTS rate_limits TYPE NORMAL SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS id ON TABLE rate_limits TYPE [bucket: string, key: string, window: int];
DEFINE FIELD IF NOT EXISTS count ON TABLE rate_limits TYPE int DEFAULT 0;
DEFINE FIELD IF NOT EXISTS expires_at ON TABLE rate_limits TYPE datetime;

COMMIT TRANSACTION;

-- ======================== Indexes (outside transaction per SurrealDB 4) ========================

DEFINE INDEX IF NOT EXISTS idx_users_email ON TABLE users FIELDS email UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_folders_user_created ON TABLE folders FIELDS user, created_at;
DEFINE INDEX IF NOT EXISTS idx_notebooks_user_created ON TABLE notebooks FIELDS user, created_at;
DEFINE INDEX IF NOT EXISTS idx_notebooks_user_activity ON TABLE notebooks FIELDS user, last_activity_at;
DEFINE INDEX IF NOT EXISTS idx_notebooks_user_title ON TABLE notebooks FIELDS user, title;
DEFINE INDEX IF NOT EXISTS idx_learning_memories_notebook ON TABLE notebook_learning_memories FIELDS notebook UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_concepts_notebook_norm ON TABLE concepts FIELDS notebook, normalized_name UNIQUE;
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
DEFINE INDEX IF NOT EXISTS idx_messages_parent ON TABLE messages FIELDS parent;
DEFINE INDEX IF NOT EXISTS idx_access_tokens_user ON TABLE access_tokens FIELDS user;
DEFINE INDEX IF NOT EXISTS idx_access_tokens_session ON TABLE access_tokens FIELDS session_id UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_access_tokens_expires ON TABLE access_tokens FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_email_auth_codes_expires ON TABLE email_auth_codes FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_email_verifications_expires ON TABLE email_verifications FIELDS expires_at;
DEFINE INDEX IF NOT EXISTS idx_rate_limits_expires ON TABLE rate_limits FIELDS expires_at;
