import { describe, expect, it } from "vitest";
import { leaseKindLabelKey, leaseKindSearchWords } from "../../src/linkState";
import {
  buildPairRedeemCommand,
  deviceStatus,
  filterDevices,
  filterInvites,
  formatTimestamp,
  isDeviceRevoked,
  knownEndpoints,
  parseInviteDraft,
  parseInviteTtlDraft,
  truncatePubkey,
} from "../../src/pairing";
import { makeDevice, makeInvite } from "../components/fixtures";

describe("device and invite filtering", () => {
  const host = makeDevice({ device_id: "dev-host-1", label: "alice-laptop" });
  const client = makeDevice({
    device_id: "dev-client-2",
    role: "client",
    endpoint_id: "api@prod",
    label: null,
    pinned_host_pubkey: null,
    revoked_at_unix_ms: Date.UTC(2026, 0, 2, 11, 0, 0),
  });

  it("filters devices by query across id, label, endpoint and role", () => {
    expect(filterDevices([host, client], { query: "", role: "all", status: "all" })).toEqual([
      host,
      client,
    ]);
    expect(
      filterDevices([host, client], { query: "alice-laptop", role: "all", status: "all" }),
    ).toEqual([host]);
    expect(
      filterDevices([host, client], { query: "api@prod", role: "all", status: "all" }),
    ).toEqual([client]);
    expect(
      filterDevices([host, client], { query: "client", role: "all", status: "all" }),
    ).toEqual([client]);
  });

  it("filters devices by role and active/revoked status together", () => {
    expect(filterDevices([host, client], { query: "", role: "host", status: "all" })).toEqual([
      host,
    ]);
    expect(filterDevices([host, client], { query: "", role: "all", status: "revoked" })).toEqual([
      client,
    ]);
    expect(
      filterDevices([host, client], { query: "", role: "host", status: "revoked" }),
    ).toEqual([]);
  });

  it("filters invites by id, label, endpoint and lifecycle state", () => {
    const used = makeInvite({
      invite_id: "inv-used",
      label: "alice-laptop",
      state: "used",
      used_at_unix_ms: Date.UTC(2026, 0, 1, 9, 30, 0),
    });
    const expired = makeInvite({
      invite_id: "inv-expired",
      role: "client",
      endpoint_id: "api@prod",
      label: null,
      state: "expired",
    });
    const pending = makeInvite({ invite_id: "inv-pending" });
    expect(filterInvites([pending, used, expired], "used")).toEqual([used]);
    expect(filterInvites([pending, used, expired], "expired")).toEqual([expired]);
    expect(filterInvites([pending, used, expired], "api@prod")).toEqual([expired]);
    expect(filterInvites([pending, used, expired], "host")).toEqual([pending, used]);
  });

  it("classifies revocation state", () => {
    const revoked = makeDevice({ revoked_at_unix_ms: Date.UTC(2026, 0, 2) });
    expect(isDeviceRevoked(host)).toBe(false);
    expect(isDeviceRevoked(revoked)).toBe(true);
    expect(deviceStatus(host)).toBe("active");
    expect(deviceStatus(revoked)).toBe("revoked");
  });
});

