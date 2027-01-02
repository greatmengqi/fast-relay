import type {
  AdminStatusResponse,
  CellView,
  DrainResponse,
  LeaseView,
  RouteView,
} from "./generated";

export interface LeaseLinkInfo {
  cell: CellView | undefined;
  route: RouteView | undefined;
  hasRoute: boolean;
  /** Whether the lease is drawn as carrying a splice. */
  active: boolean;
  /**
   * Always true: the Director reports live splices per Cell, not per lease, so
   * which lease a splice runs under is inferred.
   */
  estimated: boolean;
}

/**
 * A lease is an admission the Director issued; it says nothing about whether
 * a splice is running under it. A lease is drawn as live when its endpoint is
 * still routed to the lease's Cell and that Cell reports at least one running
 * splice. A lease whose route moved away, or whose Cell is idle, stays grey.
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
  return {
    cell,
    route,
    hasRoute,
    active: hasRoute && cell !== undefined && cell.active_splices > 0,
    estimated: true,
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
  const activeLeases = leases.filter((lease) => isLeaseActive(lease, status));
  const inactiveLeases = leases.filter((lease) => !isLeaseActive(lease, status));
  return {
    route,
    hasRoute: route !== undefined,
    leases,
    activeLeases,
    inactiveLeases,
    active: activeLeases.length > 0,
    stale: leases.length > 0 && activeLeases.length === 0,
    estimated: leases.length > 0,
  };
}

export interface CellLeaseSummary {
  cellId: string;
  /** Splices the Cell is carrying right now. */
  activeSplices: number;
  /** Unexpired, unrevoked splice leases bound to the Cell. */
  leaseCount: number;
  /** Leases that can be backing a running splice: at most one per splice. */
  activeLeases: number;
  /** Leases beyond the number of running splices: issued, not in use. */
  staleLeases: number;
  /** True when the split between the two is inferred from the two counts. */
  estimated: boolean;
}

/**
 * Splices and leases of one Cell. A drain answer carries both counts as the
 * Director has them at that moment and is used when given; otherwise they come
 * from the last status poll.
 */
export function cellLeaseSummary(
  status: AdminStatusResponse | null | undefined,
  cellId: string,
  response?: DrainResponse | null,
): CellLeaseSummary {
  const cell = status?.cells.find((item) => item.cell_id === cellId);
  const listed = (status?.leases ?? []).filter(
    (lease) => lease.cell_id === cellId && lease.kind === "splice",
  ).length;
  const activeSplices = response?.active_splices ?? cell?.active_splices ?? 0;
  const leaseCount = response?.active_leases ?? listed;
  const activeLeases = Math.min(leaseCount, activeSplices);
  return {
    cellId,
    activeSplices,
    leaseCount,
    activeLeases,
    staleLeases: leaseCount - activeLeases,
    estimated: leaseCount > 0,
  };
}
