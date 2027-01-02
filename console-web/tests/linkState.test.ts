import assert from "node:assert/strict";
import test from "node:test";
import {
  cellConnections,
  cellLeaseSummary,
  dialerLeases,
  endpointLinkInfo,
  isDialerLease,
  isLeaseActive,
  leaseHolder,
  leaseLinkInfo,
} from "../src/linkState.ts";

function cell(overrides = {}) {
  return {
    cell_id: "cell-1",
    advertise_url: "ws://127.0.0.1:9001",
    internal_url: "http://127.0.0.1:9101",
    capacity: 1024,
    active_splices: 1,
    epoch: 1,
    draining: false,
    healthy: true,
    last_heartbeat_unix_ms: 1,
    endpoints: ["ep-a", "ep-b"],
    ready: true,
    admission_state: "general",
    assigned_routes: 2,
    max_hosts: 1000,
    ...overrides,
  };
}

function route(endpointId, cellId = "cell-1") {
  return { endpoint_id: endpointId, cell_id: cellId, epoch: 1, seat_state: "active" };
}

function lease(leaseId, endpointId, overrides = {}) {
  return {
    lease_id: leaseId,
    kind: "splice",
    endpoint_id: endpointId,
    cell_id: "cell-1",
    subject: "client",
    epoch: 1,
    issued_at_unix_ms: 1,
    expires_at_unix_ms: 9_999_999_999_999,
    ...overrides,
  };
}

function status(overrides = {}) {
  return {
    role: "director",
    version: "0.1.0",
    server_time_unix_ms: 1000,
    cells: [cell()],
    routes: [route("ep-a"), route("ep-b")],
    leases: [],
    active_leases: 0,
    active_host_tickets: 0,
    revocations_total: 0,
    admission: {
      generation: 0,
      membership_sha256: "",
      membership: { existing_only: [], migration_only: [], general: ["cell-1"] },
    },
    ...overrides,
  };
}

function drainResponse(overrides = {}) {
  return {
    cell_id: "cell-1",
    draining: true,
    notified_cell: true,
    active_splices: 0,
    active_leases: 0,
    ...overrides,
  };
}

test("a lease is drawn live only while its endpoint is routed to its Cell and the Cell carries splices", () => {
  const routed = lease("lease-routed", "ep-a");
  const snapshot = status({ leases: [routed] });
  const info = leaseLinkInfo(routed, snapshot.cells, snapshot.routes);
  assert.equal(info.active, true);
  assert.equal(info.hasRoute, true);
  assert.equal(info.cell?.cell_id, "cell-1");
  assert.equal(isLeaseActive(routed, snapshot), true);
  // The Director reports splices per Cell, so the result is always marked as inferred.
  assert.equal(info.estimated, true);
});

test("a lease whose route moved away, or whose Cell is idle or unknown, stays grey", () => {
  const moved = lease("lease-moved", "ep-a");
  const elsewhere = status({ routes: [route("ep-a", "cell-2")], leases: [moved] });
  const movedInfo = leaseLinkInfo(moved, elsewhere.cells, elsewhere.routes);
  assert.equal(movedInfo.hasRoute, false);
  assert.equal(movedInfo.active, false);

  const idle = status({ cells: [cell({ active_splices: 0 })], leases: [moved] });
  assert.equal(isLeaseActive(moved, idle), false);

  const unknownCell = lease("lease-orphan", "ep-a", { cell_id: "cell-gone" });
  const orphanInfo = leaseLinkInfo(unknownCell, idle.cells, idle.routes);
  assert.equal(orphanInfo.cell, undefined);
  assert.equal(orphanInfo.active, false);
});

test("an endpoint link is live when one of its leases is, and stale when it only has grey ones", () => {
  const first = lease("lease-1", "ep-a");
  const second = lease("lease-2", "ep-a");
  const other = lease("lease-3", "ep-b");
  const live = endpointLinkInfo("ep-a", "cell-1", status({ leases: [first, second, other] }));
  assert.equal(live.leases.length, 2);
  assert.equal(live.activeLeases.length, 2);
  assert.equal(live.active, true);
  assert.equal(live.stale, false);
  assert.equal(live.estimated, true);

  const idle = endpointLinkInfo(
    "ep-a",
    "cell-1",
    status({ cells: [cell({ active_splices: 0 })], leases: [first] }),
  );
  assert.equal(idle.active, false);
  assert.equal(idle.stale, true);
  assert.equal(idle.inactiveLeases.length, 1);

  const none = endpointLinkInfo("ep-a", "cell-1", status());
  assert.equal(none.hasRoute, true);
  assert.equal(none.active, false);
  assert.equal(none.stale, false);
  assert.equal(none.estimated, false);
});

test("a splice lease belongs to a dialer and a host_assign ticket to the host", () => {
  assert.equal(leaseHolder("splice"), "dialer");
  assert.equal(leaseHolder("host_assign"), "host");
  assert.equal(isDialerLease(lease("lease-1", "ep-a")), true);
  assert.equal(isDialerLease(lease("ticket-1", "ep-a", { kind: "host_assign" })), false);
  // The kind decides, not what the subject happens to be called.
  assert.equal(isDialerLease(lease("lease-2", "ep-a", { subject: "host-ep-a" })), true);
  assert.equal(
    isDialerLease(lease("ticket-2", "ep-a", { kind: "host_assign", subject: "client-ep-a" })),
    false,
  );
});

