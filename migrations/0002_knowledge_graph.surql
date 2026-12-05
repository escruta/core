-- Remove indexes reading `source_jobs.job_type` before migrating the named type (SurrealDB 4 requirement).
REMOVE INDEX IF EXISTS idx_source_jobs_source ON TABLE source_jobs;
REMOVE INDEX IF EXISTS idx_source_jobs_notebook ON TABLE source_jobs;

BEGIN TRANSACTION;

-- Extend source_job_type to allow asynchronous GraphRAG entity/relation extraction jobs.
-- SurrealDB 4 forbids overwriting a named type while a field directly references it, so
-- temporarily widen the field, update the named type, and re-bind it atomically while
-- preserving any existing rows via `MIGRATE EXISTING ROWS`.
DEFINE FIELD OVERWRITE job_type ON TABLE source_jobs TYPE string
    MIGRATE EXISTING ROWS AS widen_job_type USING $value FALLBACK 'EXTRACT';
DEFINE TYPE OVERWRITE source_job_type AS 'EXTRACT' | 'EMBED_SOURCE' | 'INDEX_GRAPH' | 'SOURCE_SUMMARY' | 'NOTEBOOK_SUMMARY';
DEFINE FIELD OVERWRITE job_type ON TABLE source_jobs TYPE source_job_type
    MIGRATE EXISTING ROWS AS rebind_job_type USING $value FALLBACK 'EXTRACT';

-- ======================== Knowledge Graph Entities (GraphRAG) ========================

DEFINE TABLE IF NOT EXISTS kg_entities TYPE NORMAL SCHEMAFULL INLINE EDGES 64;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE kg_entities TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS name ON TABLE kg_entities TYPE string;
DEFINE FIELD IF NOT EXISTS normalized_name ON TABLE kg_entities TYPE string VALUE string::lowercase($value);
DEFINE FIELD IF NOT EXISTS entity_type ON TABLE kg_entities TYPE string DEFAULT 'CONCEPT';
DEFINE FIELD IF NOT EXISTS description ON TABLE kg_entities TYPE string DEFAULT '';
DEFINE FIELD IF NOT EXISTS aliases ON TABLE kg_entities TYPE array<string> DEFAULT [];
DEFINE FIELD IF NOT EXISTS mention_count ON TABLE kg_entities TYPE int DEFAULT 1;
DEFINE FIELD IF NOT EXISTS embedding ON TABLE kg_entities TYPE option<array<f32>>;
DEFINE FIELD IF NOT EXISTS embedding_model ON TABLE kg_entities TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE kg_entities TYPE datetime DEFAULT time::now();
DEFINE FIELD IF NOT EXISTS updated_at ON TABLE kg_entities TYPE datetime DEFAULT time::now();

-- Enforced graph edge connecting extracted entities to the source chunks where they appear.
DEFINE TABLE IF NOT EXISTS mentioned_in TYPE RELATION IN kg_entities OUT source_chunks ENFORCED SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE mentioned_in TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS source ON TABLE mentioned_in TYPE record<sources> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS context ON TABLE mentioned_in TYPE option<string>;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE mentioned_in TYPE datetime DEFAULT time::now();

-- Enforced graph edge connecting related knowledge graph entities across chunks and sources.
DEFINE TABLE IF NOT EXISTS related_to TYPE RELATION IN kg_entities OUT kg_entities ENFORCED SCHEMAFULL;
DEFINE FIELD IF NOT EXISTS notebook ON TABLE related_to TYPE record<notebooks> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS source ON TABLE related_to TYPE record<sources> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS chunk ON TABLE related_to TYPE option<record<source_chunks>> REFERENCE ON DELETE CASCADE;
DEFINE FIELD IF NOT EXISTS relation_type ON TABLE related_to TYPE string DEFAULT 'RELATES_TO';
DEFINE FIELD IF NOT EXISTS description ON TABLE related_to TYPE string DEFAULT '';
DEFINE FIELD IF NOT EXISTS weight ON TABLE related_to TYPE float DEFAULT 1.0;
DEFINE FIELD IF NOT EXISTS created_at ON TABLE related_to TYPE datetime DEFAULT time::now();

COMMIT TRANSACTION;

-- ======================== Knowledge Graph Indexes (outside transaction per SurrealDB 4) ========================

DEFINE INDEX IF NOT EXISTS idx_source_jobs_source ON TABLE source_jobs FIELDS source, job_type, status;
DEFINE INDEX IF NOT EXISTS idx_source_jobs_notebook ON TABLE source_jobs FIELDS notebook, job_type, status;
DEFINE INDEX IF NOT EXISTS idx_kg_entities_notebook_norm ON TABLE kg_entities FIELDS notebook, normalized_name UNIQUE;
DEFINE INDEX IF NOT EXISTS idx_kg_entities_notebook ON TABLE kg_entities FIELDS notebook;
DEFINE INDEX IF NOT EXISTS ft_kg_entities_name ON TABLE kg_entities FIELDS name FULLTEXT ANALYZER escruta_text BM25;
DEFINE INDEX IF NOT EXISTS ft_kg_entities_description ON TABLE kg_entities FIELDS description FULLTEXT ANALYZER escruta_text BM25;
DEFINE INDEX IF NOT EXISTS idx_mentioned_in_notebook_source ON TABLE mentioned_in FIELDS notebook, source;
DEFINE INDEX IF NOT EXISTS idx_related_to_notebook_source ON TABLE related_to FIELDS notebook, source;
