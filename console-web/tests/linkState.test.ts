import assert from "node:assert/strict";
import test from "node:test";
import {
  cellLeaseSummary,
  endpointLinkInfo,
  isLeaseActive,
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
    ...overrides,
  };
}

function route(endpointId, cellId = "cell-1") {
  return { endpoint_id: endpointId, cell_id: cellId, epoch: 1 };
}

function lease(leaseId, endpointId, overrides = {}) {
  return {
    lease_id: leaseId,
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
    cell_epoch: 1,
    server_time_unix_ms: 1000,
    config_fingerprint: "test",
    cells: [cell()],
    routes: [route("ep-a"), route("ep-b")],
    leases: [],
    active_leases: 0,
    revocations_total: 0,
    ...overrides,
  };
}

test("mixed Cell with exact per-lease fields distinguishes live splice from disconnected stale lease", () => {
  const live = lease("lease-live", "ep-a", { active_splices: 1 });
  const stale = lease("lease-stale", "ep-b", { live: false });
  const cells = [cell({ active_splices: 1 })];
  const routes = [route("ep-a"), route("ep-b")];

  const liveInfo = leaseLinkInfo(live, cells, routes);
  const staleInfo = leaseLinkInfo(stale, cells, routes);
  assert.equal(liveInfo.active, true);
  assert.equal(liveInfo.exact, true);
  assert.equal(liveInfo.estimated, false);
  assert.equal(liveInfo.basis, "active_splices");
  assert.equal(staleInfo.active, false);
  assert.equal(staleInfo.exact, true);
  assert.equal(staleInfo.estimated, false);
  assert.equal(staleInfo.basis, "live");
  assert.notEqual(liveInfo.active, staleInfo.active);
});

test("per-lease exact fields take precedence over Cell active_splices aggregate", () => {
  const cells = [cell({ active_splices: 5 })];
  const routes = [route("ep-a"), route("ep-b")];
  const liveViaExact = lease("lease-live", "ep-a", { live: true });
  const staleInBusyCell = lease("lease-stale", "ep-b", { active_splices: 0 });
  const bothFields = lease("lease-both", "ep-b", {
    active_splices: 0,
    live: true,
  });

  assert.equal(leaseLinkInfo(liveViaExact, cells, routes).active, true);
  assert.equal(leaseLinkInfo(staleInBusyCell, cells, routes).active, false);
  const both = leaseLinkInfo(bothFields, cells, routes);
  assert.equal(both.active, false);
  assert.equal(both.basis, "active_splices");

  const idleCell = [cell({ active_splices: 0 })];
  const liveOnIdleCell = leaseLinkInfo(liveViaExact, idleCell, routes);
  assert.equal(liveOnIdleCell.active, true);
  assert.equal(liveOnIdleCell.exact, true);
});

test("route removal keeps a lease inactive even when an exact liveness field is true", () => {
  const cells = [cell({ active_splices: 3 })];
  const routes = [route("ep-a")];
  const stale = lease("lease-stale", "ep-b", { live: true });
  const info = leaseLinkInfo(stale, cells, routes);
  assert.equal(info.hasRoute, false);
  assert.equal(info.active, false);
  assert.equal(info.exact, true);
  assert.equal(isLeaseActive(stale, status({ cells, routes, leases: [stale] })), false);
});

test("Cell-level fallback is explicitly marked estimated and still avoids route-removed active labels", () => {
  const cells = [cell({ active_splices: 1, draining: true })];
  const routes = [route("ep-a")];
  const estimatedActive = lease("lease-a", "ep-a");
  const routeRemovedStale = lease("lease-b", "ep-b");

  const activeInfo = leaseLinkInfo(estimatedActive, cells, routes);
  assert.equal(activeInfo.active, true);
  assert.equal(activeInfo.exact, false);
  assert.equal(activeInfo.estimated, true);
  assert.equal(activeInfo.basis, "cell_estimate");

  const staleInfo = leaseLinkInfo(routeRemovedStale, cells, routes);
  assert.equal(staleInfo.active, false);
  assert.equal(staleInfo.estimated, true);
  assert.equal(staleInfo.hasRoute, false);
});

