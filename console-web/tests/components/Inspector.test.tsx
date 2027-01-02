import { beforeEach, describe, expect, it, vi } from "vitest";
import userEvent from "@testing-library/user-event";
import { screen, waitFor } from "@testing-library/react";
import { Inspector } from "../../src/components/Inspector";
import { truncatePubkey } from "../../src/pairing";
import {
  EMPTY_STATUS,
  installClipboard,
  makeDevice,
} from "./fixtures";
import { renderWithI18n } from "./testUtils";

function renderInspector(
  device = makeDevice(),
  selection = { kind: "device" as const, id: device.device_id },
) {
  const onRequestRevokeDevice = vi.fn();
  renderWithI18n(
    <Inspector
      status={EMPTY_STATUS}
      selection={selection}
      device={device}
      onClose={vi.fn()}
      onDrain={vi.fn()}
      onUndrain={vi.fn()}
      onRevoke={vi.fn()}
      onRequestRevokeDevice={onRequestRevokeDevice}
    />,
  );
  return { onRequestRevokeDevice, device };
}

describe("Inspector device selection", () => {
  beforeEach(() => {
    installClipboard();
  });

  it("shows device details with copyable id, endpoint and pinned host key", async () => {
    const user = userEvent.setup();
    const writeText = installClipboard();
    const device = makeDevice();
    renderInspector(device);

    expect(screen.getByText("PAIRED DEVICE")).toBeInTheDocument();
    expect(screen.getAllByText("dev-device-1").length).toBeGreaterThan(0);
    expect(screen.getByText("laptop-alice")).toBeInTheDocument();
    expect(screen.getByText(truncatePubkey(device.pinned_host_pubkey))).toBeInTheDocument();
    expect(screen.getByText("2026-01-02 12:00:00Z")).toBeInTheDocument();
    expect(screen.getByText("v3 · HOST")).toBeInTheDocument();

    await user.click(
      screen.getByRole("button", { name: "Copy device id dev-device-1" }),
    );
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("dev-device-1"));

    await user.click(
      screen.getByRole("button", { name: "Copy pinned host public key for dev-device-1" }),
    );
    await waitFor(() =>
      expect(writeText).toHaveBeenCalledWith(device.pinned_host_pubkey),
    );

    await user.click(
      screen.getByRole("button", { name: "Copy endpoint echo@dev" }),
    );
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("echo@dev"));
  });

  it("offers quick revoke for active devices", async () => {
    const user = userEvent.setup();
    const { device, onRequestRevokeDevice } = renderInspector();
    await user.click(screen.getByRole("button", { name: "REVOKE DEVICE" }));
    expect(onRequestRevokeDevice).toHaveBeenCalledWith(device);
  });

  it("marks revoked devices as revoked and hides quick revoke", () => {
    const device = makeDevice({
      revoked_at_unix_ms: Date.UTC(2026, 0, 2, 11, 0, 0),
    });
    renderInspector(device);
    expect(screen.getAllByText("REVOKED").length).toBeGreaterThan(0);
    expect(screen.getByText("2026-01-02 11:00:00Z")).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "REVOKE DEVICE" }),
    ).not.toBeInTheDocument();
  });

  it("reports a missing selected device", () => {
    renderInspector(undefined as never, { kind: "device", id: "gone" });
    expect(
      screen.getAllByText("This paired device is not present in the current device list.")
        .length,
    ).toBeGreaterThan(0);
  });
});
