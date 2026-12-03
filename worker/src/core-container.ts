import { DurableObject } from "cloudflare:workers";

import {
  BINDINGS_VIRTUAL_HOST,
  DEV_PORT_HEADER,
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
const STARTUP_MAX_ATTEMPTS = 2;
const LIVENESS_MAX_PROBES = 120;
const LIVENESS_PROBE_INTERVAL_MS = 250;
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
  private lastExitError: unknown;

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
    const explicitDevPort = request.headers.get(DEV_PORT_HEADER)?.trim() || null;
    let localDevPort: string | null = explicitDevPort;
    if (isLocalLoopbackHostname(url.hostname)) {
      localDevPort = url.port || "8787";
      await this.ctx.storage.put("localDevPort", localDevPort);
    } else if (explicitDevPort) {
      await this.ctx.storage.put("localDevPort", explicitDevPort);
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
    forwarded.headers.delete(DEV_PORT_HEADER);
    // Let Cloudflare's edge handle client-facing HTTP compression; avoid compressing
    // on the internal Worker <-> Container loopback hop where workerd injects Accept-Encoding.
    forwarded.headers.delete("accept-encoding");

    const clientIp = request.headers.get("cf-connecting-ip");
    if (clientIp && !forwarded.headers.has("x-forwarded-for")) {
      forwarded.headers.set("x-forwarded-for", clientIp);
    }

    try {
      return await this.ctx.container!.getTcpPort(CONTAINER_PORT).fetch(forwarded);
    } catch (error) {
      if (!this.ctx.container?.running) {
        this.ready = false;
      }
      throw error;
    }
  }

  private async ensureReady(localDevPort: string | null): Promise<void> {
    const container = this.ctx.container;
    if (!container) {
      throw new Error("Container binding is not configured on CoreContainer Durable Object");
    }

    let lastStartupError: unknown;
    for (let bootAttempt = 1; bootAttempt <= STARTUP_MAX_ATTEMPTS; bootAttempt += 1) {
      try {
        await this.startAndWaitUntilLive(container, localDevPort);
        return;
      } catch (error) {
        lastStartupError = error;
        this.ready = false;
        console.warn(
          `Escruta Core container startup attempt ${bootAttempt}/${STARTUP_MAX_ATTEMPTS} failed:`,
          error,
        );
        try {
          await container.destroy("Resetting container after failed startup");
        } catch {
          // Container may already be stopped or have no active instance.
        }
        if (bootAttempt < STARTUP_MAX_ATTEMPTS) {
          await scheduler.wait(500);
        }
      }
    }

    throw new Error("Escruta Core container did not become ready on port 8080", {
      cause: lastStartupError,
    });
  }

  private async startAndWaitUntilLive(
    container: Container,
    localDevPort: string | null,
  ): Promise<void> {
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

    let exitedDuringStartup = false;
    this.lastExitError = undefined;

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

    this.observeExit(() => {
      exitedDuringStartup = true;
    });
    await container.setInactivityTimeout(inactivityMs);

    const port = container.getTcpPort(CONTAINER_PORT);
    let lastError: unknown;
    for (let attempt = 0; attempt < LIVENESS_MAX_PROBES; attempt += 1) {
      if (exitedDuringStartup || !container.running) {
        throw new Error("Escruta Core container exited before becoming ready", {
          cause: this.lastExitError ?? lastError,
        });
      }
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
      await scheduler.wait(LIVENESS_PROBE_INTERVAL_MS);
    }

    throw new Error("Escruta Core container liveness probe timed out on port 8080", {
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

  private observeExit(onExit?: () => void): void {
    if (this.monitoring || !this.ctx.container) {
      if (this.monitoring && onExit) {
        void this.monitoring.finally(onExit);
      }
      return;
    }
    this.monitoring = this.ctx.container
      .monitor()
      .then(() => {
        console.log("Escruta Core container stopped cleanly");
      })
      .catch((error: unknown) => {
        this.lastExitError = error;
        console.error("Escruta Core container exited with error:", error);
      })
      .finally(() => {
        this.ready = false;
        this.monitoring = undefined;
        onExit?.();
      });
    this.ctx.waitUntil(this.monitoring);
  }
}
