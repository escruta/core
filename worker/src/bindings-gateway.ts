import { WorkerEntrypoint } from "cloudflare:workers";

import { constantTimeSecretEq } from "./auth";
import {
  INTERNAL_SECRET_HEADER,
  LOCAL_DB_VIRTUAL_HOST,
  type QueueJobMessage,
  type WorkerEnv,
} from "./env";

export interface BindingsGatewayProps {
  secret: string;
  localDbOrigin?: string;
}

interface EmailSendPayload {
  to: string;
  from: string;
  subject: string;
  text?: string;
  html?: string;
}

interface RealtimePublishPayload {
  userId: string;
  eventName: string;
  data: unknown;
}

/**
 * Outbound HTTP interceptor exposing Cloudflare Workers bindings (R2, Queues,
 * Email Service, Durable Objects) to the stateless Rust container over the
 * local loopback virtual host `http://bindings.internal`.
 */
export class BindingsGateway extends WorkerEntrypoint<WorkerEnv, BindingsGatewayProps> {
  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);

    // Local development loopback proxy for host SurrealDB (`http://surreal.local` -> `http://127.0.0.1:<port>`).
    if (url.hostname === LOCAL_DB_VIRTUAL_HOST) {
      const origin = this.ctx.props.localDbOrigin;
      if (!origin) {
        return Response.json({ error: "Forbidden" }, { status: 403 });
      }
      const upstream = new URL(`${url.pathname}${url.search}`, origin);
      const proxied = new Request(upstream, request);
      proxied.headers.delete("host");
      return fetch(proxied);
    }

    const provided = request.headers.get(INTERNAL_SECRET_HEADER)?.trim() ?? "";
    const expected = this.ctx.props.secret;
    if (!provided || !(await constantTimeSecretEq(expected, provided))) {
      return Response.json({ error: "Unauthorized" }, { status: 401 });
    }

    const { pathname } = url;

    if (pathname.startsWith("/r2/")) {
      return this.handleR2(request, pathname.slice(4));
    }
    if (pathname === "/queues/jobs" && request.method === "POST") {
      return this.handleQueueEnqueue(request);
    }
    if (pathname === "/email/send" && request.method === "POST") {
      return this.handleEmailSend(request);
    }
    if (pathname === "/realtime/publish" && request.method === "POST") {
      return this.handleRealtimePublish(request);
    }

    return Response.json({ error: "Not Found" }, { status: 404 });
  }

  private async handleR2(request: Request, rawKey: string): Promise<Response> {
    let key: string;
    try {
      key = rawKey
        .split("/")
        .map((segment) => decodeURIComponent(segment))
        .join("/");
    } catch {
      return Response.json({ error: "Invalid object key encoding" }, { status: 400 });
    }

    if (!key || key.includes("..")) {
      return Response.json({ error: "Invalid object key" }, { status: 400 });
    }

    switch (request.method) {
      case "PUT": {
        const contentType = request.headers.get("content-type") ?? undefined;
        const hasKnownLength = request.headers.has("content-length");
        const body = hasKnownLength ? request.body : await request.arrayBuffer();
        await this.env.UPLOADS.put(
          key,
          body,
          contentType ? { httpMetadata: { contentType } } : undefined,
        );
        return new Response(null, { status: 204 });
      }
      case "GET": {
        const object = await this.env.UPLOADS.get(key);
        if (!object) {
          return new Response(null, { status: 404 });
        }
        const headers = new Headers();
        object.writeHttpMetadata(headers);
        headers.set("etag", object.httpEtag);
        return new Response(object.body, { status: 200, headers });
      }
      case "DELETE": {
        await this.env.UPLOADS.delete(key);
        return new Response(null, { status: 204 });
      }
      default:
        return new Response("Method Not Allowed", { status: 405 });
    }
  }

  private async handleQueueEnqueue(request: Request): Promise<Response> {
    const payload = (await request.json()) as Partial<QueueJobMessage>;
    if (
      (payload.kind !== "source" && payload.kind !== "tool") ||
      typeof payload.jobId !== "string" ||
      payload.jobId.trim().length === 0
    ) {
      return Response.json({ error: "Invalid queue job payload" }, { status: 400 });
    }

    await this.env.JOBS_QUEUE.send({
      kind: payload.kind,
      jobId: payload.jobId,
    });
    return Response.json({ enqueued: true }, { status: 202 });
  }

  private async handleEmailSend(request: Request): Promise<Response> {
    const payload = (await request.json()) as Partial<EmailSendPayload>;
    if (!payload.to || !payload.from || !payload.subject || (!payload.text && !payload.html)) {
      return Response.json({ error: "Invalid email payload" }, { status: 400 });
    }

    try {
      const result = await this.env.EMAIL.send({
        to: payload.to,
        from: payload.from,
        subject: payload.subject,
        text: payload.text,
        html: payload.html,
      });
      return Response.json({ messageId: result?.messageId ?? null }, { status: 200 });
    } catch (error) {
      const code =
        error instanceof Error && "code" in error
          ? String((error as { code?: unknown }).code)
          : "EMAIL_SEND_ERROR";
      const message = error instanceof Error ? error.message : String(error);
      console.error("Cloudflare Email Service error:", code, message);
      const status =
        code === "E_RATE_LIMIT_EXCEEDED" || code === "E_DAILY_LIMIT_EXCEEDED" ? 429 : 502;
      return Response.json({ error: message, code }, { status });
    }
  }

  private async handleRealtimePublish(request: Request): Promise<Response> {
    const payload = (await request.json()) as Partial<RealtimePublishPayload>;
    if (!payload.userId || !payload.eventName) {
      return Response.json({ error: "Invalid realtime payload" }, { status: 400 });
    }

    const hub = this.ctx.exports.UserRealtimeHub.getByName(payload.userId);
    const delivered = await hub.publish(payload.eventName, payload.data ?? null);
    return Response.json({ delivered }, { status: 200 });
  }
}
