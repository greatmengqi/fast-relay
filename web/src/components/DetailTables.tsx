import type { CellView, LeaseView, RouteView } from "../generated";
import { formatClock, formatCount, formatTtl, tailId } from "../format";
import type { Selection, TablePanel } from "../types";

interface DetailTablesProps {
  cells: CellView[];
  routes: RouteView[];
  leases: LeaseView[];
  totalCells: number;
  totalRoutes: number;
  totalLeases: number;
  nowUnixMs: number;
  selected: Selection | null;
  activePanel: TablePanel;
  filters: Record<TablePanel, string>;
  onFilterChange: (panel: TablePanel, value: string) => void;
  onActivatePanel: (panel: TablePanel) => void;
  onSelect: (selection: Selection) => void;
  onDrain: (cellId: string) => void;
  onRevokeLease: (leaseId: string) => void;
  onRevokeEndpoint: (endpointId: string) => void;
}

function stopAndRun(event: React.MouseEvent, action: () => void): void {
  event.stopPropagation();
  action();
}

function cellState(cell: CellView): { label: string; klass: string } {
  if (!cell.healthy) {
    return { label: "UNHEALTHY", klass: "unhealthy" };
  }
  if (cell.draining) {
    return { label: "DRAINING", klass: "draining" };
  }
  return { label: "HEALTHY", klass: "healthy" };
}

