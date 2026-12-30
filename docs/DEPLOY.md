# Deployment

Cloudflare serverless deployment with the **Cloudflare CLI (`cf`)**: a single Rust Worker (`escruta-core`) + Queues, Durable Objects, and Email Service bindings. Make sure the [prerequisites](../README.md#getting-started) are met.

## 1. Install dependencies and sign in to Cloudflare

```bash
pnpm install
pnpm exec cf auth login
```

## 2. Provision Cloudflare resources

Once per account:

```bash
pnpm exec cf queues create --queue-name escruta-jobs
pnpm exec cf queues create --queue-name escruta-jobs-dlq
```

Ensure your sender domain is onboarded in **Cloudflare Email Service** (`ESCRUTA_MAIL_FROM`). The `EMAIL` binding is declared in `cloudflare.config.ts`; Queue producer/consumer (`JOBS_QUEUE`) and the `USER_REALTIME_HUB` Durable Object export are also declared there. `wrangler.config.ts` only defines the `worker-build --release` custom build command used by the Wrangler delegate.

> The Worker can deploy on either **Workers Free** or **Workers Paid**. It does not override `limits.cpuMs`, so each invocation uses its plan's CPU limit: 10 ms per invocation on Free, 30 s by default on Paid. On Free also note the plan limits: 100,000 requests/day, 10,000 Queue operations/day, 24-hour queue retention, and Cloudflare Email Service sending only to verified destination addresses (OTP emails to arbitrary recipients require Paid). On Paid, raise CPU to up to 5 minutes by adding `limits: { cpuMs: 300000 }` in `cloudflare.config.ts` if heavy jobs need it.

## 3. Configure production secrets

The `cf workers secrets update` command prompts for the secret value:

```bash
pnpm exec cf workers secrets update ESCRUTA_INTERNAL_SECRET --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_DB_URL --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_DB_USER --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_DB_PASSWORD --worker escruta-core --type secret_text
# Or token auth instead of user/password:
# pnpm exec cf workers secrets update ESCRUTA_DB_TOKEN --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_AI_BASE_URL --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_AI_API_KEY --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_AI_MODEL --worker escruta-core --type secret_text
pnpm exec cf workers secrets update ESCRUTA_EMBEDDING_MODEL --worker escruta-core --type secret_text
# URL extraction & web search (TinyFish TinyFetch/TinySearch)
pnpm exec cf workers secrets update ESCRUTA_TINYFISH_API_KEY --worker escruta-core --type secret_text
```

Point `ESCRUTA_DB_URL` at your SurrealDB Earth HTTPS endpoint (e.g. `https://<instance-id>.surrealdb.earth`). `wss://`/`ws://` URLs are mapped to their HTTP(S) equivalent on Workers because the WASM build uses SurrealDB's `protocol-http` transport.

See [Configuration](CONFIG.md) for the full variable reference.

## 4. Build and deploy the Rust Worker

```bash
pnpm deploy
```

`cf deploy` runs the Wrangler delegate, which executes the custom build command (`worker-build --release`, declared in `wrangler.config.ts`) and writes the Build Output (`.cloudflare/output/v1/`) before uploading `build/index.js` + the Wasm module. The Worker bundle is ~6.1 MiB uncompressed (well below the 64 MiB Workers limit). `wrangler` remains a devDependency because `cf` delegates Rust Worker build/dev to Wrangler; there is no `wrangler.jsonc`.

To validate/build the bundle locally without deploying:

```bash
pnpm deploy:dry
pnpm build
```
