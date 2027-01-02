import { ChevronDown, ChevronUp } from "lucide-react";
import type { CellView, LeaseView, RouteView } from "../generated";
import { formatBytesRate, formatClock, formatCompact, formatCount, formatTtl, tailId } from "../format";
import { useI18n, type I18nContextValue } from "../i18n";
import { leaseLinkInfo } from "../linkState";
import type { CellMetricView, Selection, TablePanel } from "../types";

interface DetailTablesProps {
  cells: CellView[];
  routes: RouteView[];
  leases: LeaseView[];
  allCells: CellView[];
  allRoutes: RouteView[];
  totalCells: number;
  totalRoutes: number;
  totalLeases: number;
  nowUnixMs: number;
  selected: Selection | null;
  cellMetrics?: Record<string, CellMetricView>;
  activePanel: TablePanel;
  collapsedPanels: Record<TablePanel, boolean>;
  onToggleCollapsed: (panel: TablePanel) => void;
  filters: Record<TablePanel, string>;
  onFilterChange: (panel: TablePanel, value: string) => void;
  onActivatePanel: (panel: TablePanel) => void;
  onSelect: (selection: Selection) => void;
  onDrain: (cellId: string) => void;
  onUndrain: (cellId: string) => void;
  onRevokeLease: (leaseId: string) => void;
  onRevokeEndpoint: (endpointId: string) => void;
}

function stopAndRun(event: React.MouseEvent, action: () => void): void {
  event.stopPropagation();
  action();
}

function cellState(
  cell: CellView,
  t: I18nContextValue["t"],
): { label: string; klass: string } {
  if (!cell.healthy) {
    return { label: t("common.unhealthy"), klass: "unhealthy" };
  }
  if (cell.draining) {
    return { label: t("common.draining"), klass: "draining" };
  }
  return { label: t("common.healthy"), klass: "healthy" };
}