describe("pairing formatting and commands", () => {
  it("truncates host public keys while leaving short values alone", () => {
    expect(truncatePubkey(null)).toBe("—");
    expect(truncatePubkey("")).toBe("—");
    expect(truncatePubkey("short")).toBe("short");
    expect(truncatePubkey("abcdefghijklmnopqrstuvwxyz", 5, 4)).toBe("abcde…wxyz");
  });

  it("formats timestamps as UTC without millisecond noise", () => {
    expect(formatTimestamp(Date.UTC(2026, 0, 2, 3, 4, 5, 999))).toBe(
      "2026-01-02 03:04:05Z",
    );
    expect(formatTimestamp(null)).toBe("—");
    expect(formatTimestamp(0)).toBe("—");
    expect(formatTimestamp(Number.NaN)).toBe("—");
  });

  it("builds a ready-to-copy CLI redeem command with the current Director URL", () => {
    expect(buildPairRedeemCommand("http://127.0.0.1:19480///", "CODE-1")).toBe(
      "fast-relay --director-url http://127.0.0.1:19480 pair redeem --code CODE-1",
    );
    expect(buildPairRedeemCommand("  https://director.example  ", "CODE-2")).toBe(
      "fast-relay --director-url https://director.example pair redeem --code CODE-2",
    );
    expect(buildPairRedeemCommand("", "CODE-3")).toBe(
      "fast-relay pair redeem --code CODE-3",
    );
  });

  it("collects known endpoints from routes, cells and devices in sorted order", () => {
    expect(
      knownEndpoints(
        [{ endpoint_id: "echo@dev" }, { endpoint_id: "api@prod" }],
        [{ endpoints: ["echo@dev", "files@dev"] }],
        [makeDevice({ endpoint_id: "chat@dev" })],
      ),
    ).toEqual(["api@prod", "chat@dev", "echo@dev", "files@dev"]);
  });
});

describe("invite draft validation", () => {
  it("parses optional TTL drafts", () => {
    expect(parseInviteTtlDraft("")).toEqual({ ok: true, ttlSecs: undefined });
    expect(parseInviteTtlDraft(" 60 ")).toEqual({ ok: true, ttlSecs: 60 });
    expect(parseInviteTtlDraft("86400")).toEqual({ ok: true, ttlSecs: 86400 });
    for (const bad of ["0", "86401", "-1", "1.5", "abc", "1 0"]) {
      expect(parseInviteTtlDraft(bad)).toEqual({
        ok: false,
        errorKey: "pairing.inviteTtlInvalid",
      });
    }
  });

  it("builds the wire request and omits empty optional fields", () => {
    expect(
      parseInviteDraft({
        role: "client",
        endpointId: "  echo@dev  ",
        label: "  alice-laptop ",
        ttl: " 120 ",
      }),
    ).toEqual({
      ok: true,
      request: {
        role: "client",
        endpoint_id: "echo@dev",
        label: "alice-laptop",
        ttl_secs: 120,
      },
    });
    expect(
      parseInviteDraft({ role: "host", endpointId: "echo@dev", label: " ", ttl: "" }),
    ).toEqual({
      ok: true,
      request: { role: "host", endpoint_id: "echo@dev" },
    });
  });

  it("rejects missing or malformed endpoints, labels and TTLs with message keys", () => {
    expect(
      parseInviteDraft({ role: "host", endpointId: " ", label: "", ttl: "" }),
    ).toEqual({
      ok: false,
      errors: { endpoint: "pairing.inviteEndpointRequired" },
    });
    expect(
      parseInviteDraft({ role: "host", endpointId: "bad endpoint!", label: "", ttl: "" }),
    ).toEqual({
      ok: false,
      errors: { endpoint: "pairing.inviteEndpointInvalid" },
    });
    expect(
      parseInviteDraft({
        role: "host",
        endpointId: "echo@dev",
        label: "x".repeat(129),
        ttl: "0",
      }),
    ).toEqual({
      ok: false,
      errors: {
        label: "pairing.inviteLabelTooLong",
        ttl: "pairing.inviteTtlInvalid",
      },
    });
    expect(
      parseInviteDraft({
        role: "host",
        endpointId: "echo@dev",
        label: "bad\u0000label",
        ttl: "",
      }),
    ).toEqual({
      ok: false,
      errors: { label: "pairing.inviteLabelInvalid" },
    });
  });
});

describe("lease kind labels", () => {
  it("distinguishes dialer splice leases from host assignment tickets", () => {
    expect(leaseKindLabelKey("splice")).toBe("detail.leaseKindSplice");
    expect(leaseKindLabelKey("host_assign")).toBe("detail.leaseKindHostAssign");
    expect(leaseKindSearchWords("splice")).toContain("dialer");
    expect(leaseKindSearchWords("host_assign")).toContain("host_assign");
  });
});
