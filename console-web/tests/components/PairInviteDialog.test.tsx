import { beforeEach, describe, expect, it, vi } from "vitest";
import userEvent from "@testing-library/user-event";
import { screen, waitFor } from "@testing-library/react";
import { PairInviteDialog } from "../../src/components/PairInviteDialog";
import { installClipboard, makeCreatedInvite } from "./fixtures";
import { renderWithI18n } from "./testUtils";

describe("PairInviteDialog", () => {
  beforeEach(() => {
    installClipboard();
  });

  it("creates a custom endpoint Client invite and reveals the code once with a CLI command", async () => {
    const user = userEvent.setup();
    const writeText = installClipboard();
    const created = makeCreatedInvite({
      role: "client",
      endpoint_id: "chat@dev",
      label: "alice-laptop",
      code: "PAIR-CODE-123",
    });
    const onCreate = vi.fn().mockResolvedValue(created);
    renderWithI18n(
      <PairInviteDialog
        open
        onOpenChange={() => undefined}
        directorUrl="http://127.0.0.1:19480"
        endpoints={["echo@dev", "api@prod"]}
        onCreate={onCreate}
      />,
    );

    const endpointSelect = await screen.findByLabelText("ENDPOINT SOURCE");
    await waitFor(() => expect(endpointSelect).toHaveValue("echo@dev"));
    await user.selectOptions(
      endpointSelect,
      screen.getByRole("option", { name: "Custom endpoint…" }),
    );
    await user.type(screen.getByLabelText("CUSTOM ENDPOINT"), "chat@dev");
    await user.click(screen.getByRole("button", { name: "CLIENT · dials an endpoint" }));
    await user.type(screen.getByLabelText(/LABEL/), " alice-laptop ");
    await user.type(screen.getByLabelText(/TTL/), "60");
    await user.click(screen.getByRole("button", { name: "GENERATE ONE-TIME CODE" }));

    await waitFor(() =>
      expect(onCreate).toHaveBeenCalledWith({
        role: "client",
        endpoint_id: "chat@dev",
        label: "alice-laptop",
        ttl_secs: 60,
      }),
    );

    expect(await screen.findByText("PAIR-CODE-123")).toBeInTheDocument();
    expect(screen.getAllByText(/SHOWN ONCE/).length).toBeGreaterThan(0);
    const command =
      "fast-relay --director-url http://127.0.0.1:19480 pair redeem --code PAIR-CODE-123";
    expect(screen.getByText(command)).toBeInTheDocument();
    expect(screen.queryByText(/For Host invites/)).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "COPY CODE" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith("PAIR-CODE-123"));
    await user.click(screen.getByRole("button", { name: "COPY COMMAND" }));
    await waitFor(() => expect(writeText).toHaveBeenCalledWith(command));

    await user.click(screen.getByRole("button", { name: "CREATE ANOTHER" }));
    expect(
      screen.getByRole("button", { name: "GENERATE ONE-TIME CODE" }),
    ).toBeInTheDocument();
  });

  it("uses the first known endpoint and omits optional fields when blank", async () => {
    const user = userEvent.setup();
    const onCreate = vi.fn().mockResolvedValue(makeCreatedInvite());
    renderWithI18n(
      <PairInviteDialog
        open
        onOpenChange={() => undefined}
        directorUrl="http://director.test"
        endpoints={["echo@dev", "api@prod"]}
        onCreate={onCreate}
      />,
    );

    const endpointSelect = await screen.findByLabelText("ENDPOINT SOURCE");
    await waitFor(() => expect(endpointSelect).toHaveValue("echo@dev"));
    await user.type(screen.getByLabelText(/LABEL/), "laptop-1");
    await user.click(screen.getByRole("button", { name: "GENERATE ONE-TIME CODE" }));

    await waitFor(() =>
      expect(onCreate).toHaveBeenCalledWith({
        role: "host",
        endpoint_id: "echo@dev",
        label: "laptop-1",
      }),
    );
    expect(await screen.findByText("PAIR-CODE-123")).toBeInTheDocument();
    expect(screen.getByText(/For Host invites/)).toBeInTheDocument();
  });

  it("validates endpoint, label and TTL before calling the API", async () => {
    const user = userEvent.setup();
    const onCreate = vi.fn();
    renderWithI18n(
      <PairInviteDialog
        open
        onOpenChange={() => undefined}
        directorUrl="http://director.test"
        endpoints={[]}
        onCreate={onCreate}
      />,
    );

    const endpointInput = await screen.findByLabelText("CUSTOM ENDPOINT");
    const submit = screen.getByRole("button", { name: "GENERATE ONE-TIME CODE" });
    await user.click(submit);
    expect(await screen.findByText("Endpoint is required")).toBeInTheDocument();

    await user.type(endpointInput, "bad endpoint!");
    await user.click(submit);
    expect(
      await screen.findByText(
        "Endpoint may only contain letters, digits and . _ : @ - (max 128 chars)",
      ),
    ).toBeInTheDocument();

    await user.clear(endpointInput);
    await user.type(endpointInput, "echo@dev");
    await user.type(screen.getByLabelText(/TTL/), "0");
    await user.click(submit);
    expect(
      await screen.findByText("TTL must be an integer between 1 and 86400 seconds"),
    ).toBeInTheDocument();
    expect(onCreate).not.toHaveBeenCalled();
  });

  it("shows an inline error when invite creation fails", async () => {
    const user = userEvent.setup();
    const onCreate = vi.fn().mockRejectedValue(new Error("boom"));
    renderWithI18n(
      <PairInviteDialog
        open
        onOpenChange={() => undefined}
        directorUrl="http://director.test"
        endpoints={["echo@dev"]}
        onCreate={onCreate}
      />,
    );

    const endpointSelect = await screen.findByLabelText("ENDPOINT SOURCE");
    await waitFor(() => expect(endpointSelect).toHaveValue("echo@dev"));
    await user.click(screen.getByRole("button", { name: "GENERATE ONE-TIME CODE" }));

    expect(
      await screen.findByText("Could not create pairing invite: boom"),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "GENERATE ONE-TIME CODE" }),
    ).not.toBeDisabled();
  });
});
