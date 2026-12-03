import { DurableObject } from "cloudflare:workers";

import {
  BINDINGS_VIRTUAL_HOST,
  LOCAL_DB_VIRTUAL_HOST,
  buildContainerEnv,
  isLocalLoopbackHostname,
  resolveInternalSecret,
  resolveLocalDbOrigin,
  type WorkerEnv,
} from "./env";

const CONTAINER_PORT = 8080;
const DEFAULT_INACTIVITY_TIMEOUT_MS = 5 * 60 * 1000; // 5 minutes scale-to-zero
const MAX_INACTIVITY_TIMEOUT_MS = 6 * 60 * 60 * 1000; // 6 hours Cloudflare limit
const DRAIN_TIMEOUT_MS = 20_000;
const SIGTERM = 15;

type ContainerInstanceType =
  | "lite"
  | "basic"
  | "standard-1"
  | "standard-2"
  | "standard-3"
  | "standard-4";

const VALID_INSTANCE_TYPES = new Set<ContainerInstanceType>([
  "lite",
  "basic",
  "standard-1",
  "standard-2",
  "standard-3",
  "standard-4",
]);

function resolveInstanceType(raw: string | undefined): ContainerInstanceType {
  const candidate = raw?.trim() as ContainerInstanceType | undefined;
  if (candidate && VALID_INSTANCE_TYPES.has(candidate)) {
    return candidate;
  }
  return "basic";
}

function resolveInactivityTimeoutMs(raw: string | undefined): number {
  const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
  if (!Number.isFinite(parsed) || parsed <= 0) {
    return DEFAULT_INACTIVITY_TIMEOUT_MS;
  }
  return Math.min(Math.max(parsed, 30_000), MAX_INACTIVITY_TIMEOUT_MS);
}

/**
 * Stateless scale-to-zero Cloudflare Container supervisor running the native
 * Rust `escruta-core` binary (document extraction, SurrealDB 4, AI orchestration).
 */
export class CoreContainer extends DurableObject<WorkerEnv> {
  private ready = false;
  private starting: Promise<void> | undefined;
  private monitoring: Promise<void> | undefined;

  constructor(ctx: DurableObjectState, env: WorkerEnv) {
    super(ctx, env);
    const container = ctx.container;
    if (container?.running) {
      const inactivityMs = resolveInactivityTimeoutMs(env.ESCRUTA_CONTAINER_INACTIVITY_MS);
      void ctx.blockConcurrencyWhile(() => container.setInactivityTimeout(inactivityMs));
      this.observeExit();
    }
  }

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    let localDevPort: string | null = null;
    if (isLocalLoopbackHostname(url.hostname)) {
      localDevPort = url.port || "8787";
      await this.ctx.storage.put("localDevPort", localDevPort);
    } else if (url.hostname === "container") {
      localDevPort = (await this.ctx.storage.get<string>("localDevPort")) ?? null;
    }

    if (!this.ready || !this.ctx.container?.running) {
      this.starting ??= this.ensureReady(localDevPort).finally(() => {
        this.starting = undefined;
      });
      await this.starting;
    }

    url.protocol = "http:";
    url.host = "container";
    const forwarded = new Request(url, request);
    forwarded.headers.delete("host");

    const clientIp = request.headers.get("cf-connecting-ip");
    if (clientIp && !forwarded.headers.has("x-forwarded-for")) {
      forwarded.headers.set("x-forwarded-for", clientIp);
    }

    return this.ctx.container!.getTcpPort(CONTAINER_PORT).fetch(forwarded);
  }

  private async ensureReady(localDevPort: string | null): Promise<void> {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("Container binding is not configured on CoreContainer Durable Object");
    }

    const targetImage = container.images.base;
    const inactivityMs = resolveInactivityTimeoutMs(this.env.ESCRUTA_CONTAINER_INACTIVITY_MS);

    // Gracefully drain and replace the running container if a newer image was deployed.
    if (container.running) {
      const info = await container.inspect();
      if (info && info.image !== "" && info.image !== targetImage) {
        this.ready = false;
        await this.drainAndStop(container);
      }
    }

    if (!container.running) {
      this.ready = false;
      const secret = resolveInternalSecret(this.env);
      const localDb = resolveLocalDbOrigin(this.env);
      const gateway = this.ctx.exports.BindingsGateway({
        props: localDb ? { secret, localDbOrigin: localDb.origin } : { secret },
      });
      await container.interceptOutboundHttp(BINDINGS_VIRTUAL_HOST, gateway);
      if (localDb) {
        await container.interceptOutboundHttp(LOCAL_DB_VIRTUAL_HOST, gateway);
      }

      container.start({
        image: targetImage,
        instance: resolveInstanceType(this.env.ESCRUTA_CONTAINER_INSTANCE_TYPE),
        enableInternet: true,
        env: buildContainerEnv(this.env, secret, localDb, localDevPort),
      });
    }

    this.observeExit();
    await container.setInactivityTimeout(inactivityMs);

    const port = container.getTcpPort(CONTAINER_PORT);
    let lastError: unknown;
    for (let attempt = 0; attempt < 150; attempt += 1) {
      try {
        const probe = await port.fetch("http://container/actuator/health/liveness", {
          signal: AbortSignal.timeout(1000),
        });
        await probe.body?.cancel();
        if (probe.ok) {
          this.ready = true;
          return;
        }
        lastError = new Error(`Liveness probe returned HTTP ${probe.status}`);
      } catch (error) {
        lastError = error;
      }
      await scheduler.wait(200);
    }

    throw new Error("Escruta Core container did not become ready on port 8080", {
      cause: lastError,
    });
  }

  private async drainAndStop(container: Container): Promise<void> {
    let drainTimer: ReturnType<typeof setTimeout> | undefined;
    container.signal(SIGTERM);
    try {
      await Promise.race([
        container.monitor().catch((error: unknown) => {
          console.warn("Escruta Core container exited during rollout drain:", error);
        }),
        new Promise<void>((resolve) => {
          drainTimer = setTimeout(resolve, DRAIN_TIMEOUT_MS);
        }),
      ]);
    } finally {
      if (drainTimer !== undefined) {
        clearTimeout(drainTimer);
      }
    }

    if (container.running) {
      await container.destroy("Replaced by newer image");
    }
  }

  private observeExit(): void {
    if (this.monitoring || !this.ctx.container) {
      return;
    }
    this.monitoring = this.ctx.container
      .monitor()
      .then(() => {
        console.log("Escruta Core container stopped cleanly");
      })
      .catch((error: unknown) => {
        console.error("Escruta Core container exited with error:", error);
      })
      .finally(() => {
        this.ready = false;
        this.monitoring = undefined;
      });
    this.ctx.waitUntil(this.monitoring);
  }
}
