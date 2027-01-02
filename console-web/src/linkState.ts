import type {
  AdminStatusResponse,
  CellView,
  DrainResponse,
  LeaseView,
  RouteView,
} from "./generated";

export interface LeaseViewCompatible extends LeaseView {
  /**
   * Optional exact per-lease active splice count supplied by newer Director
   * versions. When present it takes precedence over Cell-level estimates.
   */
  active_splices?: number | null;
  /** Optional exact liveness boolean supplied by newer Director versions. */
  live?: boolean | null;
  /** Alias accepted for forward compatibility with liveness fields. */
  liveness?: boolean | null;
  /** Optional revocation timestamp; revoked leases never represent a live splice. */
  revoked_at_unix_ms?: number | null;
}

export interface DrainResponseCompatible extends DrainResponse {
  active_splices?: number | null;
  stale_leases?: number | null;
  disconnected_leases?: number | null;
  active_leases?: number | null;
  total_leases?: number | null;
  lease_count?: number | null;
  existing_leases?: number | null;
  /** Optional lease snapshot included with a drain acknowledgement. */
  leases?: LeaseViewCompatible[] | null;
}

export type LeaseLinkBasis = "active_splices" | "live" | "cell_estimate";

export interface LeaseLinkInfo {
  cell: CellView | undefined;
  route: RouteView | undefined;
  hasRoute: boolean;
  active: boolean;
  /** True when activity came from an exact per-lease field. */
  exact: boolean;
  /** True when activity is only estimated from the Cell-level active_splices count. */
  estimated: boolean;
  basis: LeaseLinkBasis;
}

function finiteCount(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? value
    : undefined;
}

function exactLeaseActivity(
  lease: LeaseView,
): { active: boolean; basis: "active_splices" | "live" } | null {
  const compatible = lease as LeaseViewCompatible;
  if (
    typeof compatible.revoked_at_unix_ms === "number" &&
    Number.isFinite(compatible.revoked_at_unix_ms)
  ) {
    return { active: false, basis: "live" };
  }
  const activeSplices = finiteCount(compatible.active_splices);
  if (activeSplices !== undefined) {
    return { active: activeSplices > 0, basis: "active_splices" };
  }
  if (typeof compatible.live === "boolean") {
    return { active: compatible.live, basis: "live" };
  }
  if (typeof compatible.liveness === "boolean") {
    return { active: compatible.liveness, basis: "live" };
  }
  return null;
}

/**
 * A lease only represents a live splice while its Cell still reports running
 * splices (or a newer backend supplies exact per-lease activity) and the
 * endpoint is still routed to that same Cell. Unexpired leases can outlive a
 * drain/revocation route removal; those must stay visibly grey instead of
 * looking like active tunnels.
 *
 * Cell-level `active_splices` cannot distinguish a disconnected stale lease
 * from a live one when a Cell carries mixed traffic, so such results are
 * explicitly marked `estimated` for the UI to annotate.
 */
export function leaseLinkInfo(
  lease: LeaseView,
  cells: readonly CellView[],
  routes: readonly RouteView[],
): LeaseLinkInfo {
  const cell = cells.find((item) => item.cell_id === lease.cell_id);
  const route = routes.find(
    (item) =>
      item.endpoint_id === lease.endpoint_id && item.cell_id === lease.cell_id,
  );
  const hasRoute = route !== undefined;
  const exact = exactLeaseActivity(lease);
  if (exact) {
    return {
      cell,
      route,
      hasRoute,
      active: hasRoute && exact.active,
      exact: true,
      estimated: false,
      basis: exact.basis,
    };
  }
  return {
    cell,
    route,
    hasRoute,
    active: Boolean(cell && cell.active_splices > 0 && hasRoute),
    exact: false,
    estimated: true,
    basis: "cell_estimate",
  };
}

export function isLeaseActive(
  lease: LeaseView,
  status: AdminStatusResponse,
): boolean {
  return leaseLinkInfo(lease, status.cells, status.routes).active;
}

export interface EndpointLinkInfo {
  route: RouteView | undefined;
  hasRoute: boolean;
  leases: LeaseView[];
  activeLeases: LeaseView[];
  inactiveLeases: LeaseView[];
  active: boolean;
  stale: boolean;
  estimated: boolean;
}

