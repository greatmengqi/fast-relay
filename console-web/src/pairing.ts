import type {
  AdminCreatePairInviteRequest,
  DeviceRole,
  DeviceView,
  PairInviteView,
} from "./generated";
import { matchesFilter } from "./fuzzy";
import type { MessageKey } from "./i18n";

export type DeviceRoleFilter = "all" | DeviceRole;
export type DeviceStatusFilter = "all" | "active" | "revoked";

export interface DeviceFilterState {
  query: string;
  role: DeviceRoleFilter;
  status: DeviceStatusFilter;
}

export const DEFAULT_DEVICE_FILTER: DeviceFilterState = {
  query: "",
  role: "all",
  status: "all",
};

export function isDeviceRevoked(device: DeviceView): boolean {
  return device.revoked_at_unix_ms != null;
}

export function deviceStatus(device: DeviceView): "active" | "revoked" {
  return isDeviceRevoked(device) ? "revoked" : "active";
}

export function filterDevices(
  devices: readonly DeviceView[],
  filter: DeviceFilterState,
): DeviceView[] {
  return devices.filter((device) => {
    if (filter.role !== "all" && device.role !== filter.role) {
      return false;
    }
    if (filter.status !== "all" && deviceStatus(device) !== filter.status) {
      return false;
    }
    const statusWords = isDeviceRevoked(device)
      ? "revoked 已吊销 revoked_at"
      : "active 活跃 active_at";
    const roleWords = device.role === "host" ? "host 宿主" : "client 客户端";
    const haystack = [
      device.device_id,
      device.endpoint_id,
      device.label ?? "",
      device.pinned_host_pubkey ?? "",
      device.role,
      roleWords,
      statusWords,
      `v${device.current_ver}`,
    ].join(" ");
    return matchesFilter(haystack, filter.query);
  });
}

export function filterInvites(
  invites: readonly PairInviteView[],
  query: string,
): PairInviteView[] {
  return invites.filter((invite) => {
    const stateWords =
      invite.state === "pending"
        ? "pending 待使用"
        : invite.state === "used"
          ? "used 已使用"
          : "expired 已过期";
    const roleWords = invite.role === "host" ? "host 宿主" : "client 客户端";
    const haystack = [
      invite.invite_id,
      invite.endpoint_id,
      invite.label ?? "",
      invite.role,
      roleWords,
      invite.state,
      stateWords,
    ].join(" ");
    return matchesFilter(haystack, query);
  });
}

export function truncatePubkey(pubkey: string | null | undefined, head = 10, tail = 8): string {
  if (!pubkey || pubkey.length === 0) {
    return "—";
  }
  if (pubkey.length <= head + tail + 1) {
    return pubkey;
  }
  return `${pubkey.slice(0, head)}…${pubkey.slice(-tail)}`;
}

export function formatTimestamp(unixMs: number | null | undefined): string {
  if (unixMs == null || !Number.isFinite(unixMs) || unixMs <= 0) {
    return "—";
  }
  return `${new Date(unixMs).toISOString().replace("T", " ").slice(0, 19)}Z`;
}

export function buildPairRedeemCommand(directorUrl: string, code: string): string {
  const base = directorUrl.trim().replace(/\/+$/, "");
  const parts = ["fast-relay"];
  if (base.length > 0) {
    parts.push("--director-url", base);
  }
  parts.push("pair", "redeem", "--code", code);
  return parts.join(" ");
}

const ENDPOINT_ID_PATTERN = /^[A-Za-z0-9._:@-]{1,128}$/;
export const MAX_INVITE_TTL_SECS = 86_400;
export const MAX_INVITE_LABEL_LENGTH = 128;

export interface InviteDraft {
  role: DeviceRole;
  endpointId: string;
  label: string;
  ttl: string;
}

export type InviteDraftField = "endpoint" | "label" | "ttl";

export type InviteDraftResult =
  | { ok: true; request: AdminCreatePairInviteRequest }
  | { ok: false; errors: Partial<Record<InviteDraftField, MessageKey>> };

export function parseInviteTtlDraft(
  draft: string,
): { ok: true; ttlSecs: number | undefined } | { ok: false; errorKey: MessageKey } {
  const trimmed = draft.trim();
  if (trimmed.length === 0) {
    return { ok: true, ttlSecs: undefined };
  }
  if (!/^\d+$/.test(trimmed)) {
    return { ok: false, errorKey: "pairing.inviteTtlInvalid" };
  }
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed) || parsed < 1 || parsed > MAX_INVITE_TTL_SECS) {
    return { ok: false, errorKey: "pairing.inviteTtlInvalid" };
  }
  return { ok: true, ttlSecs: parsed };
}

export function parseInviteDraft(draft: InviteDraft): InviteDraftResult {
  const errors: Partial<Record<InviteDraftField, MessageKey>> = {};
  const endpointId = draft.endpointId.trim();
  if (endpointId.length === 0) {
    errors.endpoint = "pairing.inviteEndpointRequired";
  } else if (!ENDPOINT_ID_PATTERN.test(endpointId)) {
    errors.endpoint = "pairing.inviteEndpointInvalid";
  }

  const label = draft.label.trim();
  if (label.length > MAX_INVITE_LABEL_LENGTH) {
    errors.label = "pairing.inviteLabelTooLong";
  } else if (/[\u0000-\u001f\u007f]/.test(label)) {
    errors.label = "pairing.inviteLabelInvalid";
  }

  const ttl = parseInviteTtlDraft(draft.ttl);
  if (!ttl.ok) {
    errors.ttl = ttl.errorKey;
  }

  if (Object.keys(errors).length > 0 || !ttl.ok) {
    return { ok: false, errors };
  }

  const request: AdminCreatePairInviteRequest = {
    role: draft.role,
    endpoint_id: endpointId,
  };
  if (label.length > 0) {
    request.label = label;
  }
  if (ttl.ttlSecs !== undefined) {
    request.ttl_secs = ttl.ttlSecs;
  }
  return { ok: true, request };
}

export function knownEndpoints(
  routes: readonly { endpoint_id: string }[],
  cells: readonly { endpoints: string[] }[],
  devices: readonly DeviceView[],
): string[] {
  const endpoints = new Set<string>();
  for (const route of routes) {
    endpoints.add(route.endpoint_id);
  }
  for (const cell of cells) {
    for (const endpoint of cell.endpoints) {
      endpoints.add(endpoint);
    }
  }
  for (const device of devices) {
    endpoints.add(device.endpoint_id);
  }
  return [...endpoints].sort((a, b) => a.localeCompare(b));
}
