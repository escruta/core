import { verifyWsTicket } from "./auth";
import { BindingsGateway } from "./bindings-gateway";
import { CoreContainer } from "./core-container";
import {
  BINDINGS_VIRTUAL_HOST,
  DEV_PORT_HEADER,
  INTERNAL_SECRET_HEADER,
  isLocalLoopbackHostname,
  resolveInternalSecret,
  resolveLocalDbOrigin,
  type QueueJobMessage,
  type WorkerEnv,
} from "./env";
import { UserRealtimeHub } from "./realtime-hub";

export { BindingsGateway, CoreContainer, UserRealtimeHub };

const QUEUE_JOB_TIMEOUT_MS = 180_000;
const JOB_FAIL_FINALIZE_TIMEOUT_MS = 15_000;

let detectedLocalDevPort: string | null = null;

function pickApiContainer(
  ctx: ExecutionContext,
  env: WorkerEnv,
  isLocalDev: boolean,
): DurableObjectStub<CoreContainer> {
  // Use a single shared container instance in local dev (`cf dev`) to prevent
  // concurrent Docker Desktop sidecar startup races and cut local RAM usage.
  if (isLocalDev) {
    return ctx.exports.CoreContainer.getByName("dev-0");
  }
  const poolSize = Math.max(1, Number.parseInt(env.ESCRUTA_CONTAINER_POOL_SIZE ?? "3", 10) || 3);
  const index = Math.floor(Math.random() * poolSize);
  return ctx.exports.CoreContainer.getByName(`api-${index}`);
}

function pickJobContainer(
  ctx: ExecutionContext,
  env: WorkerEnv,
  jobId: string,
  isLocalDev: boolean,
): DurableObjectStub<CoreContainer> {
  if (isLocalDev) {
    return ctx.exports.CoreContainer.getByName("dev-0");
  }
  const poolSize = Math.max(
    1,
    Number.parseInt(env.ESCRUTA_JOB_CONTAINER_POOL_SIZE ?? "2", 10) || 2,
  );
  let hash = 0;
  for (let i = 0; i < jobId.length; i += 1) {
    hash = (hash * 31 + jobId.charCodeAt(i)) >>> 0;
  }
  return ctx.exports.CoreContainer.getByName(`job-${hash % poolSize}`);
}

async function notifyFinalJobFailure(
  container: DurableObjectStub<CoreContainer>,
  kind: QueueJobMessage["kind"],
  jobId: string,
  secret: string,
  devPort: string | null,
  reason: string,
): Promise<void> {
  const path =
    kind === "source"
      ? `/internal/jobs/source/${encodeURIComponent(jobId)}/fail`
      : `/internal/jobs/tool/${encodeURIComponent(jobId)}/fail`;
  const headers: Record<string, string> = {
    [INTERNAL_SECRET_HEADER]: secret,
    "content-type": "application/json",
  };
  if (devPort) {
    headers[DEV_PORT_HEADER] = devPort;
  }
  try {
    const resp = await container.fetch(
      new Request(`http://container${path}`, {
        method: "POST",
        headers,
        body: JSON.stringify({ reason }),
        signal: AbortSignal.timeout(JOB_FAIL_FINALIZE_TIMEOUT_MS),
      }),
    );
    await resp.body?.cancel();
  } catch (error) {
    console.error(`Failed to mark ${kind} job ${jobId} as FAILED on final attempt:`, error);
  }
}

