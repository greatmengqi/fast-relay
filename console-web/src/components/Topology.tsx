import type { AdminStatusResponse, CellView, LeaseView } from "../generated";
import { formatCount, tailId } from "../format";
import { useI18n, type MessageKey } from "../i18n";
import type { Selection } from "../types";

interface TopologyProps {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
}

const VIEW_W = 1320;
const VIEW_H = 260;
const DIR_X = 48;
const DIR_Y = 88;
const DIR_W = 190;
const DIR_H = 84;
const CELL_X = 392;
const CELL_W = 214;
const CELL_H = 72;
const END_X = 738;
const END_W = 226;
const END_H = 44;
const SPLICE_X = 1036;
const SPLICE_W = 160;
const SPLICE_H = 24;
const ROW_STEP = 52;
const BAND_GAP = 12;

type NodeStatus = "healthy" | "draining" | "unhealthy";

function cellStatus(cell: CellView): NodeStatus {
  if (!cell.healthy) {
    return "unhealthy";
  }
  if (cell.draining) {
    return "draining";
  }
  return "healthy";
}

const STATUS_COLORS: Record<NodeStatus, string> = {
  healthy: "#34d399",
  draining: "#fbbf24",
  unhealthy: "#fb7185",
};

const STATUS_KEYS: Record<NodeStatus, MessageKey> = {
  healthy: "common.healthy",
  draining: "common.draining",
  unhealthy: "common.unhealthy",
};

interface EndpointLayout {
  endpointId: string;
  cellId: string;
  epoch: number;
  centerY: number;
  leases: LeaseView[];
}

interface CellLayout {
  cell: CellView;
  centerY: number;
  endpoints: EndpointLayout[];
}

function buildLayout(status: AdminStatusResponse): CellLayout[] {
  const leases = status.leases ?? [];
  const groups = [...status.cells]
    .sort((a, b) => a.cell_id.localeCompare(b.cell_id))
    .map((cell) => {
      const routeEndpoints = status.routes
        .filter((route) => route.cell_id === cell.cell_id)
        .map((route) => route.endpoint_id);
      const endpointIds = Array.from(new Set([...routeEndpoints, ...cell.endpoints])).sort();
      const rows = Math.max(1, endpointIds.length);
      const blockHeight = Math.max(CELL_H, rows * ROW_STEP);
      return { cell, endpointIds, blockHeight };
    });
  const totalHeight =
    groups.reduce((sum, group) => sum + group.blockHeight, 0) +
    BAND_GAP * Math.max(0, groups.length - 1);
  let cursor = Math.max(12, (VIEW_H - totalHeight) / 2);
  const layouts: CellLayout[] = [];
  for (const group of groups) {
    const centerY = cursor + group.blockHeight / 2;
    const rowsHeight = group.endpointIds.length * ROW_STEP;
    const startY = cursor + (group.blockHeight - rowsHeight) / 2;
    const endpoints: EndpointLayout[] = group.endpointIds.map((endpointId, index) => {
      const route = status.routes.find((item) => item.endpoint_id === endpointId);
      return {
        endpointId,
        cellId: group.cell.cell_id,
        epoch: route?.epoch ?? group.cell.epoch,
        centerY: startY + index * ROW_STEP + ROW_STEP / 2,
        leases: leases.filter(
          (lease) => lease.endpoint_id === endpointId && lease.cell_id === group.cell.cell_id,
        ),
      };
    });
    layouts.push({ cell: group.cell, centerY, endpoints });
    cursor += group.blockHeight + BAND_GAP;
  }
  return layouts;
}

function edgePath(x1: number, y1: number, x2: number, y2: number): string {
  const mid = (x1 + x2) / 2;
  return `M ${x1} ${y1} C ${mid} ${y1}, ${mid} ${y2}, ${x2} ${y2}`;
}

function onKeySelect(event: React.KeyboardEvent, action: () => void): void {
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    action();
  }
}

