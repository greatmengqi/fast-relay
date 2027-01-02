import type { AdminStatusResponse, CellView, LeaseView, RouteView } from "./generated";
import { formatClock, formatCount, formatTtl } from "./format";
import type { MessageKey, MessageParams } from "./i18n";

export type EventKind = "system" | "cell" | "route" | "lease" | "action";
export type EventLevel = "info" | "ok" | "warn" | "danger";

export type EventCode =
  | "CELL_ONLINE"
  | "CELL_DRAIN"
  | "CELL_UNDRAIN"
  | "CELL_HEALTHY"
  | "CELL_UNHEALTHY"
  | "CELL_EPOCH"
  | "SPLICE_OPEN"
  | "SPLICE_CLOSE"
  | "CONTROLS_SYNC"
  | "HEARTBEAT"
  | "CELL_OFFLINE"
  | "ROUTE_ADD"
  | "ROUTE_MOVE"
  | "ROUTE_EPOCH"
  | "ROUTE_REMOVE"
  | "LEASE_ISSUED"
  | "LEASE_REVOKED"
  | "LEASE_EXPIRED"
  | "REVOCATION"
  | "SNAPSHOT"
  | "TELEMETRY"
  | "API_DRAIN"
  | "API_UNDRAIN"
  | "API_REVOKE"
  | "API_REVOKE_DEVICE"
  | "API_PAIR_INVITE"
  | "API_ERROR";

export interface LiveEvent {
  id: number;
  at: number;
  kind: EventKind;
  level: EventLevel;
  code: EventCode;
  target: string;
  detailKey: MessageKey;
  detailParams: MessageParams;
}

export type EventDraft = Omit<LiveEvent, "id">;

export interface DiffState {
  lastHeartbeatLogged: Map<string, number>;
}

export function createDiffState(): DiffState {
  return { lastHeartbeatLogged: new Map() };
}

function cellMap(cells: CellView[]): Map<string, CellView> {
  return new Map(cells.map((cell) => [cell.cell_id, cell]));
}

function routeMap(routes: RouteView[]): Map<string, RouteView> {
  return new Map(routes.map((route) => [route.endpoint_id, route]));
}

function leaseMap(leases: LeaseView[]): Map<string, LeaseView> {
  return new Map(leases.map((lease) => [lease.lease_id, lease]));
}

function cellOnlineEvent(cell: CellView, now: number): EventDraft {
  return {
    at: now,
    kind: "cell",
    level: "ok",
    code: "CELL_ONLINE",
    target: cell.cell_id,
    detailKey: "event.detail.cellOnline",
    detailParams: {
      url: cell.advertise_url,
      capacity: cell.capacity,
      epoch: cell.epoch,
      controls: cell.endpoints.length,
    },
  };
}

function routeAddEvent(route: RouteView, now: number): EventDraft {
  return {
    at: now,
    kind: "route",
    level: "ok",
    code: "ROUTE_ADD",
    target: route.endpoint_id,
    detailKey: "event.detail.routeAdd",
    detailParams: { cell: route.cell_id, epoch: route.epoch },
  };
}

function leaseIssuedEvent(
  lease: LeaseView,
  serverTimeUnixMs: number,
  now: number,
): EventDraft {
  return {
    at: now,
    kind: "lease",
    level: "ok",
    code: "LEASE_ISSUED",
    target: lease.lease_id,
    detailKey: "event.detail.leaseIssued",
    detailParams: {
      endpoint: lease.endpoint_id,
      cell: lease.cell_id,
      subject: lease.subject,
      ttl: formatTtl(lease.expires_at_unix_ms, serverTimeUnixMs),
    },
  };
}

