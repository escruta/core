import { bindings, defineConfig, defineContainer, exports, triggers } from "cf/config";

import type { QueueJobMessage } from "./worker/src/env.ts";
import * as entrypoint from "./worker/src/index.ts" with { type: "cf-worker" };

const coreContainer = defineContainer({
  name: "escruta-core-container",
  schedulingPolicy: "durable-object",
  images: {
    base: {
      dockerfile: "./Dockerfile",
      buildContext: ".",
    },
  },
  observability: {
    enabled: true,
  },
});

export default defineConfig({
  worker: {
    name: "escruta-core",
    entrypoint,
    compatibilityDate: "2026-12-02",
    observability: {
      enabled: true,
    },
    exports: {
      CoreContainer: exports.durableObject({
        storage: "sqlite",
        container: coreContainer,
      }),
      UserRealtimeHub: exports.durableObject({
        storage: "sqlite",
      }),
    },
    env: {
      UPLOADS: bindings.r2({
        name: "escruta-uploads",
      }),
      JOBS_QUEUE: bindings.queue<QueueJobMessage>({
        name: "escruta-jobs",
      }),
      EMAIL: bindings.sendEmail(),
      // Runtime defaults forwarded to the stateless Rust container
      ESCRUTA_CONTAINER_POOL_SIZE: bindings.text("3"),
      ESCRUTA_JOB_CONTAINER_POOL_SIZE: bindings.text("2"),
      ESCRUTA_CONTAINER_INSTANCE_TYPE: bindings.text("basic"),
      ESCRUTA_CONTAINER_INACTIVITY_MS: bindings.text("300000"),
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
      ESCRUTA_LOG_FORMAT: bindings.text("json"),
      RUST_LOG: bindings.text("info"),
      // Required secrets (configure via `cf workers secrets update` or `.dev.vars`)
      ESCRUTA_INTERNAL_SECRET: bindings.secret(),
      ESCRUTA_DB_URL: bindings.secret(),
      ESCRUTA_AI_BASE_URL: bindings.secret(),
      ESCRUTA_AI_API_KEY: bindings.secret(),
      ESCRUTA_AI_MODEL: bindings.secret(),
    },
    triggers: [
      triggers.queue({
        name: "escruta-jobs",
        maxBatchSize: 1,
        maxBatchTimeout: 1,
        maxRetries: 3,
        retryDelay: 15,
        maxConcurrency: 10,
        deadLetterQueue: "escruta-jobs-dlq",
      }),
    ],
  },
  containers: [coreContainer],
});