export function DetailTables({
  cells,
  routes,
  leases,
  totalCells,
  totalRoutes,
  totalLeases,
  nowUnixMs,
  selected,
  activePanel,
  filters,
  onFilterChange,
  onActivatePanel,
  onSelect,
  onDrain,
  onRevokeLease,
  onRevokeEndpoint,
}: DetailTablesProps) {
  return (
    <section className="dense-grid" aria-label="Dense resource tables">
      <div className={`dense-panel ${activePanel === "cells" ? "active-panel" : ""}`}>
        <div className="dense-head">
          <div className="dense-title">
            <span className="micro-label accent-emerald">CELLS</span>
            <span className="dense-count">
              {cells.length}/{totalCells}
            </span>
          </div>
          <label className="dense-filter-wrap">
            <span>/</span>
            <input
              id="filter-cells"
              className="table-filter"
              value={filters.cells}
              placeholder="filter cells"
              aria-label="Filter cells"
              onFocus={() => onActivatePanel("cells")}
              onChange={(event) => onFilterChange("cells", event.target.value)}
            />
          </label>
        </div>
        <div className="dense-columns cells-row">
          <span>CELL / STATE</span>
          <span>LOAD</span>
          <span>EP</span>
          <span />
        </div>
        <div className="dense-body">
          {cells.length === 0 && <div className="dense-empty">NO MATCHING CELLS</div>}
          {cells.map((cell) => {
            const state = cellState(cell);
            const isSelected = selected?.kind === "cell" && selected.id === cell.cell_id;
            return (
              <div
                key={cell.cell_id}
                className={`dense-row cells-row ${isSelected ? "selected" : ""}`}
                role="button"
                tabIndex={-1}
                aria-label={`Select cell ${cell.cell_id}`}
                onClick={() => {
                  onActivatePanel("cells");
                  onSelect({ kind: "cell", id: cell.cell_id });
                }}
              >
                <div className="row-primary">
                  <i className={`status-dot ${state.klass}`} />
                  <div className="row-stack">
                    <span className="row-title">{cell.cell_id}</span>
                    <span className="row-sub">{state.label} · e{cell.epoch}</span>
                  </div>
                </div>
                <span className="row-metric">
                  {formatCount(cell.active_splices)}/{formatCount(cell.capacity)}
                </span>
                <span className="row-metric muted">{cell.endpoints.length}</span>
                <button
                  className="inline-action amber"
                  disabled={cell.draining}
                  aria-label={`Drain ${cell.cell_id}`}
                  onClick={(event) => {
                    onActivatePanel("cells");
                    stopAndRun(event, () => onDrain(cell.cell_id));
                  }}
                >
                  {cell.draining ? "DRAINING" : "DRAIN"}
                </button>
              </div>
            );
          })}
        </div>
      </div>

      <div className={`dense-panel ${activePanel === "routes" ? "active-panel" : ""}`}>
        <div className="dense-head">
          <div className="dense-title">
            <span className="micro-label accent-indigo">ROUTES</span>
            <span className="dense-count">
              {routes.length}/{totalRoutes}
            </span>
          </div>
          <label className="dense-filter-wrap">
            <span>/</span>
            <input
              id="filter-routes"
              className="table-filter"
              value={filters.routes}
              placeholder="filter routes"
              aria-label="Filter routes"
              onFocus={() => onActivatePanel("routes")}
              onChange={(event) => onFilterChange("routes", event.target.value)}
            />
          </label>
        </div>
        <div className="dense-columns routes-row">
          <span>ENDPOINT</span>
          <span>CELL</span>
          <span>EPOCH</span>
          <span />
        </div>
        <div className="dense-body">
          {routes.length === 0 && <div className="dense-empty">NO MATCHING ROUTES</div>}
          {routes.map((route) => {
            const isSelected = selected?.kind === "endpoint" && selected.id === route.endpoint_id;
            return (
              <div
                key={route.endpoint_id}
                className={`dense-row routes-row ${isSelected ? "selected" : ""}`}
                role="button"
                tabIndex={-1}
                aria-label={`Select route ${route.endpoint_id}`}
                onClick={() => {
                  onActivatePanel("routes");
                  onSelect({ kind: "endpoint", id: route.endpoint_id });
                }}
              >
                <div className="row-primary">
                  <i className="route-glyph">↗</i>
                  <div className="row-stack">
                    <span className="row-title">{route.endpoint_id}</span>
                    <span className="row-sub">sticky route</span>
                  </div>
                </div>
                <span className="row-link">{route.cell_id}</span>
                <span className="row-metric muted">e{route.epoch}</span>
                <button
                  className="inline-action rose"
                  aria-label={`Revoke endpoint ${route.endpoint_id}`}
                  onClick={(event) => {
                    onActivatePanel("routes");
                    stopAndRun(event, () => onRevokeEndpoint(route.endpoint_id));
                  }}
                >
                  REVOKE
                </button>
              </div>
            );
          })}
        </div>
      </div>

      <div className={`dense-panel ${activePanel === "leases" ? "active-panel" : ""}`}>
        <div className="dense-head">
          <div className="dense-title">
            <span className="micro-label accent-rose">ACTIVE LEASES</span>
            <span className="dense-count">
              {leases.length}/{totalLeases}
            </span>
          </div>
          <label className="dense-filter-wrap">
            <span>/</span>
            <input
              id="filter-leases"
              className="table-filter"
              value={filters.leases}
              placeholder="filter leases"
              aria-label="Filter leases"
              onFocus={() => onActivatePanel("leases")}
              onChange={(event) => onFilterChange("leases", event.target.value)}
            />
          </label>
        </div>
        <div className="dense-columns leases-row">
          <span>LEASE / ROUTE</span>
          <span>SUBJECT / EXPIRY</span>
          <span />
        </div>
        <div className="dense-body">
          {leases.length === 0 && <div className="dense-empty">NO MATCHING LEASES</div>}
          {leases.map((lease) => {
            const isSelected = selected?.kind === "lease" && selected.id === lease.lease_id;
            return (
              <div
                key={lease.lease_id}
                className={`dense-row leases-row ${isSelected ? "selected" : ""}`}
                role="button"
                tabIndex={-1}
                aria-label={`Select lease ${lease.lease_id}`}
                onClick={() => {
                  onActivatePanel("leases");
                  onSelect({ kind: "lease", id: lease.lease_id });
                }}
              >
                <div className="row-stack">
                  <span className="row-title mono">{tailId(lease.lease_id, 12)}</span>
                  <span className="row-sub">
                    {lease.endpoint_id} → {lease.cell_id}
                  </span>
                </div>
                <div className="row-stack">
                  <span className="row-title soft">{lease.subject}</span>
                  <span className="row-sub">
                    exp {formatClock(lease.expires_at_unix_ms)} · ttl{" "}
                    {formatTtl(lease.expires_at_unix_ms, nowUnixMs)}
                  </span>
                </div>
                <button
                  className="inline-action rose"
                  aria-label={`Revoke lease ${lease.lease_id}`}
                  onClick={(event) => {
                    onActivatePanel("leases");
                    stopAndRun(event, () => onRevokeLease(lease.lease_id));
                  }}
                >
                  REVOKE
                </button>
              </div>
            );
          })}
        </div>
      </div>
    </section>
  );
}
