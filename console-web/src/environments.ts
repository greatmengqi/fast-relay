export interface DirectorEnvironment {
  id: string;
  name: string;
  baseUrl: string;
}

const ENV_STORAGE_KEY = "fast-relay.console.environments.v2";
const SELECTED_STORAGE_KEY = "fast-relay.console.environment.v2";
const SESSION_STORAGE_KEY = "fast-relay.console.session.v2";

export interface StoredSession {
  baseUrl: string;
  kind: "secret" | "jwt";
  value: string;
}

export interface BaseUrlErrorMessages {
  protocol: string;
  invalid: string;
}

export function normalizeBaseUrl(raw: string, messages?: BaseUrlErrorMessages): string {
  const trimmed = raw.trim();
  if (!trimmed || trimmed === "/") {
    return "";
  }
  const withScheme =
    trimmed.startsWith("http://") || trimmed.startsWith("https://")
      ? trimmed
      : `http://${trimmed}`;
  let parsed: URL;
  try {
    parsed = new URL(withScheme);
  } catch {
    throw new Error(messages?.invalid ?? "Enter a valid Director Base URL");
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(
      messages?.protocol ?? "Director Base URL must use http:// or https://",
    );
  }
  return `${parsed.origin}${parsed.pathname.replace(/\/+$/, "")}`.replace(/\/+$/, "");
}

export function defaultDirectorBaseUrl(): string {
  if (typeof window === "undefined") {
    return "http://127.0.0.1:19480";
  }
  const isHttp =
    window.location.protocol === "http:" || window.location.protocol === "https:";
  if (isHttp && window.location.pathname.startsWith("/ui")) {
    return "";
  }
  return "http://127.0.0.1:19480";
}

export function describeBaseUrl(baseUrl: string, sameOriginLabel = "same-origin"): string {
  if (!baseUrl) {
    return `${window.location.origin} · ${sameOriginLabel}`;
  }
  return baseUrl;
}

export function environmentNameFor(
  baseUrl: string,
  sameOriginName = "Local Director (same-origin)",
): string {
  if (!baseUrl) {
    return sameOriginName;
  }
  try {
    const parsed = new URL(baseUrl);
    return `${parsed.hostname}:${parsed.port || (parsed.protocol === "https:" ? "443" : "80")}`;
  } catch {
    return baseUrl;
  }
}

export function loadEnvironments(): DirectorEnvironment[] {
  try {
    const raw = window.localStorage.getItem(ENV_STORAGE_KEY);
    if (!raw) {
      return [];
    }
    const parsed = JSON.parse(raw) as unknown;
    if (!Array.isArray(parsed)) {
      return [];
    }
    return parsed.flatMap((item) => {
      if (
        item &&
        typeof item === "object" &&
        "id" in item &&
        "name" in item &&
        "baseUrl" in item &&
        typeof item.id === "string" &&
        typeof item.name === "string" &&
        typeof item.baseUrl === "string"
      ) {
        return [{ id: item.id, name: item.name, baseUrl: item.baseUrl }];
      }
      return [];
    });
  } catch {
    return [];
  }
}

export function saveEnvironments(environments: DirectorEnvironment[]): void {
  try {
    window.localStorage.setItem(ENV_STORAGE_KEY, JSON.stringify(environments));
  } catch {
    // Storage may be unavailable in hardened browser contexts.
  }
}

export function upsertEnvironment(
  environments: DirectorEnvironment[],
  baseUrl: string,
  name?: string,
  sameOriginName?: string,
): { environments: DirectorEnvironment[]; saved: DirectorEnvironment } {
  const existing = environments.find((entry) => entry.baseUrl === baseUrl);
  if (existing) {
    if (name && name.trim() && name.trim() !== existing.name) {
      const updated = { ...existing, name: name.trim() };
      return {
        environments: environments.map((entry) => (entry.id === existing.id ? updated : entry)),
        saved: updated,
      };
    }
    return { environments, saved: existing };
  }
  const saved: DirectorEnvironment = {
    id: `env-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    name: name?.trim() || environmentNameFor(baseUrl, sameOriginName),
    baseUrl,
  };
  return { environments: [...environments, saved], saved };
}

export function loadSelectedBaseUrl(): string {
  try {
    const stored = window.localStorage.getItem(SELECTED_STORAGE_KEY);
    if (stored !== null) {
      return stored;
    }
  } catch {
    // Fall through to default.
  }
  return defaultDirectorBaseUrl();
}

export function saveSelectedBaseUrl(baseUrl: string): void {
  try {
    window.localStorage.setItem(SELECTED_STORAGE_KEY, baseUrl);
  } catch {
    // Ignore storage failures.
  }
}

export function loadStoredSession(): StoredSession | null {
  try {
    const raw = window.sessionStorage.getItem(SESSION_STORAGE_KEY);
    if (!raw) {
      return null;
    }
    const parsed = JSON.parse(raw) as Partial<StoredSession>;
    if (
      (parsed.kind === "secret" || parsed.kind === "jwt") &&
      typeof parsed.value === "string" &&
      parsed.value.length > 0 &&
      typeof parsed.baseUrl === "string"
    ) {
      return { baseUrl: parsed.baseUrl, kind: parsed.kind, value: parsed.value };
    }
  } catch {
    // Ignore corrupt session storage.
  }
  return null;
}

export function saveSession(session: StoredSession): void {
  try {
    window.sessionStorage.setItem(SESSION_STORAGE_KEY, JSON.stringify(session));
  } catch {
    // Ignore storage failures.
  }
}

export function clearSession(): void {
  try {
    window.sessionStorage.removeItem(SESSION_STORAGE_KEY);
  } catch {
    // Ignore storage failures.
  }
}
