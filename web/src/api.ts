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

export interface ApiCall {
  id: number;
  at: number;
  method: "GET" | "POST";
  path: string;
  status: number;
  ok: boolean;
  duration_ms: number;
  request_body: unknown | null;
  response_body: unknown | null;
  response_text: string | null;
}

export class ApiError extends Error {
  status: number;
  body: unknown;

  constructor(message: string, status: number, body: unknown) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.body = body;
  }
}

function parseBody(text: string): unknown | null {
  if (text.trim().length === 0) {
    return null;
  }
  try {
    return JSON.parse(text);
  } catch {
    return null;
  }
}

function errorMessage(body: unknown, fallback: string): string {
  if (body && typeof body === "object" && "message" in body) {
    const candidate = (body as ErrorResponse).message;
    if (typeof candidate === "string" && candidate.length > 0) {
      return candidate;
    }
  }
  return fallback;
}

function authHeaders(auth: AuthCredential, includeJson: boolean): Record<string, string> {
  const headers: Record<string, string> = {};
  if (auth.kind === "secret") {
    headers["x-fast-relay-admin-secret"] = auth.value;
  } else {
    headers.Authorization = `Bearer ${auth.value}`;
  }
  if (includeJson) {
    headers["content-type"] = "application/json";
  }
  return headers;
}

export class DirectorClient {
  private readonly auth: AuthCredential;
  private readonly onCall: ((call: ApiCall) => void) | null;
  private nextId = 1;

  constructor(auth: AuthCredential, onCall?: (call: ApiCall) => void) {
    this.auth = auth;
    this.onCall = onCall ?? null;
  }

  private async send(
    method: "GET" | "POST",
    path: string,
    body: unknown | undefined,
    log: boolean,
  ): Promise<unknown> {
    const started = performance.now();
    const response = await fetch(path, {
      method,
      headers: authHeaders(this.auth, body !== undefined),
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    const text = await response.text();
    const parsed = parseBody(text);
    const duration = performance.now() - started;
    if (log && this.onCall) {
      this.onCall({
        id: this.nextId++,
        at: Date.now(),
        method,
        path,
        status: response.status,
        ok: response.ok,
        duration_ms: duration,
        request_body: body ?? null,
        response_body: parsed,
        response_text: parsed === null && text.length > 0 ? text : null,
      });
    }
    if (!response.ok) {
      throw new ApiError(
        errorMessage(parsed, `HTTP ${response.status} ${response.statusText}`),
        response.status,
        parsed ?? text,
      );
    }
    if (parsed === null) {
      throw new ApiError("director returned non-JSON payload", response.status, text);
    }
    return parsed;
  }

  status(log = true): Promise<AdminStatusResponse> {
    return this.send("GET", "/v1/admin/status", undefined, log) as Promise<AdminStatusResponse>;
  }

  async health(): Promise<HealthResponse> {
    const response = await fetch("/healthz", { method: "GET" });
    if (!response.ok) {
      throw new ApiError(`HTTP ${response.status}`, response.status, await response.text());
    }
    return (await response.json()) as HealthResponse;
  }

  async metrics(): Promise<string> {
    const response = await fetch("/metrics", { method: "GET" });
    const text = await response.text();
    if (!response.ok) {
      throw new ApiError(`metrics unavailable (HTTP ${response.status})`, response.status, text);
    }
    return text;
  }

  async cellMetricsText(cellId: string, log = true): Promise<string> {
    const started = performance.now();
    const response = await fetch(`/v1/admin/cells/${encodeURIComponent(cellId)}/metrics`, {
      method: "GET",
      headers: authHeaders(this.auth, false),
    });
    const text = await response.text();
    const parsed = parseBody(text);
    if (log && this.onCall) {
      this.onCall({
        id: this.nextId++,
        at: Date.now(),
        method: "GET",
        path: `/v1/admin/cells/${encodeURIComponent(cellId)}/metrics`,
        status: response.status,
        ok: response.ok,
        duration_ms: performance.now() - started,
        request_body: null,
        response_body: parsed,
        response_text: parsed === null && text.length > 0 ? text : null,
      });
    }
    if (!response.ok) {
      throw new ApiError(
        errorMessage(parsed, `HTTP ${response.status} ${response.statusText}`),
        response.status,
        parsed ?? text,
      );
    }
    return text;
  }

  drain(cellId: string, request: DrainRequest): Promise<DrainResponse> {
    return this.send(
      "POST",
      `/v1/admin/cells/${encodeURIComponent(cellId)}/drain`,
      request,
      true,
    ) as Promise<DrainResponse>;
  }

  revoke(request: RevokeRequest): Promise<RevokeResponse> {
    return this.send("POST", "/v1/admin/revoke", request, true) as Promise<RevokeResponse>;
  }
}
