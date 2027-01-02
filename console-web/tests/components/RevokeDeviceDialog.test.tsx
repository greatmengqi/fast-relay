import { describe, expect, it, vi } from "vitest";
import userEvent from "@testing-library/user-event";
import { screen, waitFor } from "@testing-library/react";
import { RevokeDeviceDialog } from "../../src/components/RevokeDeviceDialog";
import { makeDevice } from "./fixtures";
import { renderWithI18n } from "./testUtils";

describe("RevokeDeviceDialog", () => {
  it("confirms revocation and shows a pending state while the request is in flight", async () => {
    const user = userEvent.setup();
    const device = makeDevice();
    let resolve!: (value: { device_id: string; revoked: boolean }) => void;
    const onConfirm = vi.fn(
      () =>
        new Promise<{ device_id: string; revoked: boolean }>((next) => {
          resolve = next;
        }),
    );
    const onOpenChange = vi.fn();
    renderWithI18n(
      <RevokeDeviceDialog
        device={device}
        open
        onOpenChange={onOpenChange}
        onConfirm={onConfirm}
      />,
    );

    expect(screen.getAllByText("Revoke paired device?").length).toBeGreaterThan(0);
    expect(screen.getByText(/This permanently revokes device dev-device-1/)).toBeInTheDocument();
    expect(screen.getByText(/holding this device's token/)).toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "REVOKE DEVICE" }));
    expect(onConfirm).toHaveBeenCalledWith("dev-device-1");
    const pending = await screen.findByRole("button", { name: "REVOKING…" });
    expect(pending).toBeDisabled();

    resolve({ device_id: "dev-device-1", revoked: true });
    await waitFor(() => expect(onOpenChange).toHaveBeenCalledWith(false));
  });

  it("cancels without calling the API", async () => {
    const user = userEvent.setup();
    const onConfirm = vi.fn();
    const onOpenChange = vi.fn();
    renderWithI18n(
      <RevokeDeviceDialog
        device={makeDevice()}
        open
        onOpenChange={onOpenChange}
        onConfirm={onConfirm}
      />,
    );

    await user.click(screen.getByRole("button", { name: "CANCEL" }));
    expect(onConfirm).not.toHaveBeenCalled();
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it("keeps the dialog open and shows an error when revocation fails", async () => {
    const user = userEvent.setup();
    const onOpenChange = vi.fn();
    const onConfirm = vi.fn().mockRejectedValue(new Error("network down"));
    renderWithI18n(
      <RevokeDeviceDialog
        device={makeDevice()}
        open
        onOpenChange={onOpenChange}
        onConfirm={onConfirm}
      />,
    );

    await user.click(screen.getByRole("button", { name: "REVOKE DEVICE" }));
    expect(await screen.findByText("Revoke failed: network down")).toBeInTheDocument();
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });

  it("renders nothing without a target device", () => {
    renderWithI18n(
      <RevokeDeviceDialog
        device={null}
        open
        onOpenChange={() => undefined}
        onConfirm={vi.fn()}
      />,
    );
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
});
