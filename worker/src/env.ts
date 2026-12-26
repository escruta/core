export type QueueJobKind = "source" | "tool";

export interface QueueJobMessage {
  kind: QueueJobKind;
  jobId: string;
}

export interface WorkerRuntimeVars {
  ESCRUTA_INTERNAL_SECRET?: string;
  ESCRUTA_CONTAINER_POOL_SIZE?: string;
  ESCRUTA_JOB_CONTAINER_POOL_SIZE?: string;
  ESCRUTA_CONTAINER_INSTANCE_TYPE?: string;
  ESCRUTA_CONTAINER_INACTIVITY_MS?: string;
  ESCRUTA_JOB_MAX_ATTEMPTS?: string;
  ESCRUTA_DB_URL?: string;
  ESCRUTA_DB_NAMESPACE?: string;
  ESCRUTA_DB_DATABASE?: string;
  ESCRUTA_DB_USER?: string;
  ESCRUTA_DB_PASSWORD?: string;
  ESCRUTA_DB_TOKEN?: string;
  ESCRUTA_DB_AUTH_LEVEL?: string;
  ESCRUTA_DB_AUTO_MIGRATE?: string;
  ESCRUTA_AI_BASE_URL?: string;
  ESCRUTA_AI_API_KEY?: string;
  ESCRUTA_AI_MODEL?: string;
  ESCRUTA_AI_SESSION_HEADER?: string;
  ESCRUTA_AI_SESSION_ID?: string;
  ESCRUTA_EMBEDDING_BASE_URL?: string;
  ESCRUTA_EMBEDDING_API_KEY?: string;
  ESCRUTA_EMBEDDING_MODEL?: string;
  ESCRUTA_EMBEDDING_DIMENSIONS?: string;
  ESCRUTA_EMBEDDING_INDEX_TYPE?: string;
  ESCRUTA_EMBEDDING_BATCH_SIZE?: string;
  ESCRUTA_SESSION_EXPIRATION_SECONDS?: string;
  ESCRUTA_AUTH_CODE_LENGTH?: string;
  ESCRUTA_AUTH_CODE_TTL_SECONDS?: string;
  ESCRUTA_AUTH_CODE_MAX_ATTEMPTS?: string;
  ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS?: string;
  ESCRUTA_WS_TICKET_TTL_SECONDS?: string;
  ESCRUTA_MAIL_FROM?: string;
  ESCRUTA_MAIL_LOG_CODE?: string;
  ESCRUTA_JOBS_SUMMARY_PARALLELISM?: string;
  ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS?: string;
  ESCRUTA_GRAPH_RAG_ENABLED?: string;
  ESCRUTA_GRAPH_RAG_MAX_CHUNKS?: string;
  ESCRUTA_GRAPH_RAG_PARALLELISM?: string;
  ESCRUTA_RATE_LIMIT_ENABLED?: string;
  ESCRUTA_RATE_LIMIT_AUTH?: string;
  ESCRUTA_RATE_LIMIT_CHAT?: string;
  ESCRUTA_RATE_LIMIT_WINDOW?: string;
  ESCRUTA_TINYFISH_API_KEY?: string;
  ESCRUTA_TINYFISH_FETCH_URL?: string;
  ESCRUTA_TINYFISH_SEARCH_URL?: string;
  ESCRUTA_WEB_SEARCH_ENABLED?: string;
  ESCRUTA_WEB_SEARCH_MAX_RESULTS?: string;
  ESCRUTA_WEB_SEARCH_LOCATION?: string;
  ESCRUTA_WEB_SEARCH_LANGUAGE?: string;
  ESCRUTA_LOG_FORMAT?: string;
  RUST_LOG?: string;
}

export type WorkerEnv = Omit<Env, keyof WorkerRuntimeVars> & WorkerRuntimeVars;

export const INTERNAL_SECRET_HEADER = "x-escruta-internal-secret";
export const DEV_PORT_HEADER = "x-escruta-dev-port";
export const BINDINGS_VIRTUAL_HOST = "bindings.internal";
export const LOCAL_DB_VIRTUAL_HOST = "surreal.local";
export const DEFAULT_DEV_INTERNAL_SECRET = "escruta-dev-internal-secret";
export const DEFAULT_LOCAL_DB_ORIGIN = "http://127.0.0.1:8000";

