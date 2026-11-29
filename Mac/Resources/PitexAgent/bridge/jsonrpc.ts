// Reading newline-delimited JSON-RPC 2.0 lines from a CLI's stdout.
// Inbound token-shaped fields are dropped before any caller sees them.
// Nothing in this module reads credential files.

const SECRET_KEYS = new Set([
  "authToken",
  "accessToken",
  "refreshToken",
  "idToken",
  "chatgptAuthTokens",
  "apiKey",
  "api_key",
]);

export function redactSecrets(value: unknown): unknown {
  if (Array.isArray(value)) return value.map((item) => redactSecrets(item));
  if (!value || typeof value !== "object") return value;
  const copy: Record<string, unknown> = {};
  for (const [key, inner] of Object.entries(value as Record<string, unknown>)) {
    if (SECRET_KEYS.has(key)) continue;
    copy[key] = redactSecrets(inner);
  }
  return copy;
}

/** One stdout line as a redacted JSON object, or null for anything a dispatcher cannot read. */
export function parseRecord(line: string): Record<string, unknown> | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    return null;
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
  return redactSecrets(parsed) as Record<string, unknown>;
}
