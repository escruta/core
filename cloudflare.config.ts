import { bindings, defineConfig, exports, triggers } from "cf/config";

export default defineConfig({
  worker: {
    name: "escruta-core",
    compatibilityDate: "2026-12-02",
    entrypoint: "./build/index.js",
    observability: {
      enabled: true,
    },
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
