import { beforeEach, describe, expect, it, vi } from "vitest";
import userEvent from "@testing-library/user-event";
import { screen, waitFor } from "@testing-library/react";
import { DevicesPanel } from "../../src/components/DevicesPanel";
import { truncatePubkey } from "../../src/pairing";
import { installClipboard, makeDevice, makeInvite } from "./fixtures";
import { renderWithI18n } from "./testUtils";

const host = makeDevice();
const revokedClient = makeDevice({
  device_id: "dev-client-2",
  role: "client",
  endpoint_id: "api@prod",
  label: null,
  pinned_host_pubkey: null,
  current_ver: 1,
  revoked_at_unix_ms: Date.UTC(2026, 0, 2, 11, 0, 0),
});
const invites = [
  makeInvite({ invite_id: "inv-pending", state: "pending", label: "pending-label" }),
  makeInvite({
    invite_id: "inv-used",
    state: "used",
    label: "used-label",
    used_at_unix_ms: Date.UTC(2026, 0, 1, 9, 30, 0),
  }),
  makeInvite({
    invite_id: "inv-expired",
    state: "expired",
    role: "client",
    endpoint_id: "api@prod",
    label: null,
  }),
];

function renderPanel(
  overrides: Partial<Parameters<typeof DevicesPanel>[0]> = {},
) {
  const props: Parameters<typeof DevicesPanel>[0] = {
    devices: [host, revokedClient],
    invites,
    devicesLoading: false,
    invitesLoading: false,
    devicesError: null,
    invitesError: null,
    selected: null,
    onSelectDevice: vi.fn(),
    onRequestRevoke: vi.fn(),
    onGenerateInvite: vi.fn(),
    onRefresh: vi.fn(),
    onRetryDevices: vi.fn(),
    onRetryInvites: vi.fn(),
    ...overrides,
  };
  renderWithI18n(<DevicesPanel {...props} />);
  return props;
}

describe("DevicesPanel", () => {
  beforeEach(() => {
    installClipboard();
  });

  it("renders paired devices with role, endpoint, resume, key, status and timestamps", async () => {
    renderPanel();

    expect(screen.getByText("dev-device-1")).toBeInTheDocument();
    expect(screen.getByText("laptop-alice")).toBeInTheDocument();
    expect(screen.getAllByText("HOST").length).toBeGreaterThan(0);
    expect(screen.getAllByText("echo@dev").length).toBeGreaterThan(0);
    expect(screen.getByText("v3")).toBeInTheDocument();
    expect(screen.getByText(truncatePubkey(host.pinned_host_pubkey))).toBeInTheDocument();
    expect(screen.getAllByText("ACTIVE").length).toBeGreaterThan(0);
    expect(screen.getAllByText("created 2026-01-01 08:15:30Z").length).toBeGreaterThan(0);
    expect(screen.getAllByText("last seen 2026-01-02 11:59:05Z").length).toBeGreaterThan(0);
    expect(screen.getAllByText("expires 2026-01-02 12:00:00Z").length).toBeGreaterThan(0);
    expect(screen.getByText("dev-client-2")).toBeInTheDocument();
    expect(screen.getAllByText("REVOKED").length).toBeGreaterThan(0);

    expect(screen.getByText("inv-pending")).toBeInTheDocument();
    expect(screen.getByText("inv-used")).toBeInTheDocument();
    expect(screen.getByText("inv-expired")).toBeInTheDocument();
    expect(screen.getByText("PENDING")).toBeInTheDocument();
    expect(screen.getByText("USED")).toBeInTheDocument();
    expect(screen.getByText("EXPIRED")).toBeInTheDocument();
    expect(screen.getByText("used 2026-01-01 09:30:00Z")).toBeInTheDocument();
  });

  it("filters devices by search, role and status and filters invites by query", async () => {
    const user = userEvent.setup();
    renderPanel();

    const hostRow = () =>
      screen.queryByRole("button", { name: "Inspect paired device dev-device-1" });
    const clientRow = () =>
      screen.queryByRole("button", { name: "Inspect paired device dev-client-2" });

    await user.type(screen.getByLabelText("Filter paired devices"), "client");
    expect(hostRow()).not.toBeInTheDocument();
    expect(clientRow()).toBeInTheDocument();

    await user.clear(screen.getByLabelText("Filter paired devices"));
    await user.selectOptions(screen.getByLabelText("Filter by role"), "host");
    expect(hostRow()).toBeInTheDocument();
    expect(clientRow()).not.toBeInTheDocument();

    await user.selectOptions(screen.getByLabelText("Filter by role"), "all");
    await user.selectOptions(screen.getByLabelText("Filter by status"), "revoked");
    expect(hostRow()).not.toBeInTheDocument();
    expect(clientRow()).toBeInTheDocument();

    await user.type(screen.getByLabelText("Filter pairing invites"), "used");
    expect(screen.getByText("inv-used")).toBeInTheDocument();
    expect(screen.queryByText("inv-pending")).not.toBeInTheDocument();
    expect(screen.queryByText("inv-expired")).not.toBeInTheDocument();
  });

  it("selects devices from rows and keeps row actions from selecting", async () => {
    const user = userEvent.setup();
    const props = renderPanel();

    await user.click(
      screen.getByRole("button", { name: "Inspect paired device dev-device-1" }),
    );
    expect(props.onSelectDevice).toHaveBeenCalledWith("dev-device-1");

    await user.click(screen.getByRole("button", { name: "Revoke device dev-device-1" }));
    expect(props.onRequestRevoke).toHaveBeenCalledWith(host);
    expect(props.onSelectDevice).toHaveBeenCalledTimes(1);

    expect(
      screen.getByRole("button", { name: "Revoke device dev-client-2" }),
    ).toBeDisabled();
  });

  it("copies the full pinned host public key and invite id", async () => {
    const user = userEvent.setup();
    const writeText = installClipboard();
    renderPanel();

    await user.click(
      screen.getByRole("button", { name: "Copy pinned host public key for dev-device-1" }),
    );
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(host.pinned_host_pubkey),
    );

    await user.click(
      screen.getByRole("button", { name: "Copy invite id inv-used" }),
    );
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("inv-used"));
  });

  it("shows device errors with a retry action", async () => {
    const user = userEvent.setup();
    const props = renderPanel({
      devices: [],
      invites: [],
      devicesError: "offline",
    });
    expect(
      screen.getByText("Failed to load paired devices: offline"),
    ).toBeInTheDocument();
    expect(screen.getByText("No pairing invites have been issued yet.")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "RETRY" }));
    expect(props.onRetryDevices).toHaveBeenCalledTimes(1);
  });

  it("shows loading states", () => {
    renderPanel({ devices: [], invites: [], devicesLoading: true, invitesLoading: true });
    expect(screen.getAllByText("Loading paired devices and invites…").length).toBe(2);
  });

  it("shows empty states", () => {
    renderPanel({ devices: [], invites: [] });
    expect(
      screen.getByText(
        "No paired devices yet. Generate a pairing code to pair a host or client.",
      ),
    ).toBeInTheDocument();
    expect(screen.getByText("No pairing invites have been issued yet.")).toBeInTheDocument();
  });
});
