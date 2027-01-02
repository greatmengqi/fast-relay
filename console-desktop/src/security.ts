export const CONSOLE_SCHEME = "fast-relay-console";
export const CONSOLE_HOST = "app";

export type AllowedNavigation =
  | { kind: "custom-protocol"; protocol: string; host: string }
  | { kind: "origin"; origin: string };

/**
 * Validates FAST_RELAY_CONSOLE_URL for dev-webview mode. Only loopback HTTP or
 * HTTPS is accepted; every other scheme or remote plaintext HTTP host is
 * rejected with an explicit error instead of silently loading it.
 */
export function resolveConsoleDevUrl(raw: string | undefined): string | null {
  const trimmed = raw?.trim() ?? "";
  if (trimmed.length === 0) {
    return null;
  }
  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`FAST_RELAY_CONSOLE_URL is not a valid URL: ${trimmed}`);
  }
  if (parsed.protocol === "https:") {
    return parsed.toString();
  }
  if (parsed.protocol === "http:") {
    const host = parsed.hostname.toLowerCase();
    if (host !== "127.0.0.1" && host !== "localhost") {
      throw new Error(
        `FAST_RELAY_CONSOLE_URL allows http:// only for 127.0.0.1 or localhost (received ${trimmed})`,
      );
    }
    return parsed.toString();
  }
  throw new Error(
    `FAST_RELAY_CONSOLE_URL uses unsupported scheme "${parsed.protocol}"; allowed: http://127.0.0.1, http://localhost, https://`,
  );
}

export function allowedNavigationFor(devUrl: string | null): AllowedNavigation {
  if (!devUrl) {
    return {
      kind: "custom-protocol",
      protocol: `${CONSOLE_SCHEME}:`,
      host: CONSOLE_HOST,
    };
  }
  const parsed = new URL(devUrl);
  return { kind: "origin", origin: parsed.origin };
}

export function isAllowedNavigationTarget(
  rawUrl: string,
  allowed: AllowedNavigation,
): boolean {
  let parsed: URL;
  try {
    parsed = new URL(rawUrl);
  } catch {
    return false;
  }
  if (allowed.kind === "origin") {
    return parsed.origin === allowed.origin;
  }
  return parsed.protocol === allowed.protocol && parsed.host === allowed.host;
}