test("the dialer column lists splice leases only, never a host's control ticket", () => {
  // The shape seen in the stress test: every endpoint has dialers and its host's long-lived ticket.
  const ticket = lease("ticket-ep-05", "ep-05", {
    kind: "host_assign",
    subject: "host-ep-05",
    expires_at_unix_ms: 1000 + 35 * 60_000,
  });
  const snapshot = status({
    cells: [cell({ endpoints: ["ep-01", "ep-05"] })],
    routes: [route("ep-01"), route("ep-05")],
    leases: [
      lease("lease-c", "ep-05", { subject: "client-ep-05" }),
      ticket,
      lease("lease-a", "ep-01", { subject: "client-ep-01" }),
      lease("ticket-ep-01", "ep-01", { kind: "host_assign", subject: "host-ep-01" }),
      lease("lease-b", "ep-05", { subject: "client-ep-05" }),
      lease("lease-elsewhere", "ep-05", { cell_id: "cell-2", subject: "client-ep-05" }),
    ],
  });

  const connections = cellConnections(snapshot, "cell-1");
  assert.deepEqual(
    connections.dialers.map((item) => item.lease_id),
    ["lease-a", "lease-b", "lease-c"],
  );
  assert.ok(connections.dialers.every((item) => item.kind === "splice"));
  assert.ok(!connections.dialers.some((item) => item.subject.startsWith("host-")));
  assert.deepEqual(connections.endpointIds, ["ep-01", "ep-05"]);

  assert.deepEqual(
    dialerLeases(snapshot.leases).map((item) => item.lease_id),
    ["lease-c", "lease-a", "lease-b", "lease-elsewhere"],
  );
});

test("a host ticket still places its endpoint on the host side of the Cell", () => {
  // No route and no seat listed yet: the ticket alone ties the endpoint to the Cell.
  const snapshot = status({
    cells: [cell({ endpoints: [] })],
    routes: [],
    leases: [lease("ticket-new", "ep-new", { kind: "host_assign", subject: "host-ep-new" })],
  });
  const connections = cellConnections(snapshot, "cell-1");
  assert.deepEqual(connections.endpointIds, ["ep-new"]);
  assert.deepEqual(connections.dialers, []);
  // A Cell the status does not know has neither side.
  assert.deepEqual(cellConnections(snapshot, "cell-gone"), { endpointIds: [], dialers: [] });
});

test("a host's own ticket does not make its endpoint look dialed", () => {
  const ticket = lease("ticket-1", "ep-a", { kind: "host_assign", subject: "host-ep-a" });
  const onlyTicket = endpointLinkInfo("ep-a", "cell-1", status({ leases: [ticket] }));
  assert.deepEqual(onlyTicket.leases, []);
  assert.equal(onlyTicket.active, false);
  assert.equal(onlyTicket.stale, false);
  assert.equal(onlyTicket.estimated, false);

  const dialed = endpointLinkInfo(
    "ep-a",
    "cell-1",
    status({ leases: [ticket, lease("lease-1", "ep-a")] }),
  );
  assert.deepEqual(
    dialed.leases.map((item) => item.lease_id),
    ["lease-1"],
  );
  assert.equal(dialed.active, true);
});

test("a Cell summary counts splice leases only and never more live leases than running splices", () => {
  const snapshot = status({
    cells: [cell({ active_splices: 2 })],
    leases: [
      lease("lease-1", "ep-a"),
      lease("lease-2", "ep-a"),
      lease("lease-3", "ep-b"),
      lease("ticket-1", "ep-a", { kind: "host_assign" }),
      lease("lease-other-cell", "ep-a", { cell_id: "cell-2" }),
    ],
  });
  const summary = cellLeaseSummary(snapshot, "cell-1");
  assert.deepEqual(summary, {
    cellId: "cell-1",
    activeSplices: 2,
    leaseCount: 3,
    activeLeases: 2,
    staleLeases: 1,
    estimated: true,
  });
});

test("a drain answer replaces the polled counts with the Director's own", () => {
  const snapshot = status({
    cells: [cell({ active_splices: 5 })],
    leases: [lease("lease-1", "ep-a"), lease("lease-2", "ep-a")],
  });
  const summary = cellLeaseSummary(
    snapshot,
    "cell-1",
    drainResponse({ active_splices: 1, active_leases: 4 }),
  );
  assert.equal(summary.activeSplices, 1);
  assert.equal(summary.leaseCount, 4);
  assert.equal(summary.activeLeases, 1);
  assert.equal(summary.staleLeases, 3);
});

test("a drained idle Cell shows nothing left to wait for", () => {
  const summary = cellLeaseSummary(status(), "cell-1", drainResponse());
  assert.deepEqual(summary, {
    cellId: "cell-1",
    activeSplices: 0,
    leaseCount: 0,
    activeLeases: 0,
    staleLeases: 0,
    estimated: false,
  });
  // Before any status arrived there is nothing to summarize either.
  assert.equal(cellLeaseSummary(null, "cell-1").leaseCount, 0);
  assert.equal(cellLeaseSummary(undefined, "cell-unknown").activeSplices, 0);
});