export function DetailTables({
  cells,
  routes,
  leases,
  allCells,
  allRoutes,
  totalCells,
  totalRoutes,
  totalLeases,
  nowUnixMs,
  selected,
  cellMetrics,
  activePanel,
  collapsedPanels,
  onToggleCollapsed,
  filters,
  onFilterChange,
  onActivatePanel,
  onSelect,
  onDrain,
  onUndrain,
  onRevokeLease,
  onRevokeEndpoint,
}: DetailTablesProps) {
  const { locale, t } = useI18n();
  const hasEstimatedLease = leases.some(
    (lease) => leaseLinkInfo(lease, allCells, allRoutes).estimated,
  );
  const panelLabels: Record<TablePanel, string> = {
    cells: t("detail.cells"),
    routes: t("detail.routes"),
    leases: t("detail.activeLeases"),
  };
  const panelCounts: Record<TablePanel, string> = {
    cells: `${cells.length}/${totalCells}`,
    routes: `${routes.length}/${totalRoutes}`,
    leases: `${leases.length}/${totalLeases}`,
  };
  const collapsedList = (["cells", "routes", "leases"] as TablePanel[]).filter(
    (panel) => collapsedPanels[panel],
  );
  const expandedCount = 3 - collapsedList.length;
  return (
    <>
      {collapsedList.length > 0 && (
        <div className="dense-collapsed-bar" role="group" aria-label={t("panel.collapsedBar")}>
          {collapsedList.map((panel) => (
            <button
              key={panel}
              type="button"
              className={`collapsed-panel-chip ${activePanel === panel ? "active-chip" : ""}`}
              aria-expanded={false}
              aria-label={t("panel.expandAria", { name: panelLabels[panel] })}
              title={t("panel.expand")}
              onClick={() => {
                onActivatePanel(panel);
                onToggleCollapsed(panel);
              }}
            >
              <ChevronDown className="h-3.5 w-3.5" />
              <span>{panelLabels[panel]}</span>
              <span className="dense-count">{panelCounts[panel]}</span>
            </button>
          ))}
        </div>
      )}
      {expandedCount > 0 && (
        <section
          className="dense-grid"
          style={{ gridTemplateColumns: `repeat(${expandedCount}, minmax(0, 1fr))` }}
          aria-label={t("detail.aria")}
        >
      {!collapsedPanels.cells && (
      <div className={`dense-panel ${activePanel === "cells" ? "active-panel" : ""}`}>
        <div className="dense-head">
          <div className="dense-title">
            <span className="micro-label accent-emerald">{t("detail.cells")}</span>
            <span className="dense-count">
              {cells.length}/{totalCells}
            </span>
          </div>
          <div className="dense-head-actions">
<label className="dense-filter-wrap">
            <span>/</span>
            <input
              id="filter-cells"
              className="table-filter"
              value={filters.cells}
              placeholder={t("detail.filterCells")}
              aria-label={t("detail.filterCellsAria")}
              onFocus={() => onActivatePanel("cells")}
              onChange={(event) => onFilterChange("cells", event.target.value)}
            />
          </label>

            <button
              type="button"
              className="collapse-button"
              aria-expanded={true}
              aria-label={t("panel.collapseAria", { name: panelLabels["cells"] })}
              title={t("panel.collapse")}
              onClick={(event) => {
                event.stopPropagation();
                onToggleCollapsed("cells");
              }}
            >
              <ChevronUp className="h-3 w-3" />
            </button>
            </div>
        </div>
        <div className="dense-columns cells-row">
          <span>{t("detail.colCellState")}</span>
          <span className="cell-row-head-metrics">{t("detail.colCellMetrics")}</span>
        </div>
        <div className="dense-body">
          {cells.length === 0 && <div className="dense-empty">{t("detail.emptyCells")}</div>}
          {cells.map((cell) => {
            const state = cellState(cell, t);
            const isSelected = selected?.kind === "cell" && selected.id === cell.cell_id;
            const metric = cellMetrics?.[cell.cell_id];
            return (
              <div
                key={cell.cell_id}
                className={`dense-row cells-row ${isSelected ? "selected" : ""}`}
                role="button"
                tabIndex={-1}
                aria-label={t("detail.selectCellAria", { id: cell.cell_id })}
                onClick={() => {
                  onActivatePanel("cells");
                  onSelect({ kind: "cell", id: cell.cell_id });
                }}
              >
                <div className="row-primary">
                  <i className={`status-dot ${state.klass}`} />
                  <div className="row-stack">
                    <span className="row-title">{cell.cell_id}</span>
                    <span className="row-sub">
                      {state.label} · {t("common.epochShort", { epoch: cell.epoch })} ·{" "}
                      {t("topology.endpointCount", { count: cell.endpoints.length })}
                    </span>
                  </div>
                </div>
                {cell.draining ? (
                  <div className="drain-cell-actions">
                    <span
                      className="drain-badge draining"
                      role="status"
                      aria-label={t("detail.drainAria", { id: cell.cell_id })}
                    >
                      <i className="status-dot draining" />
                      {t("detail.drainingBadge")}
                    </span>
                    <button
                      className="inline-action cyan undrain"
                      aria-label={t("detail.undrainAria", { id: cell.cell_id })}
                      onClick={(event) => {
                        onActivatePanel("cells");
                        stopAndRun(event, () => onUndrain(cell.cell_id));
                      }}
                    >
                      {t("detail.undrain")}
                    </button>
                  </div>
                ) : (
                  <button
                    className="inline-action amber"
                    aria-label={t("detail.drainAria", { id: cell.cell_id })}
                    onClick={(event) => {
                      onActivatePanel("cells");
                      stopAndRun(event, () => onDrain(cell.cell_id));
                    }}
                  >
                    {t("detail.drain")}
                  </button>
                )}
                <div className="cell-row-stats">
                  <span className="cell-row-stat primary">
                    <span className="cell-row-stat-label">{t("metrics.activeSplices")}</span>
                    <span className="cell-row-stat-value">
                      {formatCount(cell.active_splices)} / {formatCount(cell.capacity)} Splice
                    </span>
                  </span>
                  <span className="cell-row-stat">
                    <span className="cell-row-stat-label">{t("metrics.splicesTotal")}</span>
                    <span className="cell-row-stat-value">
                      {metric ? formatCount(metric.splicesCreatedTotal) : "—"}
                    </span>
                  </span>
                  <span className="cell-row-stat">
                    <span className="cell-row-stat-label">{t("metrics.controls")}</span>
                    <span className="cell-row-stat-value">
                      {metric ? formatCount(metric.controls) : "—"}
                    </span>
                  </span>
                  <span className="cell-row-stat">
                    <span className="cell-row-stat-label">{t("metrics.bytesTotal")}</span>
                    <span className="cell-row-stat-value">
                      {metric ? `${formatCompact(metric.bytesTotal)} B` : "—"}
                    </span>
                  </span>
                  <span className="cell-row-stat">
                    <span className="cell-row-stat-label">{t("metrics.bytesRate")}</span>
                    <span className="cell-row-stat-value">
                      {metric ? formatBytesRate(metric.bytesRate) : "—"}
                    </span>
                  </span>
                </div>
              </div>
            );
          })}
        </div>
      </div>

      )}
      {!collapsedPanels.routes && (
      <div className={`dense-panel ${activePanel === "routes" ? "active-panel" : ""}`}>
        <div className="dense-head">
          <div className="dense-title">
            <span className="micro-label accent-indigo">{t("detail.routes")}</span>
            <span className="dense-count">
              {routes.length}/{totalRoutes}
            </span>
          </div>
          <div className="dense-head-actions">
<label className="dense-filter-wrap">
            <span>/</span>
            <input
              id="filter-routes"
              className="table-filter"
              value={filters.routes}
              placeholder={t("detail.filterRoutes")}
              aria-label={t("detail.filterRoutesAria")}
              onFocus={() => onActivatePanel("routes")}
              onChange={(event) => onFilterChange("routes", event.target.value)}
            />
          </label>

            <button
              type="button"
              className="collapse-button"
              aria-expanded={true}
              aria-label={t("panel.collapseAria", { name: panelLabels["routes"] })}
              title={t("panel.collapse")}
              onClick={(event) => {
                event.stopPropagation();
                onToggleCollapsed("routes");
              }}
            >
              <ChevronUp className="h-3 w-3" />
            </button>
            </div>
        </div>
        <div className="dense-columns routes-row">
          <span>{t("detail.colEndpoint")}</span>
          <span>{t("detail.colCell")}</span>
          <span>{t("detail.colEpoch")}</span>
          <span />
        </div>
        <div className="dense-body">
          {routes.length === 0 && <div className="dense-empty">{t("detail.emptyRoutes")}</div>}
          {routes.map((route) => {
            const isSelected = selected?.kind === "endpoint" && selected.id === route.endpoint_id;
            return (
              <div
                key={route.endpoint_id}
                className={`dense-row routes-row ${isSelected ? "selected" : ""}`}
                role="button"
                tabIndex={-1}
                aria-label={t("detail.selectRouteAria", { id: route.endpoint_id })}
                onClick={() => {
                  onActivatePanel("routes");
                  onSelect({ kind: "endpoint", id: route.endpoint_id });
                }}
              >
                <div className="row-primary">
                  <i className="route-glyph">↗</i>
                  <div className="row-stack">
                    <span className="row-title">{route.endpoint_id}</span>
                    <span className="row-sub">{t("detail.stickyRoute")}</span>
                  </div>
                </div>
                <span className="row-link">{route.cell_id}</span>
                <span className="row-metric muted">
                  {t("common.epochShort", { epoch: route.epoch })}
                </span>
                <button
                  className="inline-action rose"
                  aria-label={t("detail.revokeEndpointAria", { id: route.endpoint_id })}
                  onClick={(event) => {
                    onActivatePanel("routes");
                    stopAndRun(event, () => onRevokeEndpoint(route.endpoint_id));
                  }}
                >
                  {t("detail.revoke")}
                </button>
              </div>
            );
          })}
        </div>
      </div>

      )}
      {!collapsedPanels.leases && (
      <div className={`dense-panel ${activePanel === "leases" ? "active-panel" : ""}`}>
        <div className="dense-head">
          <div className="dense-title">
            <span className="micro-label accent-rose">{t("detail.activeLeases")}</span>
            <span className="dense-count">
              {leases.length}/{totalLeases}
            </span>
          </div>
          <div className="dense-head-actions">
<label className="dense-filter-wrap">
            <span>/</span>
            <input
              id="filter-leases"
              className="table-filter"
              value={filters.leases}
              placeholder={t("detail.filterLeases")}
              aria-label={t("detail.filterLeasesAria")}
              onFocus={() => onActivatePanel("leases")}
              onChange={(event) => onFilterChange("leases", event.target.value)}
            />
          </label>

            <button
              type="button"
              className="collapse-button"
              aria-expanded={true}
              aria-label={t("panel.collapseAria", { name: panelLabels["leases"] })}
              title={t("panel.collapse")}
              onClick={(event) => {
                event.stopPropagation();
                onToggleCollapsed("leases");
              }}
            >
              <ChevronUp className="h-3 w-3" />
            </button>
            </div>
        </div>
        <div className="dense-columns leases-row">
          <span>{t("detail.colLeaseRoute")}</span>
          <span>{t("detail.colSubjectExpiry")}</span>
          <span />
        </div>
        {hasEstimatedLease && (
          <div className="lease-estimate-banner">{t("detail.leaseEstimateNote")}</div>
        )}
        <div className="dense-body">
          {leases.length === 0 && <div className="dense-empty">{t("detail.emptyLeases")}</div>}
          {leases.map((lease) => {
            const isSelected = selected?.kind === "lease" && selected.id === lease.lease_id;
            const link = leaseLinkInfo(lease, allCells, allRoutes);
            const linkClass = link.active ? "active" : "inactive";
            const linkLabel = link.active
              ? t("detail.leaseLinkActive")
              : t("detail.leaseLinkInactive");
            return (
              <div
                key={lease.lease_id}
                className={`dense-row leases-row ${isSelected ? "selected" : ""}`}
                role="button"
                tabIndex={-1}
                aria-label={t("detail.selectLeaseAria", { id: lease.lease_id })}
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
                    {t("detail.expiry", {
                      clock: formatClock(lease.expires_at_unix_ms),
                      ttl: formatTtl(
                        lease.expires_at_unix_ms,
                        nowUnixMs,
                        locale,
                      ),
                    })}
                  </span>
                </div>
                <div className="lease-action-col">
                  <button
                    className="inline-action rose"
                    aria-label={t("detail.revokeLeaseAria", { id: lease.lease_id })}
                    onClick={(event) => {
                      onActivatePanel("leases");
                      stopAndRun(event, () => onRevokeLease(lease.lease_id));
                    }}
                  >
                    {t("detail.revoke")}
                  </button>
                  <span
                    className={`lease-row-state ${linkClass}`}
                    title={link.estimated ? t("detail.leaseEstimateNote") : linkLabel}
                  >
                    <i className={`status-dot ${link.active ? "healthy" : "inactive"}`} />
                    <span className="lease-row-state-label">{linkLabel}</span>
                  </span>
                </div>
              </div>
            );
          })}
        </div>
      </div>
      )}
        </section>
      )}
    </>
  );
}
