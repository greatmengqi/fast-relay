import { describe, expect, it, vi } from "vitest";
import { screen } from "@testing-library/react";
import { DetailTables } from "../../src/components/DetailTables";
import type { LeaseView } from "../../src/generated";
import { renderWithI18n } from "./testUtils";

const leases: LeaseView[] = [
  {
    lease_id: "lease-splice-0001",
    kind: "splice",
    endpoint_id: "echo@dev",
    cell_id: "cell-1",
    subject: "client-1",
    epoch: 4,
    issued_at_unix_ms: Date.UTC(2026, 0, 2, 11, 0, 0),
    expires_at_unix_ms: Date.UTC(2026, 0, 2, 12, 0, 0),
  },
  {
    lease_id: "lease-host-0002",
    kind: "host_assign",
    endpoint_id: "echo@dev",
    cell_id: "cell-1",
    subject: "host-ticket",
    epoch: 4,
    issued_at_unix_ms: Date.UTC(2026, 0, 2, 11, 0, 0),
    expires_at_unix_ms: Date.UTC(2026, 0, 2, 12, 0, 0),
  },
];

describe("DetailTables lease kinds", () => {
  it("labels dialer splice leases separately from host assignment tickets", () => {
    renderWithI18n(
      <DetailTables
        panel="leases"
        cells={[]}
        routes={[]}
        leases={leases}
        allCells={[]}
        allRoutes={[]}
        nowUnixMs={Date.UTC(2026, 0, 2, 11, 30, 0)}
        selected={null}
        filters={{ cells: "", routes: "", leases: "" }}
        onFilterChange={vi.fn()}
        onSelect={vi.fn()}
        onDrain={vi.fn()}
        onUndrain={vi.fn()}
        onRevokeLease={vi.fn()}
        onRevokeEndpoint={vi.fn()}
      />,
    );

    expect(screen.getByText("SPLICE LEASE · dialer")).toBeInTheDocument();
    expect(screen.getByText("HOST TICKET · host_assign")).toBeInTheDocument();
  });
});
