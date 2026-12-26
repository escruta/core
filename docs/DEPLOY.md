# Deployment

Cloudflare serverless deployment with the Cloudflare CLI (`cf`): Worker + Container image, R2, Queues, Durable Objects, and Email Service. Make sure the [prerequisites](../README.md#getting-started) are met.

## 1. Install dependencies and sign in to Cloudflare

```bash
pnpm install
pnpm exec cf auth login
```

## 2. Provision Cloudflare resources

Once per account:

```bash
pnpm exec cf r2 buckets create --name escruta-uploads
pnpm exec cf queues create --queue-name escruta-jobs
pnpm exec cf queues create --queue-name escruta-jobs-dlq
```

Ensure your sender domain is onboarded in **Cloudflare Email Service** (`ESCRUTA_MAIL_FROM`).

## 3. Configure production secrets

```bash
pnpm exec cf workers secrets update ESCRUTA_INTERNAL_SECRET --worker escruta-core
pnpm exec cf workers secrets update ESCRUTA_DB_URL --worker escruta-core
pnpm exec cf workers secrets update ESCRUTA_DB_USER --worker escruta-core
pnpm exec cf workers secrets update ESCRUTA_DB_PASSWORD --worker escruta-core
# Or token auth instead of user/password:
# pnpm exec cf workers secrets update ESCRUTA_DB_TOKEN --worker escruta-core
pnpm exec cf workers secrets update ESCRUTA_AI_BASE_URL --worker escruta-core
pnpm exec cf workers secrets update ESCRUTA_AI_API_KEY --worker escruta-core
pnpm exec cf workers secrets update ESCRUTA_AI_MODEL --worker escruta-core
# Content extraction & web search (TinyFish TinyFetch/TinySearch; uploaded files parsed locally)
pnpm exec cf workers secrets update ESCRUTA_TINYFISH_API_KEY --worker escruta-core
```

Point `ESCRUTA_DB_URL` at your SurrealDB Earth HTTPS endpoint (e.g. `https://<instance-id>.surrealdb.earth`). You can also upload all secrets alongside a deployment via `pnpm exec cf deploy --secrets-file .dev.vars`.

See [Configuration](CONFIG.md) for the full variable reference.

## 4. Build and deploy Worker + Container image

```bash
pnpm deploy
```

Or build once into `.cloudflare/output/v1/` and deploy the prebuilt artifact in CI:

```bash
pnpm build
pnpm exec cf deploy --prebuilt
```
