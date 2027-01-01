import type { AdminStatusResponse, CellView, LeaseView, RouteView } from "./generated";
import { formatClock, formatCount, formatTtl } from "./format";

export type EventKind = "system" | "cell" | "route" | "lease" | "action";
export type EventLevel = "info" | "ok" | "warn" | "danger";

export interface LiveEvent {
  id: number;
  at: number;
  kind: EventKind;
  level: EventLevel;
  code: string;
  target: string;
  detail: string;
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
      emit({
        at: now,
        kind: "cell",
        level: "ok",
        code: "CELL ONLINE",
        target: cell.cell_id,
        detail: `${cell.advertise_url} · capacity ${cell.capacity} · epoch ${cell.epoch} · ${cell.endpoints.length} controls`,
      });
      continue;
    }
    if (!before.draining && cell.draining) {
      emit({
        at: now,
        kind: "cell",
        level: "warn",
        code: "CELL DRAIN",
        target: cell.cell_id,
        detail: `draining accepted · ${cell.active_splices} active splices · capacity ${cell.capacity}`,
      });
    }
    if (before.draining && !cell.draining) {
      emit({
        at: now,
        kind: "cell",
        level: "ok",
        code: "CELL UNDRAIN",
        target: cell.cell_id,
        detail: "cell returned to active rotation",
      });
    }
    if (before.healthy !== cell.healthy) {
      emit({
        at: now,
        kind: "cell",
        level: cell.healthy ? "ok" : "danger",
        code: cell.healthy ? "CELL HEALTHY" : "CELL UNHEALTHY",
        target: cell.cell_id,
        detail: cell.healthy ? "heartbeat window restored" : "heartbeat timeout exceeded",
      });
    }
    if (before.epoch !== cell.epoch) {
      emit({
        at: now,
        kind: "cell",
        level: "warn",
        code: "CELL EPOCH",
        target: cell.cell_id,
        detail: `epoch ${before.epoch} → ${cell.epoch}`,
      });
    }
    if (before.active_splices !== cell.active_splices) {
      const delta = cell.active_splices - before.active_splices;
      emit({
        at: now,
        kind: "cell",
        level: delta > 0 ? "ok" : "info",
        code: delta > 0 ? "SPLICE OPEN" : "SPLICE CLOSE",
        target: cell.cell_id,
        detail: `active splices ${before.active_splices} → ${cell.active_splices} · ${cell.endpoints.length} endpoints`,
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
        code: "CONTROLS SYNC",
        target: cell.cell_id,
        detail: `${cell.endpoints.length} controls registered${cell.endpoints.length > 0 ? ` · ${cell.endpoints.join(", ")}` : ""}`,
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
          detail: `hb +${delta}ms · ${cell.active_splices}/${cell.capacity} splices · beat ${formatClock(cell.last_heartbeat_unix_ms)}`,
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
        code: "CELL OFFLINE",
        target: cell.cell_id,
        detail: `removed from Director routing · ${cell.endpoints.length} controls lost`,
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
      emit({
        at: now,
        kind: "route",
        level: "ok",
        code: "ROUTE ADD",
        target: route.endpoint_id,
        detail: `→ ${route.cell_id} · epoch ${route.epoch}`,
      });
    } else if (before.cell_id !== route.cell_id) {
      emit({
        at: now,
        kind: "route",
        level: "warn",
        code: "ROUTE MOVE",
        target: route.endpoint_id,
        detail: `${before.cell_id} → ${route.cell_id} · epoch ${before.epoch} → ${route.epoch}`,
      });
    } else if (before.epoch !== route.epoch) {
      emit({
        at: now,
        kind: "route",
        level: "info",
        code: "ROUTE EPOCH",
        target: route.endpoint_id,
        detail: `epoch ${before.epoch} → ${route.epoch} · cell ${route.cell_id}`,
      });
    }
  }
  for (const route of prev.routes) {
    if (!current.has(route.endpoint_id)) {
      emit({
        at: now,
        kind: "route",
        level: "warn",
        code: "ROUTE REMOVE",
        target: route.endpoint_id,
        detail: `was routed to ${route.cell_id} · epoch ${route.epoch}`,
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
    emit({
      at: now,
      kind: "lease",
      level: "ok",
      code: "LEASE ISSUED",
      target: lease.lease_id,
      detail: `${lease.endpoint_id} → ${lease.cell_id} · ${lease.subject} · ttl ${formatTtl(lease.expires_at_unix_ms, next.server_time_unix_ms)}`,
    });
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
      code: revoked ? "LEASE REVOKED" : "LEASE EXPIRED",
      target: lease.lease_id,
      detail: revoked
        ? `${lease.endpoint_id} → ${lease.cell_id} · ${lease.subject} · kicked · revocations ${prev.revocations_total} → ${next.revocations_total}`
        : `${lease.endpoint_id} → ${lease.cell_id} · ${lease.subject} · ttl elapsed`,
    });
  }
  if (removed === 0 && next.revocations_total > prev.revocations_total) {
    emit({
      at: now,
      kind: "lease",
      level: "danger",
      code: "REVOCATION",
      target: "director",
      detail: `revocations_total ${prev.revocations_total} → ${next.revocations_total}`,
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
      detail: `${next.role} v${next.version} · ${next.cells.length} cells · ${next.routes.length} routes · ${leases.length} active leases · ${next.revocations_total} revocations`,
    });
    for (const cell of next.cells) {
      emit({
        at: now,
        kind: "cell",
        level: cell.healthy ? "ok" : "danger",
        code: "CELL ONLINE",
        target: cell.cell_id,
        detail: `${cell.advertise_url} · capacity ${cell.capacity} · epoch ${cell.epoch} · ${cell.endpoints.length} controls`,
      });
    }
    for (const route of next.routes) {
      emit({
        at: now,
        kind: "route",
        level: "info",
        code: "ROUTE ADD",
        target: route.endpoint_id,
        detail: `→ ${route.cell_id} · epoch ${route.epoch}`,
      });
    }
    for (const lease of leases) {
      emit({
        at: now,
        kind: "lease",
        level: "ok",
        code: "LEASE ISSUED",
        target: lease.lease_id,
        detail: `${lease.endpoint_id} → ${lease.cell_id} · ${lease.subject} · ttl ${formatTtl(lease.expires_at_unix_ms, next.server_time_unix_ms)}`,
      });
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
      detail: `${formatCount(next.active_leases)} active leases · ${formatCount(leases.length)} lease records loaded`,
    });
    return events;
  }
  diffCells(prev, next, now, state, emit);
  diffRoutes(prev, next, now, emit);
  diffLeases(prev, next, now, emit);
  return events;
}
