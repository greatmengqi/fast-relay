import type { AdminStatusResponse, CellView, LeaseView, RouteView } from "./generated";

export interface LeaseLinkInfo {
  cell: CellView | undefined;
  route: RouteView | undefined;
  hasRoute: boolean;
  active: boolean;
}

/**
 * A lease only represents a live splice while its Cell still reports running
 * splices and the endpoint is still routed to that same Cell. Unexpired leases
 * can outlive a drain/revocation route removal; those must stay visibly grey
 * instead of looking like active tunnels.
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
  const active = Boolean(cell && cell.active_splices > 0 && hasRoute);
  return { cell, route, hasRoute, active };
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
  const activeLeases = leases.filter((lease) =>
    leaseLinkInfo(lease, status.cells, status.routes).active,
  );
  const inactiveLeases = leases.filter(
    (lease) => !leaseLinkInfo(lease, status.cells, status.routes).active,
  );
  return {
    route,
    hasRoute: route !== undefined,
    leases,
    activeLeases,
    inactiveLeases,
    active: activeLeases.length > 0,
    stale: leases.length > 0 && activeLeases.length === 0,
  };
}