test("endpointLinkInfo uses exact per-lease precedence and reports estimate status", () => {
  const cells = [cell({ active_splices: 1 })];
  const routes = [route("ep-a")];
  const exactStatus = status({
    cells,
    routes,
    leases: [
      lease("lease-a", "ep-a", { active_splices: 1 }),
      lease("lease-a2", "ep-a", { live: false }),
    ],
  });
  const exactEndpoint = endpointLinkInfo("ep-a", "cell-1", exactStatus);
  assert.equal(exactEndpoint.activeLeases.length, 1);
  assert.equal(exactEndpoint.inactiveLeases.length, 1);
  assert.equal(exactEndpoint.active, true);
  assert.equal(exactEndpoint.estimated, false);

  const estimatedStatus = status({
    cells,
    routes,
    leases: [lease("lease-a", "ep-a"), lease("lease-b", "ep-b")],
  });
  const estimatedEndpoint = endpointLinkInfo("ep-a", "cell-1", estimatedStatus);
  assert.equal(estimatedEndpoint.estimated, true);
});

test("cellLeaseSummary derives active splice, stored lease, and stale lease counts from mixed state", () => {
  const mixedStatus = status({
    cells: [cell({ active_splices: 1, draining: true })],
    routes: [route("ep-a")],
    leases: [
      lease("lease-a", "ep-a"),
      lease("lease-b", "ep-b"),
    ],
  });
  const summary = cellLeaseSummary(mixedStatus, "cell-1");
  assert.deepEqual(summary, {
    cellId: "cell-1",
    activeSplices: 1,
    leaseCount: 2,
    activeLeases: 1,
    staleLeases: 1,
    estimated: true,
  });

  const exactStatus = status({
    cells: [cell({ active_splices: 1, draining: true })],
    routes: [route("ep-a"), route("ep-b")],
    leases: [
      lease("lease-a", "ep-a", { active_splices: 1 }),
      lease("lease-b", "ep-b", { active_splices: 0 }),
    ],
  });
  const exactSummary = cellLeaseSummary(exactStatus, "cell-1");
  assert.equal(exactSummary.activeSplices, 1);
  assert.equal(exactSummary.leaseCount, 2);
  assert.equal(exactSummary.activeLeases, 1);
  assert.equal(exactSummary.staleLeases, 1);
  assert.equal(exactSummary.estimated, false);
});

test("cellLeaseSummary prefers exact DrainResponse fields and optional lease snapshots", () => {
  const baseStatus = status({
    cells: [cell({ active_splices: 1 })],
    leases: [lease("lease-a", "ep-a")],
  });
  const response = {
    cell_id: "cell-1",
    draining: true,
    notified_cell: true,
    active_splices: 3,
    lease_count: 7,
    stale_leases: 4,
  };
  const summary = cellLeaseSummary(baseStatus, "cell-1", response);
  assert.deepEqual(summary, {
    cellId: "cell-1",
    activeSplices: 3,
    leaseCount: 7,
    activeLeases: 1,
    staleLeases: 4,
    estimated: false,
  });

  const activeLeasesOnly = {
    cell_id: "cell-1",
    draining: true,
    notified_cell: true,
    active_splices: 2,
    total_leases: 6,
    active_leases: 2,
  };
  const derived = cellLeaseSummary(baseStatus, "cell-1", activeLeasesOnly);
  assert.equal(derived.activeSplices, 2);
  assert.equal(derived.leaseCount, 6);
  assert.equal(derived.staleLeases, 4);
  assert.equal(derived.estimated, false);

  const snapshotResponse = {
    cell_id: "cell-1",
    draining: true,
    notified_cell: true,
    active_splices: 1,
    total_leases: 2,
    leases: [
      lease("lease-a", "ep-a", { live: true }),
      lease("lease-b", "ep-b", { live: false }),
    ],
  };
  const snapshotSummary = cellLeaseSummary(baseStatus, "cell-1", snapshotResponse);
  assert.equal(snapshotSummary.activeSplices, 1);
  assert.equal(snapshotSummary.leaseCount, 2);
  assert.equal(snapshotSummary.activeLeases, 1);
  assert.equal(snapshotSummary.staleLeases, 1);
  assert.equal(snapshotSummary.estimated, false);
});
