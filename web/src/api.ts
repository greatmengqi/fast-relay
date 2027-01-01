import type {
  AdminStatusResponse,
  DrainRequest,
  DrainResponse,
  ErrorResponse,
  HealthResponse,
  RevokeRequest,
  RevokeResponse,
} from "./generated";

export type AuthKind = "secret" | "jwt";

export interface AuthCredential {
  kind: AuthKind;
  value: string;
}

function authHeaders(auth: AuthCredential): Record<string, string> {
  if (auth.kind === "secret") {
    return { "x-fast-relay-admin-secret": auth.value };
  }
  return { Authorization: `Bearer ${auth.value}` };
}

async function readError(response: Response): Promise<string> {
  const text = await response.text();
  if (!text) {
    return `HTTP ${response.status} ${response.statusText}`;
  }
  try {
    const body = JSON.parse(text) as Partial<ErrorResponse>;
    if (body.error && body.message) {
      return `${body.error}: ${body.message}`;
    }
  } catch {
    // Non-JSON error bodies fall back to raw text.
  }
  return `HTTP ${response.status}: ${text}`;
}

async function parseJson<T>(response: Response): Promise<T> {
  if (!response.ok) {
    throw new Error(await readError(response));
  }
  return (await response.json()) as T;
}

export async function fetchStatus(
  auth: AuthCredential,
  signal?: AbortSignal,
): Promise<AdminStatusResponse> {
  const response = await fetch("/v1/admin/status", {
    method: "GET",
    headers: authHeaders(auth),
    signal,
  });
  return parseJson<AdminStatusResponse>(response);
}

export async function fetchHealth(signal?: AbortSignal): Promise<HealthResponse> {
  const response = await fetch("/healthz", { method: "GET", signal });
  return parseJson<HealthResponse>(response);
}

export async function fetchMetricsText(signal?: AbortSignal): Promise<string> {
  const response = await fetch("/metrics", { method: "GET", signal });
  if (!response.ok) {
    throw new Error(await readError(response));
  }
  return response.text();
}

export async function fetchCellMetricsText(
  auth: AuthCredential,
  cellId: string,
  signal?: AbortSignal,
): Promise<string> {
  const response = await fetch(`/v1/admin/cells/${encodeURIComponent(cellId)}/metrics`, {
    method: "GET",
    headers: authHeaders(auth),
    signal,
  });
  if (!response.ok) {
    throw new Error(await readError(response));
  }
  return response.text();
}

export async function drainCell(
  auth: AuthCredential,
  cellId: string,
  request: DrainRequest,
): Promise<DrainResponse> {
  const response = await fetch(`/v1/admin/cells/${encodeURIComponent(cellId)}/drain`, {
    method: "POST",
    headers: { ...authHeaders(auth), "Content-Type": "application/json" },
    body: JSON.stringify(request),
  });
  return parseJson<DrainResponse>(response);
}

export async function revokeTarget(
  auth: AuthCredential,
  request: RevokeRequest,
): Promise<RevokeResponse> {
  const response = await fetch("/v1/admin/revoke", {
    method: "POST",
    headers: { ...authHeaders(auth), "Content-Type": "application/json" },
    body: JSON.stringify(request),
  });
  return parseJson<RevokeResponse>(response);
}