const CONTAINER_FORWARDED_ENV_KEYS = [
  "ESCRUTA_DB_URL",
  "ESCRUTA_DB_NAMESPACE",
  "ESCRUTA_DB_DATABASE",
  "ESCRUTA_DB_USER",
  "ESCRUTA_DB_PASSWORD",
  "ESCRUTA_DB_TOKEN",
  "ESCRUTA_DB_AUTH_LEVEL",
  "ESCRUTA_DB_AUTO_MIGRATE",
  "ESCRUTA_AI_BASE_URL",
  "ESCRUTA_AI_API_KEY",
  "ESCRUTA_AI_MODEL",
  "ESCRUTA_AI_SESSION_HEADER",
  "ESCRUTA_AI_SESSION_ID",
  "ESCRUTA_EMBEDDING_BASE_URL",
  "ESCRUTA_EMBEDDING_API_KEY",
  "ESCRUTA_EMBEDDING_MODEL",
  "ESCRUTA_EMBEDDING_DIMENSIONS",
  "ESCRUTA_EMBEDDING_INDEX_TYPE",
  "ESCRUTA_EMBEDDING_BATCH_SIZE",
  "ESCRUTA_SESSION_EXPIRATION_SECONDS",
  "ESCRUTA_AUTH_CODE_LENGTH",
  "ESCRUTA_AUTH_CODE_TTL_SECONDS",
  "ESCRUTA_AUTH_CODE_MAX_ATTEMPTS",
  "ESCRUTA_AUTH_VERIFICATION_TOKEN_TTL_SECONDS",
  "ESCRUTA_WS_TICKET_TTL_SECONDS",
  "ESCRUTA_MAIL_FROM",
  "ESCRUTA_MAIL_LOG_CODE",
  "ESCRUTA_JOBS_SUMMARY_PARALLELISM",
  "ESCRUTA_JOBS_SUMMARY_MAX_CHUNKS",
  "ESCRUTA_GRAPH_RAG_ENABLED",
  "ESCRUTA_GRAPH_RAG_MAX_CHUNKS",
  "ESCRUTA_GRAPH_RAG_PARALLELISM",
  "ESCRUTA_RATE_LIMIT_ENABLED",
  "ESCRUTA_RATE_LIMIT_AUTH",
  "ESCRUTA_RATE_LIMIT_CHAT",
  "ESCRUTA_RATE_LIMIT_WINDOW",
  "ESCRUTA_TINYFISH_API_KEY",
  "ESCRUTA_TINYFISH_FETCH_URL",
  "ESCRUTA_TINYFISH_SEARCH_URL",
  "ESCRUTA_WEB_SEARCH_ENABLED",
  "ESCRUTA_WEB_SEARCH_MAX_RESULTS",
  "ESCRUTA_WEB_SEARCH_LOCATION",
  "ESCRUTA_WEB_SEARCH_LANGUAGE",
  "ESCRUTA_LOG_FORMAT",
  "RUST_LOG",
] as const;

export function resolveInternalSecret(env: WorkerEnv): string {
  const configured = env.ESCRUTA_INTERNAL_SECRET?.trim();
  if (configured && configured.length > 0) {
    return configured;
  }
  return DEFAULT_DEV_INTERNAL_SECRET;
}

export function isLocalLoopbackHostname(hostname: string): boolean {
  const lower = hostname.toLowerCase();
  return lower === "localhost" || lower === "127.0.0.1" || lower === "[::1]" || lower === "::1";
}

/**
 * Detects when `ESCRUTA_DB_URL` is unset or points at host loopback (`localhost` / `127.0.0.1`).
 * Because containers run in an isolated network namespace during `cf dev`, loopback addresses
 * are routed to the host SurrealDB instance via `host.docker.internal` (Docker Desktop) or
 * the `surreal.local` outbound intercept (native Linux Docker Engine).
 * Remote URLs (e.g. SurrealDB Earth `https://<id>.surrealdb.earth`) return `null` and connect directly.
 */
export function resolveLocalDbOrigin(env: WorkerEnv): { origin: string; port: string } | null {
  const raw = env.ESCRUTA_DB_URL?.trim();
  if (!raw) {
    return { origin: DEFAULT_LOCAL_DB_ORIGIN, port: "8000" };
  }

  let parsed: URL;
  try {
    parsed = new URL(raw.includes("://") ? raw : `https://${raw}`);
  } catch {
    return null;
  }

  if (!isLocalLoopbackHostname(parsed.hostname)) {
    return null;
  }

  const port = parsed.port || "8000";
  return { origin: `http://127.0.0.1:${port}`, port };
}

export function buildContainerEnv(
  env: WorkerEnv,
  internalSecret: string,
  localDb: { origin: string; port: string } | null,
  localDevPort: string | null,
): Record<string, string> {
  const result: Record<string, string> = {
    ESCRUTA_PORT: "8080",
    ESCRUTA_BINDINGS_URL: `http://${BINDINGS_VIRTUAL_HOST}`,
    ESCRUTA_INTERNAL_SECRET: internalSecret,
    ESCRUTA_LOG_FORMAT: "json",
  };

  for (const key of CONTAINER_FORWARDED_ENV_KEYS) {
    const value = env[key];
    if (typeof value === "string" && value.length > 0) {
      result[key] = value;
    }
  }

  if (localDevPort) {
    result.ESCRUTA_DEV_HOST_BINDINGS_URL = `http://host.docker.internal:${localDevPort}/_bindings`;
  }

  if (localDb) {
    result.ESCRUTA_DB_URL = `http://${LOCAL_DB_VIRTUAL_HOST}`;
    result.ESCRUTA_DEV_HOST_DB_URL = `http://host.docker.internal:${localDb.port}`;
  }

  return result;
}
