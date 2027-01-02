import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError, DirectorClient, type ApiCall } from "../../src/api";

function jsonResponse(
  body: unknown,
  init: { status?: number; statusText?: string } = {},
): Response {
  const status = init.status ?? 200;
  const text = JSON.stringify(body);
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: init.statusText ?? "OK",
    text: vi.fn(async () => text),
  } as unknown as Response;
}

describe("DirectorClient device pairing endpoints", () => {
  let fetchMock: ReturnType<typeof vi.fn>;

  beforeEach(() => {
    fetchMock = vi.fn();
    vi.stubGlobal("fetch", fetchMock);
  });

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function lastCall(): [string, RequestInit] {
    return fetchMock.mock.calls[0] as [string, RequestInit];
  }

  it("lists paired devices with admin-secret auth and logs the call", async () => {
    const payload = { devices: [] };
    fetchMock.mockResolvedValueOnce(jsonResponse(payload));
    const calls: ApiCall[] = [];
    const client = new DirectorClient(
      "http://director.test/",
      { kind: "secret", value: "s3cret" },
      (call) => calls.push(call),
    );

    await expect(client.listDevices()).resolves.toEqual(payload);

    const [url, init] = lastCall();
    expect(url).toBe("http://director.test/v1/admin/devices");
    expect(init.method).toBe("GET");
    expect(init.headers).toEqual({ "x-fast-relay-admin-secret": "s3cret" });
    expect(init.body).toBeUndefined();
    expect(calls).toHaveLength(1);
    expect(calls[0]).toMatchObject({
      method: "GET",
      path: "/v1/admin/devices",
      status: 200,
      ok: true,
    });
  });

  it("lists pairing invites with JWT auth", async () => {
    const payload = { invites: [] };
    fetchMock.mockResolvedValueOnce(jsonResponse(payload));
    const client = new DirectorClient("http://director.test", {
      kind: "jwt",
      value: "op-token",
    });

    await expect(client.listPairInvites()).resolves.toEqual(payload);

    const [url, init] = lastCall();
    expect(url).toBe("http://director.test/v1/admin/pair/invites");
    expect(init.method).toBe("GET");
    expect(init.headers).toEqual({ Authorization: "Bearer op-token" });
    expect(init.body).toBeUndefined();
  });

  it("creates a pairing invite with JSON body including optional TTL", async () => {
    const response = { invite_id: "inv-1", code: "CODE-1" };
    fetchMock.mockResolvedValueOnce(jsonResponse(response));
    const client = new DirectorClient("http://director.test", {
      kind: "secret",
      value: "admin",
    });
    const request = {
      role: "client" as const,
      endpoint_id: "echo@dev",
      label: "alice-laptop",
      ttl_secs: 120,
    };

    await expect(client.createPairInvite(request)).resolves.toEqual(response);

    const [url, init] = lastCall();
    expect(url).toBe("http://director.test/v1/admin/pair/invites");
    expect(init.method).toBe("POST");
    expect(init.headers).toEqual({
      "x-fast-relay-admin-secret": "admin",
      "content-type": "application/json",
    });
    expect(JSON.parse(String(init.body))).toEqual(request);
  });

  it("omits absent optional fields from the invite payload", async () => {
    fetchMock.mockResolvedValueOnce(jsonResponse({ invite_id: "inv-2", code: "C" }));
    const client = new DirectorClient("http://director.test", {
      kind: "secret",
      value: "admin",
    });

    await client.createPairInvite({ role: "host", endpoint_id: "echo@dev" });

    const [, init] = lastCall();
    expect(JSON.parse(String(init.body))).toEqual({
      role: "host",
      endpoint_id: "echo@dev",
    });
  });

  it("revokes a device by encoded path with no request body", async () => {
    const response = { device_id: "dev/one", revoked: true };
    fetchMock.mockResolvedValueOnce(jsonResponse(response));
    const calls: ApiCall[] = [];
    const client = new DirectorClient(
      "http://director.test",
      { kind: "secret", value: "admin" },
      (call) => calls.push(call),
    );

    await expect(client.revokeDevice("dev/one")).resolves.toEqual(response);

    const [url, init] = lastCall();
    expect(url).toBe("http://director.test/v1/admin/devices/dev%2Fone/revoke");
    expect(init.method).toBe("POST");
    expect(init.headers).toEqual({ "x-fast-relay-admin-secret": "admin" });
    expect(init.body).toBeUndefined();
    expect(calls[0]).toMatchObject({
      method: "POST",
      path: "/v1/admin/devices/dev%2Fone/revoke",
      status: 200,
      request_body: null,
    });
  });

  it("surfaces the Director error message as an ApiError", async () => {
    fetchMock.mockResolvedValue(
      jsonResponse(
        { error: "device_not_found", message: "device not found" },
        { status: 404, statusText: "Not Found" },
      ),
    );
    const client = new DirectorClient("http://director.test", {
      kind: "secret",
      value: "admin",
    });

    await expect(client.revokeDevice("missing")).rejects.toMatchObject({
      name: "ApiError",
      status: 404,
      message: "device not found",
    });
    await expect(client.revokeDevice("missing")).rejects.toBeInstanceOf(ApiError);
  });
});