function diffCells(
  prev: AdminStatusResponse,
  next: AdminStatusResponse,
  now: number,
  state: DiffState,
  emit: (event: EventDraft) => void,
): void {
  const previous = cellMap(prev.cells);
  const current = cellMap(next.cells);
  for (const cell of next.cells) {
    const before = previous.get(cell.cell_id);
    if (!before) {
      emit(cellOnlineEvent(cell, now));
      continue;
    }
    if (!before.draining && cell.draining) {
      emit({
        at: now,
        kind: "cell",
        level: "warn",
        code: "CELL_DRAIN",
        target: cell.cell_id,
        detailKey: "event.detail.cellDrain",
        detailParams: {
          activeSplices: cell.active_splices,
          capacity: cell.capacity,
        },
      });
    }
    if (before.draining && !cell.draining) {
      emit({
        at: now,
        kind: "cell",
        level: "ok",
        code: "CELL_UNDRAIN",
        target: cell.cell_id,
        detailKey: "event.detail.cellUndrain",
        detailParams: {},
      });
    }
    if (before.healthy !== cell.healthy) {
      emit({
        at: now,
        kind: "cell",
        level: cell.healthy ? "ok" : "danger",
        code: cell.healthy ? "CELL_HEALTHY" : "CELL_UNHEALTHY",
        target: cell.cell_id,
        detailKey: cell.healthy
          ? "event.detail.cellHealthy"
          : "event.detail.cellUnhealthy",
        detailParams: {},
      });
    }
    if (before.epoch !== cell.epoch) {
      emit({
        at: now,
        kind: "cell",
        level: "warn",
        code: "CELL_EPOCH",
        target: cell.cell_id,
        detailKey: "event.detail.cellEpoch",
        detailParams: { from: before.epoch, to: cell.epoch },
      });
    }
    if (before.active_splices !== cell.active_splices) {
      const delta = cell.active_splices - before.active_splices;
      emit({
        at: now,
        kind: "cell",
        level: delta > 0 ? "ok" : "info",
        code: delta > 0 ? "SPLICE_OPEN" : "SPLICE_CLOSE",
        target: cell.cell_id,
        detailKey: "event.detail.spliceChanged",
        detailParams: {
          from: before.active_splices,
          to: cell.active_splices,
          endpoints: cell.endpoints.length,
        },
      });
    }
    const endpointsChanged =
      cell.endpoints.length !== before.endpoints.length ||
      cell.endpoints.some((endpoint, index) => endpoint !== before.endpoints[index]);
    if (endpointsChanged) {
      emit({
        at: now,
        kind: "cell",
        level: "info",
        code: "CONTROLS_SYNC",
        target: cell.cell_id,
        detailKey: "event.detail.controlsSync",
        detailParams: {
          count: cell.endpoints.length,
          list: cell.endpoints.length > 0 ? ` · ${cell.endpoints.join(", ")}` : "",
        },
      });
    }
    if (before.last_heartbeat_unix_ms !== cell.last_heartbeat_unix_ms) {
      const lastLogged = state.lastHeartbeatLogged.get(cell.cell_id) ?? 0;
      if (now - lastLogged >= 2400) {
        state.lastHeartbeatLogged.set(cell.cell_id, now);
        const delta = Math.max(0, cell.last_heartbeat_unix_ms - before.last_heartbeat_unix_ms);
        emit({
          at: now,
          kind: "cell",
          level: "info",
          code: "HEARTBEAT",
          target: cell.cell_id,
          detailKey: "event.detail.heartbeat",
          detailParams: {
            delta,
            active: cell.active_splices,
            capacity: cell.capacity,
            clock: formatClock(cell.last_heartbeat_unix_ms),
          },
        });
      }
    }
  }
  for (const cell of prev.cells) {
    if (!current.has(cell.cell_id)) {
      emit({
        at: now,
        kind: "cell",
        level: "danger",
        code: "CELL_OFFLINE",
        target: cell.cell_id,
        detailKey: "event.detail.cellOffline",
        detailParams: { controls: cell.endpoints.length },
      });
    }
  }
}

