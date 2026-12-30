import { bindings, defineConfig, exports, triggers } from "cf/config";

export default defineConfig({
  worker: {
    name: "escruta-core",
    compatibilityDate: "2026-12-02",
    // Path string (not an import) so the config loads before `worker-build` has
    // generated build/index.js on a clean checkout.
    entrypoint: "./build/index.js",
    observability: {
      enabled: true,
    },
    // No limits.cpuMs override: Workers Free enforces 10 ms CPU per invocation.
    // On Workers Paid, set limits: { cpuMs: 300000 } if jobs need more than the
    // default 30 s CPU.
    triggers: [
      triggers.queue({
        name: "escruta-jobs",
        deadLetterQueue: "escruta-jobs-dlq",
        maxBatchSize: 1,
        maxBatchTimeout: 1,
        maxRetries: 3,
        retryDelay: 15,
        maxConcurrency: 2,
      }),
    ],
    env: {
      ESCRUTA_JOB_MAX_ATTEMPTS: bindings.text("4"),
      ESCRUTA_DB_NAMESPACE: bindings.text("main"),
      ESCRUTA_DB_DATABASE: bindings.text("main"),
      ESCRUTA_DB_AUTH_LEVEL: bindings.text("root"),
      ESCRUTA_DB_AUTO_MIGRATE: bindings.text("true"),
      ESCRUTA_MAIL_FROM: bindings.text("noreply@escruta.com"),
      ESCRUTA_MAIL_LOG_CODE: bindings.text("false"),
      ESCRUTA_RATE_LIMIT_ENABLED: bindings.text("true"),
      ESCRUTA_EMBEDDING_DIMENSIONS: bindings.text("1536"),
      ESCRUTA_EMBEDDING_INDEX_TYPE: bindings.text("HNSW"),
      ESCRUTA_EMBEDDING_BATCH_SIZE: bindings.text("64"),
      ESCRUTA_GRAPH_RAG_ENABLED: bindings.text("true"),
      ESCRUTA_GRAPH_RAG_MAX_CHUNKS: bindings.text("24"),
      ESCRUTA_GRAPH_RAG_PARALLELISM: bindings.text("4"),
      RUST_LOG: bindings.text("info"),
      USER_REALTIME_HUB: bindings.durableObject({
        worker: "escruta-core",
        exportName: "UserRealtimeHub",
      }),
      JOBS_QUEUE: bindings.queue({ name: "escruta-jobs" }),
      EMAIL: bindings.sendEmail(),
    },
    exports: {
      UserRealtimeHub: exports.durableObject({ storage: "sqlite" }),
    },
  },
});
