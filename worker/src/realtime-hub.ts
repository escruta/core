import { DurableObject } from "cloudflare:workers";

import type { WorkerEnv } from "./env";

interface WsAttachment {
  connectedAt: number;
}

/**
 * Per-user Durable Object handling real-time notifications using the
 * WebSocket Hibernation API.
 *
 * Clients remain connected across hibernation with zero duration billing
 * while idle; the object wakes only for ~1ms when an event is published.
 */
export class UserRealtimeHub extends DurableObject<WorkerEnv> {
  override async fetch(request: Request): Promise<Response> {
    const upgradeHeader = request.headers.get("Upgrade");
    if (!upgradeHeader || upgradeHeader.toLowerCase() !== "websocket") {
      return new Response("Expected Upgrade: websocket", { status: 426 });
    }

    const pair = new WebSocketPair();
    const [client, server] = Object.values(pair);

    this.ctx.acceptWebSocket(server);
    const attachment: WsAttachment = { connectedAt: Date.now() };
    server.serializeAttachment(attachment);

    return new Response(null, {
      status: 101,
      webSocket: client,
    });
  }

  /**
   * Broadcasts an event envelope to every hibernated WebSocket attached to this user.
   */
  async publish(eventName: string, data: unknown): Promise<number> {
    const frame = JSON.stringify({ event: eventName, data });
    let delivered = 0;

    for (const ws of this.ctx.getWebSockets()) {
      try {
        ws.send(frame);
        delivered += 1;
      } catch {
        try {
          ws.close(1011, "Failed to deliver event");
        } catch {
          // Socket already closed.
        }
      }
    }

    return delivered;
  }

  override async webSocketMessage(ws: WebSocket, message: string | ArrayBuffer): Promise<void> {
    if (typeof message === "string" && message === "ping") {
      ws.send("pong");
    }
  }

  override async webSocketClose(
    ws: WebSocket,
    code: number,
    reason: string,
    _wasClean: boolean,
  ): Promise<void> {
    if (code >= 1000 && code < 5000 && ![1004, 1005, 1006, 1015].includes(code)) {
      ws.close(code, reason);
    } else {
      ws.close();
    }
  }

  override async webSocketError(ws: WebSocket, _error: unknown): Promise<void> {
    try {
      ws.close(1011, "WebSocket error");
    } catch {
      // Ignore already closed socket.
    }
  }
}