function diffRoutes(
  prev: AdminStatusResponse,
  next: AdminStatusResponse,
  now: number,
  emit: (event: EventDraft) => void,
): void {
  const previous = routeMap(prev.routes);
  const current = routeMap(next.routes);
  for (const route of next.routes) {
    const before = previous.get(route.endpoint_id);
    if (!before) {
      emit(routeAddEvent(route, now));
    } else if (before.cell_id !== route.cell_id) {
      emit({
        at: now,
        kind: "route",
        level: "warn",
        code: "ROUTE_MOVE",
        target: route.endpoint_id,
        detailKey: "event.detail.routeMove",
        detailParams: {
          fromCell: before.cell_id,
          toCell: route.cell_id,
          fromEpoch: before.epoch,
          toEpoch: route.epoch,
        },
      });
    } else if (before.epoch !== route.epoch) {
      emit({
        at: now,
        kind: "route",
        level: "info",
        code: "ROUTE_EPOCH",
        target: route.endpoint_id,
        detailKey: "event.detail.routeEpoch",
        detailParams: {
          from: before.epoch,
          to: route.epoch,
          cell: route.cell_id,
        },
      });
    }
  }
  for (const route of prev.routes) {
    if (!current.has(route.endpoint_id)) {
      emit({
        at: now,
        kind: "route",
        level: "warn",
        code: "ROUTE_REMOVE",
        target: route.endpoint_id,
        detailKey: "event.detail.routeRemove",
        detailParams: { cell: route.cell_id, epoch: route.epoch },
      });
    }
  }
}

function diffLeases(
  prev: AdminStatusResponse,
  next: AdminStatusResponse,
  now: number,
  emit: (event: EventDraft) => void,
): void {
  const previous = leaseMap(prev.leases ?? []);
  const current = leaseMap(next.leases ?? []);
  let removed = 0;
  for (const lease of next.leases ?? []) {
    if (previous.has(lease.lease_id)) {
      continue;
    }
    emit(leaseIssuedEvent(lease, next.server_time_unix_ms, now));
  }
  for (const lease of prev.leases ?? []) {
    if (current.has(lease.lease_id)) {
      continue;
    }
    removed += 1;
    const revoked = next.revocations_total > prev.revocations_total;
    emit({
      at: now,
      kind: "lease",
      level: "danger",
      code: revoked ? "LEASE_REVOKED" : "LEASE_EXPIRED",
      target: lease.lease_id,
      detailKey: revoked ? "event.detail.leaseRevoked" : "event.detail.leaseExpired",
      detailParams: revoked
        ? {
            endpoint: lease.endpoint_id,
            cell: lease.cell_id,
            subject: lease.subject,
            from: prev.revocations_total,
            to: next.revocations_total,
          }
        : {
            endpoint: lease.endpoint_id,
            cell: lease.cell_id,
            subject: lease.subject,
          },
    });
  }
  if (removed === 0 && next.revocations_total > prev.revocations_total) {
    emit({
      at: now,
      kind: "lease",
      level: "danger",
      code: "REVOCATION",
      target: "director",
      detailKey: "event.detail.revocation",
      detailParams: {
        from: prev.revocations_total,
        to: next.revocations_total,
      },
    });
  }
}

export function diffStatus(
  prev: AdminStatusResponse | null,
  next: AdminStatusResponse,
  now: number,
  state: DiffState,
): EventDraft[] {
  const events: EventDraft[] = [];
  const emit = (event: EventDraft) => events.push(event);
  if (!prev) {
    const leases = next.leases ?? [];
    emit({
      at: now,
      kind: "system",
      level: "info",
      code: "SNAPSHOT",
      target: "director",
      detailKey: "event.detail.snapshot",
      detailParams: {
        role: next.role,
        version: next.version,
        cells: next.cells.length,
        routes: next.routes.length,
        leases: leases.length,
        revocations: next.revocations_total,
      },
    });
    for (const cell of next.cells) {
      emit({
        ...cellOnlineEvent(cell, now),
        level: cell.healthy ? "ok" : "danger",
      });
    }
    for (const route of next.routes) {
      emit({
        ...routeAddEvent(route, now),
        level: "info",
      });
    }
    for (const lease of leases) {
      emit(leaseIssuedEvent(lease, next.server_time_unix_ms, now));
    }
    for (const cell of next.cells) {
      state.lastHeartbeatLogged.set(cell.cell_id, now);
    }
    emit({
      at: now,
      kind: "system",
      level: "info",
      code: "TELEMETRY",
      target: "director",
      detailKey: "event.detail.telemetry",
      detailParams: {
        active: formatCount(next.active_leases),
        records: formatCount(leases.length),
      },
    });
    return events;
  }
  diffCells(prev, next, now, state, emit);
  diffRoutes(prev, next, now, emit);
  diffLeases(prev, next, now, emit);
  return events;
}