export function endpointLinkInfo(
  endpointId: string,
  cellId: string,
  status: AdminStatusResponse,
): EndpointLinkInfo {
  const route = status.routes.find(
    (item) => item.endpoint_id === endpointId && item.cell_id === cellId,
  );
  const leases = (status.leases ?? []).filter(
    (lease) => lease.endpoint_id === endpointId && lease.cell_id === cellId,
  );
  const links = leases.map((lease) => ({
    lease,
    info: leaseLinkInfo(lease, status.cells, status.routes),
  }));
  const activeLeases = links
    .filter(({ info }) => info.active)
    .map(({ lease }) => lease);
  const inactiveLeases = links
    .filter(({ info }) => !info.active)
    .map(({ lease }) => lease);
  return {
    route,
    hasRoute: route !== undefined,
    leases,
    activeLeases,
    inactiveLeases,
    active: activeLeases.length > 0,
    stale: leases.length > 0 && activeLeases.length === 0,
    estimated: links.some(({ info }) => info.estimated),
  };
}

export interface CellLeaseSummary {
  cellId: string;
  /** Current Cell-reported active Splice count (or fresher drain response value). */
  activeSplices: number;
  /** Existing unexpired Lease count on this Cell. */
  leaseCount: number;
  /** Leases believed active, or supplied exactly by a newer DrainResponse. */
  activeLeases: number;
  /** Leases that are disconnected/stale rather than live Splices. */
  staleLeases: number;
  /** True when stale/active lease split is only a Cell-level estimate. */
  estimated: boolean;
}

/**
 * Summarizes a Cell's live Splice vs stored Lease counts. Exact values from a
 * newer `DrainResponse` and exact per-lease fields always take precedence over
 * the Cell-level fallback.
 */
export function cellLeaseSummary(
  status: AdminStatusResponse | null | undefined,
  cellId: string,
  response?: DrainResponse | DrainResponseCompatible | null,
): CellLeaseSummary {
  const compat = response as DrainResponseCompatible | null | undefined;
  const statusLeases = status?.leases ?? [];
  const responseLeases = Array.isArray(compat?.leases)
    ? compat.leases.filter((lease) => lease.cell_id === cellId)
    : undefined;
  const leases: readonly LeaseView[] =
    responseLeases ?? statusLeases.filter((lease) => lease.cell_id === cellId);
  const cells = status?.cells ?? [];
  const routes = status?.routes ?? [];
  const cell = cells.find((item) => item.cell_id === cellId);
  const links = leases.map((lease) => leaseLinkInfo(lease, cells, routes));
  const exactPerLease = links.length > 0 && links.every((link) => link.exact);

  const responseActiveSplices = finiteCount(compat?.active_splices);
  const responseLeaseCount =
    finiteCount(compat?.total_leases) ??
    finiteCount(compat?.lease_count) ??
    finiteCount(compat?.existing_leases) ??
    (responseLeases ? responseLeases.length : undefined);
  const responseActiveLeases = finiteCount(compat?.active_leases);
  const responseStaleLeases =
    finiteCount(compat?.stale_leases) ??
    finiteCount(compat?.disconnected_leases);

  const activeSplices = responseActiveSplices ?? cell?.active_splices ?? 0;
  const leaseCount = responseLeaseCount ?? leases.length;
  const derivedActiveLeases = links.filter((link) => link.active).length;
  const activeLeases = responseActiveLeases ?? derivedActiveLeases;
  const derivedStaleLeases = links.filter((link) => !link.active).length;
  let staleLeases: number;
  if (responseStaleLeases !== undefined) {
    staleLeases = responseStaleLeases;
  } else if (responseActiveLeases !== undefined) {
    staleLeases = Math.max(0, leaseCount - responseActiveLeases);
  } else {
    staleLeases = derivedStaleLeases;
  }

  const exactResponseCounts =
    responseStaleLeases !== undefined || responseActiveLeases !== undefined;
  const estimated = leaseCount > 0 && !exactPerLease && !exactResponseCounts;

  return {
    cellId,
    activeSplices,
    leaseCount,
    activeLeases,
    staleLeases,
    estimated,
  };
}