export default {
  async fetch(request: Request, env: WorkerEnv, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);
    const isLocalHttp = isLocalLoopbackHostname(url.hostname);
    if (isLocalHttp) {
      detectedLocalDevPort = url.port || "8787";
    }

    // Local dev loopback bridge for Docker Desktop containers where workerd binds its egress
    // interceptor only to 172.17.0.1 instead of 127.0.0.1. Disabled outside local dev.
    if (url.pathname.startsWith("/_bindings/")) {
      const hostHeader = request.headers.get("host")?.split(":")[0] ?? "";
      const isLocal = isLocalHttp || hostHeader.toLowerCase() === "host.docker.internal";
      if (!isLocal) {
        return new Response("Not Found", { status: 404 });
      }
      const secret = resolveInternalSecret(env);
      const gateway = ctx.exports.BindingsGateway({ props: { secret } });
      const rewritten = new URL(
        `${url.pathname.slice("/_bindings".length)}${url.search}`,
        `http://${BINDINGS_VIRTUAL_HOST}`,
      );
      return gateway.fetch(new Request(rewritten, request));
    }

    // Block external clients from accessing internal queue/job execution routes.
    if (url.pathname === "/internal" || url.pathname.startsWith("/internal/")) {
      return Response.json(
        {
          type: "about:blank",
          title: "Not Found",
          status: 404,
          detail: "Resource not found",
        },
        {
          status: 404,
          headers: { "content-type": "application/problem+json" },
        },
      );
    }

    // Terminate real-time WebSocket connections directly at the user's hibernatable Durable Object.
    if (url.pathname === "/api/notifications/ws" && request.method === "GET") {
      const upgradeHeader = request.headers.get("Upgrade");
      if (!upgradeHeader || upgradeHeader.toLowerCase() !== "websocket") {
        return new Response("Expected Upgrade: websocket", { status: 426 });
      }

      const ticket = url.searchParams.get("ticket")?.trim() ?? "";
      if (!ticket) {
        return Response.json({ error: "Missing WebSocket ticket" }, { status: 401 });
      }

      const secret = resolveInternalSecret(env);
      const userId = await verifyWsTicket(secret, ticket);
      if (!userId) {
        return Response.json({ error: "Invalid or expired WebSocket ticket" }, { status: 401 });
      }

      return ctx.exports.UserRealtimeHub.getByName(userId).fetch(request);
    }

    // Forward all HTTP API & short-lived chat SSE streams to a stateless Rust container instance.
    const container = pickApiContainer(ctx, env, isLocalHttp);
    return container.fetch(request);
  },

  async queue(
    batch: MessageBatch<QueueJobMessage>,
    env: WorkerEnv,
    ctx: ExecutionContext,
  ): Promise<void> {
    const secret = resolveInternalSecret(env);
    const maxAttempts = Math.max(1, Number.parseInt(env.ESCRUTA_JOB_MAX_ATTEMPTS ?? "4", 10) || 4);
    const localDb = resolveLocalDbOrigin(env);
    const isLocalDev = detectedLocalDevPort !== null || localDb !== null;
    const localDevPort = detectedLocalDevPort ?? (localDb ? "8787" : null);

    await Promise.all(
      batch.messages.map(async (message) => {
        const body = message.body;
        if (
          !body ||
          (body.kind !== "source" && body.kind !== "tool") ||
          typeof body.jobId !== "string"
        ) {
          console.error("Dropping malformed queue message:", body);
          message.ack();
          return;
        }

        const path =
          body.kind === "source"
            ? `/internal/jobs/source/${encodeURIComponent(body.jobId)}`
            : `/internal/jobs/tool/${encodeURIComponent(body.jobId)}`;
        const container = pickJobContainer(ctx, env, body.jobId, isLocalDev);
        const headers: Record<string, string> = {
          [INTERNAL_SECRET_HEADER]: secret,
          "x-escruta-job-attempt": String(message.attempts),
          "x-escruta-job-max-attempts": String(maxAttempts),
        };
        if (localDevPort) {
          headers[DEV_PORT_HEADER] = localDevPort;
        }

        try {
          const response = await container.fetch(
            new Request(`http://container${path}`, {
              method: "POST",
              headers,
              signal: AbortSignal.timeout(QUEUE_JOB_TIMEOUT_MS),
            }),
          );

          if (response.ok) {
            await response.body?.cancel();
            message.ack();
            return;
          }

          const errBody = await response.text().catch(() => "");
          const reason = `Job worker returned HTTP ${response.status}${errBody ? `: ${errBody}` : ""}`;
          console.warn(
            `Queued ${body.kind} job ${body.jobId} (attempt ${message.attempts}/${maxAttempts}) ${reason}`,
          );
          if (message.attempts >= maxAttempts) {
            await notifyFinalJobFailure(
              container,
              body.kind,
              body.jobId,
              secret,
              localDevPort,
              reason,
            );
          }
          message.retry();
        } catch (error) {
          const reason = error instanceof Error ? error.message : String(error);
          console.error(
            `Queued ${body.kind} job ${body.jobId} (attempt ${message.attempts}/${maxAttempts}) failed:`,
            error,
          );
          if (message.attempts >= maxAttempts) {
            await notifyFinalJobFailure(
              container,
              body.kind,
              body.jobId,
              secret,
              localDevPort,
              reason,
            );
          }
          message.retry();
        }
      }),
    );
  },
} satisfies ExportedHandler<WorkerEnv, QueueJobMessage>;
