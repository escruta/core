BEGIN TRANSACTION;

-- Persist notebook example questions in SurrealDB instead of in-memory caches
DEFINE FIELD IF NOT EXISTS example_questions ON TABLE notebooks TYPE option<string>;
DEFINE FIELD IF NOT EXISTS example_questions_updated_at ON TABLE notebooks TYPE option<datetime>;

-- Object storage key (Cloudflare R2) for uploaded files pending extraction
DEFINE FIELD IF NOT EXISTS storage_key ON TABLE source_jobs TYPE option<string>;

-- Real-time fan-out now runs via Cloudflare Durable Objects WebSocket Hibernation
REMOVE TABLE IF EXISTS sse_events;

COMMIT TRANSACTION;
