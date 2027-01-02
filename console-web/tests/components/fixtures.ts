import { vi } from "vitest";
import type {
  AdminStatusResponse,
  DeviceView,
  PairInviteCreatedResponse,
  PairInviteView,
} from "../../src/generated";

export const NO_PUBKEY = "—";

export function makeDevice(overrides: Partial<DeviceView> = {}): DeviceView {
  return {
    device_id: "dev-device-1",
    role: "host",
    endpoint_id: "echo@dev",
    label: "laptop-alice",
    pinned_host_pubkey:
      "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
    current_ver: 3,
    current_exp_unix_ms: Date.UTC(2026, 0, 2, 12, 0, 0),
    grace_ver: 2,
    grace_exp_unix_ms: Date.UTC(2026, 0, 2, 11, 30, 0),
    last_rotated_at_unix_ms: Date.UTC(2026, 0, 2, 10, 0, 0),
    created_at_unix_ms: Date.UTC(2026, 0, 1, 8, 15, 30),
    last_seen_at_unix_ms: Date.UTC(2026, 0, 2, 11, 59, 5),
    revoked_at_unix_ms: null,
    ...overrides,
  };
}

export function makeInvite(overrides: Partial<PairInviteView> = {}): PairInviteView {
  return {
    invite_id: "inv-pending",
    role: "host",
    endpoint_id: "echo@dev",
    pinned_host_pubkey: null,
    label: "pending-label",
    created_at_unix_ms: Date.UTC(2026, 0, 1, 9, 0, 0),
    expires_at_unix_ms: Date.UTC(2026, 0, 1, 10, 0, 0),
    used_at_unix_ms: null,
    state: "pending",
    ...overrides,
  };
}

export function makeCreatedInvite(
  overrides: Partial<PairInviteCreatedResponse> = {},
): PairInviteCreatedResponse {
  return {
    invite_id: "invite-created-1",
    code: "PAIR-CODE-123",
    role: "host",
    endpoint_id: "echo@dev",
    pinned_host_pubkey: null,
    label: "laptop-alice",
    created_at_unix_ms: Date.UTC(2026, 0, 1, 9, 0, 0),
    expires_at_unix_ms: Date.UTC(2026, 0, 1, 9, 10, 0),
    ...overrides,
  };
}

export const EMPTY_STATUS: AdminStatusResponse = {
  role: "director",
  version: "0.2.0",
  server_time_unix_ms: Date.UTC(2026, 0, 2, 12, 0, 0),
  cells: [],
  routes: [],
  active_leases: 0,
  active_host_tickets: 0,
  revocations_total: 0,
  leases: [],
  admission: {
    generation: 0,
    membership_sha256: "",
    membership: { existing_only: [], migration_only: [], general: [] },
  },
};

export function installClipboard(): ReturnType<typeof vi.fn> {
  const writeText = vi.fn(async () => undefined);
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText },
  });
  return writeText;
}