export function Topology({ status, selected, onSelect }: TopologyProps) {
  const { t } = useI18n();
  const layout = buildLayout(status);
  const selectedLeaseId = selected?.kind === "lease" ? selected.id : null;
  const dirCy = DIR_Y + DIR_H / 2;
  const directorStatus: NodeStatus =
    status.cells.length === 0
      ? "unhealthy"
      : status.cells.some((cell) => cell.healthy)
        ? "healthy"
        : "unhealthy";

  return (
    <div className="topology-stage">
      {layout.length === 0 && (
        <div className="topology-empty">
          <span className="pulse-dot unhealthy" />
          {t("topology.empty")}
        </div>
      )}
      <svg
        className="topology-svg"
        viewBox={`0 0 ${VIEW_W} ${VIEW_H}`}
        preserveAspectRatio="xMidYMid meet"
        role="img"
        aria-label={t("topology.svgAria")}
      >
        <defs>
          <pattern id="topology-grid" width="28" height="28" patternUnits="userSpaceOnUse">
            <path
              d="M 28 0 L 0 0 0 28"
              fill="none"
              stroke="#152033"
              strokeWidth="0.7"
              opacity="0.8"
            />
          </pattern>
          <radialGradient id="topology-glow" cx="20%" cy="50%" r="60%">
            <stop offset="0%" stopColor="#0ea5e9" stopOpacity="0.10" />
            <stop offset="100%" stopColor="#090D14" stopOpacity="0" />
          </radialGradient>
          <filter id="node-glow" x="-30%" y="-40%" width="160%" height="180%">
            <feGaussianBlur stdDeviation="5" result="blur" />
            <feMerge>
              <feMergeNode in="blur" />
              <feMergeNode in="SourceGraphic" />
            </feMerge>
          </filter>
          <linearGradient id="director-card" x1="0" y1="0" x2="1" y2="1">
            <stop offset="0%" stopColor="#15233a" />
            <stop offset="100%" stopColor="#0c1524" />
          </linearGradient>
        </defs>

        <rect width={VIEW_W} height={VIEW_H} fill="url(#topology-grid)" rx="10" />
        <rect width={VIEW_W} height={VIEW_H} fill="url(#topology-glow)" rx="10" />

        {layout.map((cellLayout) => {
          const statusKind = cellStatus(cellLayout.cell);
          const color = STATUS_COLORS[statusKind];
          return (
            <path
              key={`director-edge-${cellLayout.cell.cell_id}`}
              d={edgePath(DIR_X + DIR_W, dirCy, CELL_X, cellLayout.centerY)}
              className="topology-edge"
              stroke={color}
              strokeOpacity={statusKind === "unhealthy" ? 0.3 : 0.55}
            />
          );
        })}

        {layout.flatMap((cellLayout) =>
          cellLayout.endpoints.flatMap((endpoint) => {
            const cellColor = STATUS_COLORS[cellStatus(cellLayout.cell)];
            const edge = (
              <path
                key={`cell-edge-${cellLayout.cell.cell_id}-${endpoint.endpointId}`}
                d={edgePath(
                  CELL_X + CELL_W,
                  cellLayout.centerY,
                  END_X,
                  endpoint.centerY,
                )}
                className="topology-edge"
                stroke={cellColor}
                strokeOpacity="0.4"
              />
            );
            const spliceEdges = endpoint.leases.slice(0, 2).map((lease, index) => {
              const offset = endpoint.leases.length === 1 ? 0 : index === 0 ? -15 : 13;
              return (
                <path
                  key={`splice-edge-${lease.lease_id}`}
                  d={edgePath(
                    END_X + END_W,
                    endpoint.centerY + offset,
                    SPLICE_X,
                    endpoint.centerY + offset,
                  )}
                  className="topology-edge splice-edge"
                  stroke="#38bdf8"
                  strokeOpacity="0.75"
                />
              );
            });
            return [edge, ...spliceEdges];
          }),
        )}

        <g
          role="button"
          tabIndex={0}
          aria-label={t("topology.directorNodeAria")}
          onKeyDown={(event) => onKeySelect(event, () => undefined)}
        >
          <rect
            x={DIR_X}
            y={DIR_Y}
            width={DIR_W}
            height={DIR_H}
            rx="12"
            fill="url(#director-card)"
            stroke="#2b3c57"
            strokeWidth="1.2"
          />
          <rect x={DIR_X} y={DIR_Y} width={DIR_W} height="3" rx="1.5" fill="#38bdf8" />
          <circle
            cx={DIR_X + 22}
            cy={DIR_Y + 28}
            r="7"
            fill="#0b1220"
            stroke={STATUS_COLORS[directorStatus]}
            strokeWidth="2"
          />
          <circle
            cx={DIR_X + 22}
            cy={DIR_Y + 28}
            r="2.4"
            fill={STATUS_COLORS[directorStatus]}
            className="status-core-pulse"
          />
          <text x={DIR_X + 38} y={DIR_Y + 27} className="svg-node-title">
            DIRECTOR
          </text>
          <text x={DIR_X + 38} y={DIR_Y + 43} className="svg-node-sub">
            {t("topology.directorSub", { role: status.role })}
          </text>
          <line
            x1={DIR_X + 14}
            y1={DIR_Y + 54}
            x2={DIR_X + DIR_W - 14}
            y2={DIR_Y + 54}
            stroke="#1e2d44"
          />
          <text x={DIR_X + 14} y={DIR_Y + 70} className="svg-node-micro">
            {t("topology.directorMeta", {
              version: status.version,
              routes: formatCount(status.routes.length),
              leases: formatCount(status.active_leases),
            })}
          </text>
        </g>

        {layout.map((cellLayout) => {
          const { cell } = cellLayout;
          const statusKind = cellStatus(cell);
          const color = STATUS_COLORS[statusKind];
          const selectedCell =
            selected?.kind === "cell" && selected.id === cell.cell_id;
          const nodeY = cellLayout.centerY - CELL_H / 2;
          const ratio = cell.capacity > 0 ? Math.min(1, cell.active_splices / cell.capacity) : 0;
          return (
            <g
              key={`cell-${cell.cell_id}`}
              role="button"
              tabIndex={0}
              aria-label={t("topology.cellAria", { id: cell.cell_id })}
              className={`topology-node ${selectedCell ? "selected" : ""}`}
              onClick={() => onSelect({ kind: "cell", id: cell.cell_id })}
              onKeyDown={(event) =>
                onKeySelect(event, () => onSelect({ kind: "cell", id: cell.cell_id }))
              }
            >
              {statusKind === "healthy" && cell.active_splices > 0 && (
                <circle
                  cx={CELL_X}
                  cy={cellLayout.centerY}
                  r="26"
                  fill={color}
                  opacity="0.08"
                  className="status-halo"
                />
              )}
              <rect
                x={CELL_X}
                y={nodeY}
                width={CELL_W}
                height={CELL_H}
                rx="10"
                fill="#101a2b"
                stroke={selectedCell ? "#38bdf8" : statusKind === "unhealthy" ? color : "#24344d"}
                strokeWidth={selectedCell ? 1.8 : 1.1}
              />
              <rect x={CELL_X} y={nodeY} width="3.5" height={CELL_H} rx="1.7" fill={color} />
              <circle cx={CELL_X + 22} cy={nodeY + 20} r="4.5" fill={color} />
              {statusKind === "healthy" && (
                <circle
                  cx={CELL_X + 22}
                  cy={nodeY + 20}
                  r="9"
                  fill="none"
                  stroke={color}
                  strokeWidth="1"
                  className="node-pulse"
                />
              )}
              <text x={CELL_X + 34} y={nodeY + 23} className="svg-node-title">
                {cell.cell_id}
              </text>
              <text x={CELL_X + 34} y={nodeY + 39} className="svg-node-sub">
                {t("topology.cellSub", {
                  status: t(STATUS_KEYS[statusKind]),
                  epoch: cell.epoch,
                })}
              </text>
              <rect
                x={CELL_X + 14}
                y={nodeY + 49}
                width={CELL_W - 28}
                height="4"
                rx="2"
                fill="#1b2940"
              />
              <rect
                x={CELL_X + 14}
                y={nodeY + 49}
                width={(CELL_W - 28) * ratio}
                height="4"
                rx="2"
                fill={color}
              />
              <text x={CELL_X + 14} y={nodeY + 68} className="svg-node-micro">
                {t("topology.splices", {
                  active: formatCount(cell.active_splices),
                  capacity: formatCount(cell.capacity),
                })}
              </text>
              <text
                x={CELL_X + CELL_W - 14}
                y={nodeY + 68}
                textAnchor="end"
                className="svg-node-micro"
              >
                {t("topology.endpointCount", { count: cell.endpoints.length })}
              </text>
            </g>
          );
        })}

        {layout.flatMap((cellLayout) =>
          cellLayout.endpoints.map((endpoint) => {
            const selectedEndpoint =
              (selected?.kind === "endpoint" && selected.id === endpoint.endpointId) ||
              (selectedLeaseId !== null &&
                endpoint.leases.some((lease) => lease.lease_id === selectedLeaseId));
            const cellColor = STATUS_COLORS[cellStatus(cellLayout.cell)];
            const active = endpoint.leases.length > 0;
            const top = endpoint.centerY - END_H / 2;
            return (
              <g
                key={`endpoint-${endpoint.cellId}-${endpoint.endpointId}`}
                role="button"
                tabIndex={0}
                aria-label={t("topology.endpointAria", { id: endpoint.endpointId })}
                className={`topology-node ${selectedEndpoint ? "selected" : ""}`}
                onClick={() =>
                  onSelect({ kind: "endpoint", id: endpoint.endpointId })
                }
                onKeyDown={(event) =>
                  onKeySelect(event, () =>
                    onSelect({ kind: "endpoint", id: endpoint.endpointId }),
                  )
                }
              >
                <rect
                  x={END_X}
                  y={top}
                  width={END_W}
                  height={END_H}
                  rx="8"
                  fill="#0f1828"
                  stroke={selectedEndpoint ? "#38bdf8" : active ? "#274665" : "#203047"}
                  strokeWidth={selectedEndpoint ? 1.8 : 1}
                />
                <circle
                  cx={END_X + 17}
                  cy={endpoint.centerY}
                  r="4"
                  fill={active ? "#38bdf8" : "#475569"}
                />
                {active && (
                  <circle
                    cx={END_X + 17}
                    cy={endpoint.centerY}
                    r="8"
                    fill="none"
                    stroke="#38bdf8"
                    strokeWidth="1"
                    className="node-pulse"
                  />
                )}
                <text x={END_X + 30} y={top + 20} className="svg-node-title small">
                  {endpoint.endpointId}
                </text>
                <text x={END_X + 30} y={top + 36} className="svg-node-sub">
                  {t("topology.endpointSub", {
                    cell: endpoint.cellId,
                    epoch: endpoint.epoch,
                  })}
                </text>
                <circle
                  cx={END_X + END_W - 16}
                  cy={endpoint.centerY}
                  r="3.2"
                  fill={active ? cellColor : "#334155"}
                />
              </g>
            );
          }),
        )}

        {layout.flatMap((cellLayout) =>
          cellLayout.endpoints.flatMap((endpoint) => {
            const visibleLeases = endpoint.leases.slice(0, 2);
            const overflow = endpoint.leases.length - visibleLeases.length;
            return visibleLeases.map((lease, index) => {
              const offset = endpoint.leases.length === 1 ? 0 : index === 0 ? -15 : 13;
              const y = endpoint.centerY + offset - SPLICE_H / 2;
              const selectedSplice = selectedLeaseId === lease.lease_id;
              return (
                <g
                  key={`splice-${lease.lease_id}`}
                  role="button"
                  tabIndex={0}
                  aria-label={t("topology.spliceAria", { id: lease.lease_id })}
                  className={`splice-pill ${selectedSplice ? "selected" : ""}`}
                  onClick={() => onSelect({ kind: "lease", id: lease.lease_id })}
                  onKeyDown={(event) =>
                    onKeySelect(event, () => onSelect({ kind: "lease", id: lease.lease_id }))
                  }
                >
                  <rect
                    x={SPLICE_X}
                    y={y}
                    width={SPLICE_W}
                    height={SPLICE_H}
                    rx="12"
                    fill={selectedSplice ? "#102a44" : "#0b1a2b"}
                    stroke={selectedSplice ? "#38bdf8" : "#1e5f86"}
                    strokeWidth={selectedSplice ? 1.6 : 0.9}
                  />
                  <circle cx={SPLICE_X + 14} cy={y + SPLICE_H / 2} r="3" fill="#34d399">
                    <animate
                      attributeName="opacity"
                      values="1;0.35;1"
                      dur="1.8s"
                      repeatCount="indefinite"
                    />
                  </circle>
                  <text x={SPLICE_X + 24} y={y + 17} className="svg-splice-label">
                    {t("topology.spliceLabel", { id: tailId(lease.lease_id, 6) })}
                  </text>
                  {overflow > 0 && index === 0 && (
                    <text
                      x={SPLICE_X + SPLICE_W}
                      y={y + SPLICE_H + 11}
                      textAnchor="end"
                      className="svg-node-micro"
                    >
                      {t("topology.more", { count: overflow })}
                    </text>
                  )}
                </g>
              );
            });
          }),
        )}
      </svg>
      <div className="topology-legend">
        <span>
          <i className="legend-dot healthy" /> {t("topology.legendHealthy")}
        </span>
        <span>
          <i className="legend-dot draining" /> {t("topology.legendDraining")}
        </span>
        <span>
          <i className="legend-dot unhealthy" /> {t("topology.legendUnhealthy")}
        </span>
        <span>
          <i className="legend-dot active" /> {t("topology.legendActive")}
        </span>
        <span className="legend-hint">{t("topology.legendHint")}</span>
      </div>
    </div>
  );
}
