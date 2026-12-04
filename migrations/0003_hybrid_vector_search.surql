BEGIN TRANSACTION;

-- Vector embeddings on source_chunks for native SurrealDB 4 hybrid search (BM25 + vector + RRF).
-- The vector index (HNSW or DISKANN) is provisioned according to ESCRUTA_EMBEDDING_DIMENSIONS
-- and ESCRUTA_EMBEDDING_INDEX_TYPE when embeddings are enabled.
DEFINE FIELD IF NOT EXISTS embedding ON TABLE source_chunks TYPE option<array<float>>;
DEFINE FIELD IF NOT EXISTS embedding_model ON TABLE source_chunks TYPE option<string>;

-- Allow asynchronous EMBED_SOURCE jobs alongside extraction and summarization jobs.
DEFINE FIELD OVERWRITE job_type ON TABLE source_jobs TYPE string
    ASSERT $value IN ['EXTRACT', 'EMBED_SOURCE', 'SOURCE_SUMMARY', 'NOTEBOOK_SUMMARY'];

COMMIT TRANSACTION;
