import type {
  AdminCreatePairInviteRequest,
  AdminStatusResponse,
  DeviceListResponse,
  DeviceRevokeResponse,
  DrainRequest,
  DrainResponse,
  ErrorResponse,
  HealthResponse,
  PairInviteCreatedResponse,
  PairInviteListResponse,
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
  private readonly baseUrl: string;
  private readonly auth: AuthCredential;
  private readonly onCall: ((call: ApiCall) => void) | null;
  private nextId = 1;

  constructor(baseUrl: string, auth: AuthCredential, onCall?: (call: ApiCall) => void) {
    this.baseUrl = baseUrl.replace(/\/+$/, "");
    this.auth = auth;
    this.onCall = onCall ?? null;
  }

  getBaseUrl(): string {
    return this.baseUrl;
  }

  private url(path: string): string {
    return `${this.baseUrl}${path}`;
  }

  private async request(
    method: "GET" | "POST",
    path: string,
    body: unknown | undefined,
    log: boolean,
    auth: boolean,
  ): Promise<{ response: Response; text: string; parsed: unknown | null }> {
    const started = performance.now();
    let response: Response;
    try {
      response = await fetch(this.url(path), {
        method,
        headers: auth ? authHeaders(this.auth, body !== undefined) : body === undefined ? {} : { "content-type": "application/json" },
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch (error) {
      throw new ApiError(
        `network error contacting ${this.baseUrl || window.location.origin}: ${error instanceof Error ? error.message : String(error)}`,
        0,
        null,
      );
    }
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
    return { response, text, parsed };
  }

  private async send(
    method: "GET" | "POST",
    path: string,
    body: unknown | undefined,
  ): Promise<unknown> {
    const { response, text, parsed } = await this.request(method, path, body, true, true);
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

  status(): Promise<AdminStatusResponse> {
    return this.send("GET", "/v1/admin/status", undefined) as Promise<AdminStatusResponse>;
  }

  async health(): Promise<HealthResponse> {
    const { response, text, parsed } = await this.request("GET", "/healthz", undefined, false, false);
    if (!response.ok) {
      throw new ApiError(`HTTP ${response.status}`, response.status, parsed ?? text);
    }
    if (parsed === null) {
      throw new ApiError("director returned non-JSON health payload", response.status, text);
    }
    return parsed as HealthResponse;
  }

  async metrics(): Promise<string> {
    const { response, text } = await this.request("GET", "/metrics", undefined, false, false);
    if (!response.ok) {
      throw new ApiError(`metrics unavailable (HTTP ${response.status})`, response.status, text);
    }
    return text;
  }

  async cellMetricsText(cellId: string): Promise<string> {
    const path = `/v1/admin/cells/${encodeURIComponent(cellId)}/metrics`;
    const { response, text, parsed } = await this.request("GET", path, undefined, true, true);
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
    ) as Promise<DrainResponse>;
  }

  undrain(cellId: string): Promise<DrainResponse> {
    return this.send(
      "POST",
      `/v1/admin/cells/${encodeURIComponent(cellId)}/undrain`,
      undefined,
    ) as Promise<DrainResponse>;
  }

  revoke(request: RevokeRequest): Promise<RevokeResponse> {
    return this.send("POST", "/v1/admin/revoke", request) as Promise<RevokeResponse>;
  }

  listDevices(): Promise<DeviceListResponse> {
    return this.send("GET", "/v1/admin/devices", undefined) as Promise<DeviceListResponse>;
  }

  revokeDevice(deviceId: string): Promise<DeviceRevokeResponse> {
    return this.send(
      "POST",
      `/v1/admin/devices/${encodeURIComponent(deviceId)}/revoke`,
      undefined,
    ) as Promise<DeviceRevokeResponse>;
  }

  listPairInvites(): Promise<PairInviteListResponse> {
    return this.send("GET", "/v1/admin/pair/invites", undefined) as Promise<PairInviteListResponse>;
  }

  createPairInvite(
    request: AdminCreatePairInviteRequest,
  ): Promise<PairInviteCreatedResponse> {
    return this.send(
      "POST",
      "/v1/admin/pair/invites",
      request,
    ) as Promise<PairInviteCreatedResponse>;
  }
}
