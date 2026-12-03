const UUID_REGEX = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const encoder = new TextEncoder();

async function importHmacKey(secret: string): Promise<CryptoKey> {
  return crypto.subtle.importKey(
    "raw",
    encoder.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign", "verify"],
  );
}

function hexToBytes(hex: string): Uint8Array<ArrayBuffer> | null {
  if (hex.length === 0 || hex.length % 2 !== 0) {
    return null;
  }
  const buffer = new ArrayBuffer(hex.length / 2);
  const bytes = new Uint8Array(buffer);
  for (let i = 0; i < hex.length; i += 2) {
    const byte = Number.parseInt(hex.slice(i, i + 2), 16);
    if (Number.isNaN(byte)) {
      return null;
    }
    bytes[i / 2] = byte;
  }
  return bytes;
}

/**
 * Constant-time comparison of two secret strings using Web Crypto HMAC-SHA256.
 */
export async function constantTimeSecretEq(expected: string, provided: string): Promise<boolean> {
  const key = await importHmacKey("escruta-internal-secret-compare");
  const expectedMac = await crypto.subtle.sign("HMAC", key, encoder.encode(expected));
  return crypto.subtle.verify("HMAC", key, expectedMac, encoder.encode(provided));
}

/**
 * Verifies a short-lived HMAC-SHA256 WebSocket ticket issued by Escruta Core:
 * `<user_id>.<exp_unix_secs>.<hmac_sha256_hex>`.
 * Returns the authenticated `userId` or `null` if invalid/expired.
 */
export async function verifyWsTicket(secret: string, ticket: string): Promise<string | null> {
  const parts = ticket.split(".");
  if (parts.length !== 3) {
    return null;
  }
  const [userId, expStr, sigHex] = parts;
  if (!userId || !expStr || !sigHex || !UUID_REGEX.test(userId)) {
    return null;
  }

  const exp = Number.parseInt(expStr, 10);
  if (!Number.isFinite(exp) || exp < Math.floor(Date.now() / 1000)) {
    return null;
  }

  const sigBytes = hexToBytes(sigHex);
  if (!sigBytes) {
    return null;
  }

  const key = await importHmacKey(secret);
  const valid = await crypto.subtle.verify(
    "HMAC",
    key,
    sigBytes,
    encoder.encode(`${userId}.${expStr}`),
  );
  return valid ? userId : null;
}
