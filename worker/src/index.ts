import { verifyWsTicket } from "./auth";
import { BindingsGateway } from "./bindings-gateway";
import { CoreContainer } from "./core-container";
import {
  BINDINGS_VIRTUAL_HOST,
  INTERNAL_SECRET_HEADER,
  isLocalLoopbackHostname,
  resolveInternalSecret,
  type QueueJobMessage,
  type WorkerEnv,
} from "./env";
import { UserRealtimeHub } from "./realtime-hub";

export { BindingsGateway, CoreContainer, UserRealtimeHub };

function pickContainerInstance(
  ctx: ExecutionContext,
  env: WorkerEnv,
  keyHint?: string,
): DurableObjectStub<CoreContainer> {
  const poolSize = Math.max(1, Number.parseInt(env.ESCRUTA_CONTAINER_POOL_SIZE ?? "3", 10) || 3);
  if (keyHint) {
    let hash = 0;
    for (let i = 0; i < keyHint.length; i += 1) {
      hash = (hash * 31 + keyHint.charCodeAt(i)) >>> 0;
    }
    return ctx.exports.CoreContainer.getByName(`pool-${hash % poolSize}`);
  }
  const index = Math.floor(Math.random() * poolSize);
  return ctx.exports.CoreContainer.getByName(`pool-${index}`);
}

export default {
  async fetch(request: Request, env: WorkerEnv, ctx: ExecutionContext): Promise<Response> {
    const url = new URL(request.url);

    // Local dev loopback bridge for Docker Desktop containers where workerd binds its egress
    // interceptor only to 172.17.0.1 instead of 127.0.0.1. Disabled outside local dev.
    if (url.pathname.startsWith("/_bindings/")) {
      const hostHeader = request.headers.get("host")?.split(":")[0] ?? "";
      const isLocal =
        isLocalLoopbackHostname(url.hostname) ||
        hostHeader.toLowerCase() === "host.docker.internal";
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
    const container = pickContainerInstance(ctx, env);
    return container.fetch(request);
  },

  async queue(
    batch: MessageBatch<QueueJobMessage>,
    env: WorkerEnv,
    ctx: ExecutionContext,
  ): Promise<void> {
    const secret = resolveInternalSecret(env);
    const maxAttempts = Math.max(1, Number.parseInt(env.ESCRUTA_JOB_MAX_ATTEMPTS ?? "4", 10) || 4);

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

        try {
          const container = pickContainerInstance(ctx, env, body.jobId);
          const response = await container.fetch(
            new Request(`http://container${path}`, {
              method: "POST",
              headers: {
                [INTERNAL_SECRET_HEADER]: secret,
                "x-escruta-job-attempt": String(message.attempts),
                "x-escruta-job-max-attempts": String(maxAttempts),
              },
            }),
          );

          if (response.ok) {
            await response.body?.cancel();
            message.ack();
            return;
          }

          const errBody = await response.text().catch(() => "");
          console.warn(
            `Queued ${body.kind} job ${body.jobId} (attempt ${message.attempts}/${maxAttempts}) returned HTTP ${response.status}: ${errBody}`,
          );
          message.retry();
        } catch (error) {
          console.error(
            `Queued ${body.kind} job ${body.jobId} (attempt ${message.attempts}/${maxAttempts}) failed:`,
            error,
          );
          message.retry();
        }
      }),
    );
  },
} satisfies ExportedHandler<WorkerEnv, QueueJobMessage>;
