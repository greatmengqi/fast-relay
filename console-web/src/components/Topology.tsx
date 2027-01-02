import { useMemo, useState } from "react";
import type { AdminStatusResponse, CellView, LeaseView } from "../generated";
import { formatBytesRate, formatCompact, formatCount, formatTtl, tailId } from "../format";
import { useI18n, type MessageKey } from "../i18n";
import { endpointLinkInfo, isLeaseActive, leaseLinkInfo } from "../linkState";
import type { CellMetricView, Selection } from "../types";

interface TopologyProps {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  nowUnixMs?: number;
  cellMetrics?: Record<string, CellMetricView>;
}

type TopologyView = "cluster" | "clients";

const VIEW_W = 1320;

const DIR_X = 440;
const DIR_Y = 9;
const DIR_W = 440;
const DIR_H = 46;
const DIR_CX = DIR_X + DIR_W / 2;
const CONTROL_BAND_H = 56;
const CONTROL_BUS_Y = 65;

const CLUSTER_GRID_X = 48;
const CLUSTER_GRID_W = VIEW_W - CLUSTER_GRID_X * 2;
const CLUSTER_TOP = 68;
const CLUSTER_CARD_H = 120;
const CLUSTER_GAP_X = 18;
const CLUSTER_GAP_Y = 14;
const CLUSTER_MIN_H = 236;
const CLUSTER_BOTTOM = 28;

const FLOW_TOP_TAG_Y = 11;
const FLOW_HEADER_DIVIDER_Y = 18;
const FLOW_HEAD_Y = 32;
const FLOW_HEAD_SUB_Y = 43;
const FLOW_DATA_DIVIDER_Y = 49;
const FLOW_DATA_TOP = 58;
const FLOW_BOTTOM = 18;
const FLOW_MIN_H = 242;

const FLOW_LEFT_X = 20;
const FLOW_LEFT_W = 390;
const FLOW_CELL_X = 540;
const FLOW_CELL_W = 240;
const FLOW_CELL_H = 78;
const FLOW_RIGHT_X = 910;
const FLOW_RIGHT_W = 390;
const FLOW_END_H = 28;
const FLOW_END_GAP = 6;
const FLOW_CLIENT_H = 30;
const FLOW_CLIENT_GAP = 5;
const FLOW_ENDPOINT_GROUP_GAP = 7;
const FLOW_MAX_VISIBLE_PER_ENDPOINT = 3;
const FLOW_OVERFLOW_H = 15;
const FLOW_OVERFLOW_GAP = 4;
const FLOW_BLOCK_GAP = 10;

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

const CELL_BADGE_KEYS: Record<NodeStatus, MessageKey> = {
  healthy: "topology.cellStateReady",
  draining: "topology.cellStateDraining",
  unhealthy: "topology.cellStateUnhealthy",
};

function flowPath(x1: number, y1: number, x2: number, y2: number): string {
  const sway = Math.max(30, Math.abs(x2 - x1) * 0.45);
  const dir = x2 >= x1 ? 1 : -1;
  return `M ${x1} ${y1} C ${x1 + sway * dir} ${y1}, ${x2 - sway * dir} ${y2}, ${x2} ${y2}`;
}

function truncateLabel(value: string, maxChars: number): string {
  const chars = Array.from(value);
  if (chars.length <= maxChars) {
    return value;
  }
  return `${chars.slice(0, Math.max(1, maxChars - 1)).join("")}…`;
}

function onKeySelect(event: React.KeyboardEvent, action: () => void): void {
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    action();
  }
}

function endpointKey(cellId: string, endpointId: string): string {
  return `${cellId}\u0000${endpointId}`;
}

function leaseSort(a: LeaseView, b: LeaseView): number {
  return (
    a.endpoint_id.localeCompare(b.endpoint_id) ||
    a.subject.localeCompare(b.subject) ||
    a.lease_id.localeCompare(b.lease_id)
  );
}

function estimateTextWidth(text: string, fontSize: number): number {
  let width = 0;
  for (const char of Array.from(text)) {
    width += char.codePointAt(0)! > 0x2e80 ? fontSize : fontSize * 0.62;
  }
  return width;
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

interface ChainState {
  cellIds: Set<string>;
  endpointKeys: Set<string>;
  leaseIds: Set<string>;
  directorSelected: boolean;
  dimData: boolean;
}

function buildChain(status: AdminStatusResponse, selected: Selection | null): ChainState {
  const cellIds = new Set<string>();
  const endpointKeys = new Set<string>();
  const leaseIds = new Set<string>();
  if (selected) {
    if (selected.kind === "director") {
      status.cells.forEach((cell) => cellIds.add(cell.cell_id));
    } else if (selected.kind === "cell") {
      cellIds.add(selected.id);
      for (const lease of status.leases ?? []) {
        if (lease.cell_id === selected.id) {
          leaseIds.add(lease.lease_id);
          endpointKeys.add(endpointKey(lease.cell_id, lease.endpoint_id));
        }
      }
      const cell = status.cells.find((item) => item.cell_id === selected.id);
      for (const endpoint of cell?.endpoints ?? []) {
        endpointKeys.add(endpointKey(selected.id, endpoint));
      }
      for (const route of status.routes) {
        if (route.cell_id === selected.id) {
          endpointKeys.add(endpointKey(route.cell_id, route.endpoint_id));
        }
      }
    } else if (selected.kind === "endpoint") {
      for (const route of status.routes) {
        if (route.endpoint_id === selected.id) {
          cellIds.add(route.cell_id);
          endpointKeys.add(endpointKey(route.cell_id, route.endpoint_id));
        }
      }
      for (const lease of status.leases ?? []) {
        if (lease.endpoint_id === selected.id) {
          cellIds.add(lease.cell_id);
          endpointKeys.add(endpointKey(lease.cell_id, lease.endpoint_id));
          leaseIds.add(lease.lease_id);
        }
      }
      for (const cell of status.cells) {
        if (cell.endpoints.includes(selected.id)) {
          cellIds.add(cell.cell_id);
          endpointKeys.add(endpointKey(cell.cell_id, selected.id));
        }
      }
    } else {
      const lease = (status.leases ?? []).find((item) => item.lease_id === selected.id);
      if (lease) {
        cellIds.add(lease.cell_id);
        endpointKeys.add(endpointKey(lease.cell_id, lease.endpoint_id));
        leaseIds.add(lease.lease_id);
      }
    }
  }
  const directorSelected = selected?.kind === "director";
  const dimData = selected !== null && !directorSelected && cellIds.size > 0;
  return { cellIds, endpointKeys, leaseIds, directorSelected, dimData };
}

/* ───────────────────────── View 1: Cluster topology ───────────────────────── */

interface ClusterCellLayout {
  cell: CellView;
  x: number;
  y: number;
  w: number;
  h: number;
  cx: number;
}

function clusterColumns(count: number): number {
  if (count <= 1) {
    return 1;
  }
  return Math.min(4, count);
}

function buildClusterLayout(cells: CellView[]): {
  items: ClusterCellLayout[];
  viewH: number;
} {
  const sorted = [...cells].sort((a, b) => a.cell_id.localeCompare(b.cell_id));
  const cols = clusterColumns(sorted.length);
  const rows = Math.max(1, Math.ceil(sorted.length / cols));
  const cardW = (CLUSTER_GRID_W - CLUSTER_GAP_X * (cols - 1)) / cols;
  const items: ClusterCellLayout[] = sorted.map((cell, index) => {
    const row = Math.floor(index / cols);
    const col = index % cols;
    const rowCount = Math.min(cols, sorted.length - row * cols);
    const rowWidth = rowCount * cardW + Math.max(0, rowCount - 1) * CLUSTER_GAP_X;
    const rowStart = (VIEW_W - rowWidth) / 2;
    const x = rowStart + col * (cardW + CLUSTER_GAP_X);
    const y = CLUSTER_TOP + row * (CLUSTER_CARD_H + CLUSTER_GAP_Y);
    return { cell, x, y, w: cardW, h: CLUSTER_CARD_H, cx: x + cardW / 2 };
  });
  const contentBottom =
    CLUSTER_TOP + rows * CLUSTER_CARD_H + Math.max(0, rows - 1) * CLUSTER_GAP_Y;
  return {
    items,
    viewH: Math.max(CLUSTER_MIN_H, contentBottom + CLUSTER_BOTTOM),
  };
}

function ClusterTopology({
  status,
  selected,
  onSelect,
  onOpenConnections,
  chain,
  cellMetrics,
}: {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  onOpenConnections: (cellId: string) => void;
  chain: ChainState;
  cellMetrics?: Record<string, CellMetricView>;
}) {
  const { t } = useI18n();
  const layout = useMemo(() => buildClusterLayout(status.cells), [status.cells]);
  const directorStatus: NodeStatus =
    status.cells.length === 0
      ? "unhealthy"
      : status.cells.some((cell) => cell.healthy)
        ? "healthy"
        : "unhealthy";

  const topRowItems = layout.items.filter((item) => item.y === CLUSTER_TOP);
  const busXs = topRowItems.map((item) => item.cx);
  const busStart = busXs.length > 0 ? Math.min(...busXs) : DIR_CX;
  const busEnd = busXs.length > 0 ? Math.max(...busXs) : DIR_CX;

  const linkAnchor = (item: ClusterCellLayout, index: number): {
    path: string;
    ax: number;
    ay: number;
  } => {
    const isTopRow = item.y === CLUSTER_TOP;
    if (isTopRow) {
      const ay = item.y;
      return {
        path: `M ${item.cx} ${CONTROL_BUS_Y} L ${item.cx} ${ay}`,
        ax: item.cx,
        ay,
      };
    }
    const col = index % clusterColumns(layout.items.length);
    const cols = clusterColumns(layout.items.length);
    const gutterRight = col < cols - 1;
    const sideY = item.y + 18;
    const gutterX = gutterRight
      ? item.x + item.w + CLUSTER_GAP_X / 2
      : Math.max(16, item.x - CLUSTER_GAP_X / 2);
    const edgeX = gutterRight ? item.x + item.w : item.x;
    return {
      path: `M ${gutterX} ${CONTROL_BUS_Y} L ${gutterX} ${sideY} L ${edgeX} ${sideY}`,
      ax: edgeX,
      ay: sideY,
    };
  };

  return (
    <svg
      className="topology-svg cluster-topology-svg"
      viewBox={`0 0 ${VIEW_W} ${layout.viewH}`}
      preserveAspectRatio="xMidYMid meet"
      role="img"
      aria-label={t("topology.clusterSvgAria")}
    >
      <defs>
        <pattern id="topology-grid" width="28" height="28" patternUnits="userSpaceOnUse">
          <path
            d="M 28 0 L 0 0 0 28"
            fill="none"
            stroke="#152033"
            strokeWidth="0.7"
            opacity="0.72"
          />
        </pattern>
        <radialGradient id="topology-glow" cx="50%" cy="10%" r="78%">
          <stop offset="0%" stopColor="#0ea5e9" stopOpacity="0.10" />
          <stop offset="55%" stopColor="#0b1c30" stopOpacity="0.04" />
          <stop offset="100%" stopColor="#090D14" stopOpacity="0" />
        </radialGradient>
        <linearGradient id="director-card" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stopColor="#16263e" />
          <stop offset="100%" stopColor="#0c1626" />
        </linearGradient>
        <linearGradient id="cell-card" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stopColor="#122036" />
          <stop offset="100%" stopColor="#0d1726" />
        </linearGradient>
      </defs>

      <rect width={VIEW_W} height={layout.viewH} fill="url(#topology-grid)" rx="10" />
      <rect width={VIEW_W} height={layout.viewH} fill="url(#topology-glow)" rx="10" />

      {/* Control plane band */}
      <rect
        x="16"
        y="4"
        width={VIEW_W - 32}
        height={CONTROL_BAND_H}
        rx="12"
        fill="#0a1626"
        fillOpacity="0.56"
        stroke="#213b57"
        strokeWidth="0.9"
        strokeDasharray="4 5"
      />
      <text x="30" y="24" className="topology-control-kicker">
        {t("topology.controlPlaneKicker")}
      </text>
      <text x="30" y="40" className="topology-control-sub">
        {t("topology.controlPlaneTag")}
      </text>

      {/* Control plane dashed bus: Director -> every Cell */}
      {layout.items.length > 0 && (
        <>
          <path
            d={`M ${DIR_CX} ${DIR_Y + DIR_H} L ${DIR_CX} ${CONTROL_BUS_Y}`}
            className={`topology-control-edge ${
              chain.directorSelected || chain.cellIds.size > 0 ? "chain" : ""
            }`}
          />
          {busEnd > busStart && (
            <path
              d={`M ${busStart} ${CONTROL_BUS_Y} L ${busEnd} ${CONTROL_BUS_Y}`}
              className={`topology-control-edge ${
                chain.directorSelected || chain.cellIds.size > 0 ? "chain" : ""
              } ${chain.dimData && !chain.directorSelected ? "dimmed" : ""}`}
            />
          )}
          <circle
            cx={DIR_CX}
            cy={DIR_Y + DIR_H}
            r="2.4"
            fill={STATUS_COLORS[directorStatus]}
          />
          {layout.items.map((item, index) => {
            const inChain = chain.cellIds.has(item.cell.cell_id);
            const anchor = linkAnchor(item, index);
            return (
              <g key={`cluster-control-${item.cell.cell_id}`}>
                <path
                  d={anchor.path}
                  className={`topology-control-edge ${inChain ? "chain" : ""} ${
                    chain.dimData && !inChain ? "dimmed" : ""
                  }`}
                />
                <circle
                  cx={anchor.ax}
                  cy={anchor.ay}
                  r="2.2"
                  fill={inChain ? "#7dd3fc" : "#6d8fb5"}
                  opacity={chain.dimData && !inChain ? 0.25 : 0.9}
                />
              </g>
            );
          })}
        </>
      )}

      {/* Director node */}
      <g
        role="button"
        tabIndex={0}
        aria-label={t("topology.directorNodeAria")}
        className={`topology-node director-node ${
          chain.directorSelected ? "selected in-chain" : ""
        }`}
        onClick={() => onSelect({ kind: "director", id: "director" })}
        onKeyDown={(event) =>
          onKeySelect(event, () => onSelect({ kind: "director", id: "director" }))
        }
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
          className="node-card"
        />
        <rect
          x={DIR_X + 12}
          y={DIR_Y}
          width={DIR_W - 24}
          height="2.5"
          rx="1.25"
          fill="#38bdf8"
          opacity="0.85"
        />
        <circle
          cx={DIR_X + 24}
          cy={DIR_Y + 23}
          r="7"
          fill="#0b1220"
          stroke={STATUS_COLORS[directorStatus]}
          strokeWidth="2"
        />
        <circle
          cx={DIR_X + 24}
          cy={DIR_Y + 23}
          r="2.4"
          fill={STATUS_COLORS[directorStatus]}
          className="status-core-pulse"
        />
        <text x={DIR_X + 40} y={DIR_Y + 21} className="svg-node-title">
          DIRECTOR
        </text>
        <text
          x={DIR_X + DIR_W - 14}
          y={DIR_Y + 20}
          textAnchor="end"
          className="svg-node-micro"
        >
          {t("topology.directorMeta", {
            version: status.version,
            routes: formatCount(status.routes.length),
            leases: formatCount(status.active_leases),
          })}
        </text>
        <text x={DIR_X + 40} y={DIR_Y + 37} className="topology-director-sub">
          {t("topology.directorControlSub")}
        </text>
      </g>

      {/* Cell matrix */}
      {layout.items.map((item) => {
        const { cell } = item;
        const statusKind = cellStatus(cell);
        const color = STATUS_COLORS[statusKind];
        const isSelected = selected?.kind === "cell" && selected.id === cell.cell_id;
        const inChain = chain.cellIds.has(cell.cell_id);
        const badgeText = t(CELL_BADGE_KEYS[statusKind]);
        const badgeW = Math.max(66, estimateTextWidth(badgeText, 7) + 20);
        const ratio = cell.capacity > 0 ? Math.min(1, cell.active_splices / cell.capacity) : 0;
        const barX = item.x + 16;
        const barW = item.w - 32;
        const fillW = cell.active_splices > 0 ? Math.max(3, barW * ratio) : 0;
        const metric = cellMetrics?.[cell.cell_id];
        const statGap = 6;
        const statW = (item.w - 32 - statGap * 4) / 5;
        const stats = [
          {
            label: t("topology.statSplicesTotal"),
            value: metric ? formatCount(metric.splicesCreatedTotal) : "—",
          },
          {
            label: t("topology.statControls"),
            value: metric ? formatCount(metric.controls) : "—",
          },
          {
            label: t("topology.statEndpoints"),
            value: formatCount(cell.endpoints.length),
          },
          {
            label: t("topology.statBytes"),
            value: metric ? `${formatCompact(metric.bytesTotal)} B` : "—",
          },
          {
            label: t("topology.statRate"),
            value: metric ? formatBytesRate(metric.bytesRate) : "—",
          },
        ];
        const linkText = t("topology.openConnections");
        const linkW = estimateTextWidth(linkText, 6.9) + 16;
        const linkX = item.x + item.w - 14 - linkW;
        const linkY = item.y + item.h - 19;
        return (
          <g
            key={`cluster-cell-${cell.cell_id}`}
            role="button"
            tabIndex={0}
            aria-label={t("topology.cellAria", { id: cell.cell_id })}
            className={`topology-node cluster-cell-node status-${statusKind} ${
              isSelected ? "selected" : inChain ? "in-chain" : ""
            } ${chain.dimData && !inChain ? "dimmed" : ""}`}
            onClick={() => onSelect({ kind: "cell", id: cell.cell_id })}
            onKeyDown={(event) =>
              onKeySelect(event, () =>
                onSelect({ kind: "cell", id: cell.cell_id }),
              )
            }
          >
            <rect
              x={item.x}
              y={item.y}
              width={item.w}
              height={item.h}
              rx="12"
              fill="url(#cell-card)"
              stroke={
                isSelected
                  ? "#38bdf8"
                  : statusKind === "draining"
                    ? "#b7791f"
                    : statusKind === "unhealthy"
                      ? color
                      : "#24344d"
              }
              strokeWidth={isSelected ? 1.8 : 1.1}
              className="node-card"
            />
            {statusKind === "draining" && (
              <rect
                x={item.x}
                y={item.y}
                width={item.w}
                height={item.h}
                rx="12"
                fill="#f59e0b"
                fillOpacity="0.07"
                pointerEvents="none"
              />
            )}
            <rect
              x={item.x}
              y={item.y}
              width="3.5"
              height={item.h}
              rx="1.7"
              fill={color}
            />
            <circle cx={item.x + 22} cy={item.y + 22} r="4.5" fill={color} />
            {statusKind === "healthy" && (
              <circle
                cx={item.x + 22}
                cy={item.y + 22}
                r="8.5"
                fill="none"
                stroke={color}
                strokeWidth="1"
                className="node-pulse"
              />
            )}
            <text x={item.x + 36} y={item.y + 24} className="svg-node-title">
              {cell.cell_id}
            </text>
            <g className={`cluster-status-badge ${statusKind}`}>
              <rect
                x={item.x + item.w - 14 - badgeW}
                y={item.y + 10}
                width={badgeW}
                height="17"
                rx="8.5"
                fill={color}
                fillOpacity="0.11"
                stroke={color}
                strokeOpacity="0.38"
                strokeWidth="0.8"
              />
              <circle
                cx={item.x + item.w - 14 - badgeW + 9}
                cy={item.y + 18.5}
                r="2.4"
                fill={color}
              />
              <text
                x={item.x + item.w - 14 - badgeW / 2 + 4}
                y={item.y + 21}
                textAnchor="middle"
                className="cluster-status-text"
                fill={color}
              >
                {badgeText}
              </text>
            </g>
            <text x={item.x + 36} y={item.y + 40} className="svg-node-sub">
              {t("topology.cellEpochSub", {
                epoch: cell.epoch,
                blind: t("topology.blindRelay"),
              })}
            </text>
            <text x={barX} y={item.y + 59} className="svg-node-micro">
              {t("topology.splices", {
                active: formatCount(cell.active_splices),
                capacity: formatCount(cell.capacity),
              })}
            </text>
            <text
              x={item.x + item.w - 16}
              y={item.y + 59}
              textAnchor="end"
              className="svg-node-micro"
            >
              {(ratio * 100).toFixed(1)}%
            </text>
            <rect
              x={barX}
              y={item.y + 65}
              width={barW}
              height="5"
              rx="2.5"
              fill="#1b2940"
            />
            <rect
              x={barX}
              y={item.y + 65}
              width={fillW}
              height="5"
              rx="2.5"
              fill={color}
            />
            {stats.map((stat, index) => {
              const sx = barX + index * (statW + statGap);
              return (
                <g key={`cluster-stat-${cell.cell_id}-${index}`}>
                  <text x={sx} y={item.y + 84} className="cluster-stat-label">
                    {stat.label}
                  </text>
                  <text x={sx} y={item.y + 96} className="cluster-stat-value">
                    {stat.value}
                  </text>
                </g>
              );
            })}
            <g
              className="cluster-cell-link"
              role="button"
              tabIndex={-1}
              aria-label={t("topology.openConnectionsAria", { id: cell.cell_id })}
              onClick={(event) => {
                event.stopPropagation();
                onOpenConnections(cell.cell_id);
              }}
              onKeyDown={(event) => {
                event.stopPropagation();
                onKeySelect(event, () => onOpenConnections(cell.cell_id));
              }}
            >
              <rect
                x={linkX}
                y={linkY}
                width={linkW}
                height="14"
                rx="7"
                fill="#0b2135"
                stroke="#235478"
                strokeWidth="0.8"
              />
              <text
                x={linkX + linkW / 2}
                y={linkY + 9.6}
                textAnchor="middle"
                className="cluster-cell-link-text"
              >
                {linkText}
              </text>
            </g>
          </g>
        );
      })}
    </svg>
  );
}

/* ───────────────────────── View 2: Client connections ───────────────────────── */

interface ClientCardLayout {
  lease: LeaseView;
  endpointId: string;
  active: boolean;
  x: number;
  y: number;
  w: number;
  h: number;
}

interface OverflowGroupLayout {
  endpointId: string;
  count: number;
  active: boolean;
  hiddenLeases: LeaseView[];
  x: number;
  y: number;
  w: number;
  h: number;
}

interface EndpointCardLayout {
  endpointId: string;
  cellId: string;
  epoch: number;
  leases: LeaseView[];
  activeLeases: LeaseView[];
  inactiveLeases: LeaseView[];
  active: boolean;
  stale: boolean;
  hasRoute: boolean;
  x: number;
  y: number;
  w: number;
  h: number;
}

interface ClientBlockLayout {
  cell: CellView;
  cellTop: number;
  centerY: number;
  clientCards: ClientCardLayout[];
  overflowGroups: OverflowGroupLayout[];
  endpoints: EndpointCardLayout[];
}

function buildClientBlocks(
  status: AdminStatusResponse,
  visibleCells: CellView[],
): { blocks: ClientBlockLayout[]; viewH: number } {
  const sortedCells = [...visibleCells].sort((a, b) => a.cell_id.localeCompare(b.cell_id));
  const drafts = sortedCells.map((cell) => {
    const cellLeases = (status.leases ?? [])
      .filter((lease) => lease.cell_id === cell.cell_id)
      .sort(leaseSort);
    const endpointIds = Array.from(
      new Set([
        ...status.routes
          .filter((route) => route.cell_id === cell.cell_id)
          .map((route) => route.endpoint_id),
        ...cell.endpoints,
        ...cellLeases.map((lease) => lease.endpoint_id),
      ]),
    ).sort();

    const groups = endpointIds.map((endpointId) => {
      const leases = cellLeases.filter((lease) => lease.endpoint_id === endpointId);
      const visible = leases.slice(0, FLOW_MAX_VISIBLE_PER_ENDPOINT);
      const hidden = leases.slice(FLOW_MAX_VISIBLE_PER_ENDPOINT);
      return { endpointId, leases, visible, hidden };
    });

    let leftHeight = 0;
    groups.forEach((group, index) => {
      if (group.leases.length === 0) {
        return;
      }
      const cardsHeight =
        group.visible.length * FLOW_CLIENT_H +
        Math.max(0, group.visible.length - 1) * FLOW_CLIENT_GAP;
      const overflowHeight =
        group.hidden.length > 0 ? FLOW_OVERFLOW_GAP + FLOW_OVERFLOW_H : 0;
      leftHeight += cardsHeight + overflowHeight;
      if (index < groups.length - 1) {
        leftHeight += FLOW_ENDPOINT_GROUP_GAP;
      }
    });
    // Remove trailing group gap when final groups have no leases.
    const groupsWithLeases = groups.filter((group) => group.leases.length > 0);
    if (groupsWithLeases.length > 0) {
      leftHeight = 0;
      groupsWithLeases.forEach((group, index) => {
        const cardsHeight =
          group.visible.length * FLOW_CLIENT_H +
          Math.max(0, group.visible.length - 1) * FLOW_CLIENT_GAP;
        leftHeight += cardsHeight;
        if (group.hidden.length > 0) {
          leftHeight += FLOW_OVERFLOW_GAP + FLOW_OVERFLOW_H;
        }
        if (index < groupsWithLeases.length - 1) {
          leftHeight += FLOW_ENDPOINT_GROUP_GAP;
        }
      });
    }

    const endpoints = endpointIds.map((endpointId) => {
      const info = endpointLinkInfo(endpointId, cell.cell_id, status);
      const route = info.route;
      const epoch = route?.epoch ?? cell.epoch;
      return {
        endpointId,
        cellId: cell.cell_id,
        epoch,
        leases: info.leases,
        activeLeases: info.activeLeases,
        inactiveLeases: info.inactiveLeases,
        active: info.active,
        stale: info.stale,
        hasRoute: info.hasRoute,
        x: FLOW_RIGHT_X,
        y: 0,
        w: FLOW_RIGHT_W,
        h: FLOW_END_H,
      };
    });
    const rightHeight =
      endpoints.length === 0
        ? 0
        : endpoints.length * FLOW_END_H + (endpoints.length - 1) * FLOW_END_GAP;
    const blockHeight = Math.max(FLOW_CELL_H, leftHeight, rightHeight);
    return {
      cell,
      cellLeases,
      groups,
      groupsWithLeases,
      endpoints,
      leftHeight,
      rightHeight,
      blockHeight,
    };
  });

  const totalHeight =
    drafts.reduce((sum, block) => sum + block.blockHeight, 0) +
    Math.max(0, drafts.length - 1) * FLOW_BLOCK_GAP;
  const viewH = Math.max(FLOW_MIN_H, FLOW_DATA_TOP + totalHeight + FLOW_BOTTOM);
  const available = viewH - FLOW_BOTTOM - FLOW_DATA_TOP;
  let cursor = FLOW_DATA_TOP + Math.max(0, (available - totalHeight) / 2);

  const blocks: ClientBlockLayout[] = drafts.map((draft) => {
    const centerY = cursor + draft.blockHeight / 2;
    const cellTop = centerY - FLOW_CELL_H / 2;
    const leftStart = centerY - draft.leftHeight / 2;
    const clientCards: ClientCardLayout[] = [];
    const overflowGroups: OverflowGroupLayout[] = [];
    let leftCursor = leftStart;
    for (const group of draft.groupsWithLeases) {
      for (const lease of group.visible) {
        clientCards.push({
          lease,
          endpointId: group.endpointId,
          active: leaseLinkInfo(lease, status.cells, status.routes).active,
          x: FLOW_LEFT_X,
          y: leftCursor,
          w: FLOW_LEFT_W,
          h: FLOW_CLIENT_H,
        });
        leftCursor += FLOW_CLIENT_H + FLOW_CLIENT_GAP;
      }
      // Remove the last card gap before optional overflow or next group.
      leftCursor -= FLOW_CLIENT_GAP;
      if (group.hidden.length > 0) {
        leftCursor += FLOW_OVERFLOW_GAP;
        const fullWidth = 172;
        overflowGroups.push({
          endpointId: group.endpointId,
          count: group.hidden.length,
          active: group.hidden.some((lease) =>
            leaseLinkInfo(lease, status.cells, status.routes).active,
          ),
          hiddenLeases: group.hidden,
          x: FLOW_LEFT_X + (FLOW_LEFT_W - fullWidth) / 2,
          y: leftCursor,
          w: fullWidth,
          h: FLOW_OVERFLOW_H,
        });
        leftCursor += FLOW_OVERFLOW_H;
      }
      leftCursor += FLOW_ENDPOINT_GROUP_GAP;
    }
    const rightStart = centerY - draft.rightHeight / 2;
    const endpoints = draft.endpoints.map((endpoint, index) => ({
      ...endpoint,
      y: rightStart + index * (FLOW_END_H + FLOW_END_GAP),
    }));
    const block: ClientBlockLayout = {
      cell: draft.cell,
      cellTop,
      centerY,
      clientCards,
      overflowGroups,
      endpoints,
    };
    cursor += draft.blockHeight + FLOW_BLOCK_GAP;
    return block;
  });

  return { blocks, viewH };
}

function ClientConnections({
  status,
  selected,
  onSelect,
  chain,
  cellFilter,
  cellMetrics,
}: {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  chain: ChainState;
  cellFilter: "all" | string;
  cellMetrics?: Record<string, CellMetricView>;
}) {
  const { t, locale } = useI18n();
  const now = status.server_time_unix_ms;
  const visibleCells =
    cellFilter === "all"
      ? status.cells
      : status.cells.filter((cell) => cell.cell_id === cellFilter);
  const { blocks, viewH } = useMemo(
    () => buildClientBlocks(status, visibleCells),
    [status, visibleCells],
  );

  return (
    <svg
      className="topology-svg clients-topology-svg"
      viewBox={`0 0 ${VIEW_W} ${viewH}`}
      preserveAspectRatio="xMidYMid meet"
      role="img"
      aria-label={t("topology.clientsSvgAria")}
    >
      <defs>
        <pattern id="topology-grid" width="28" height="28" patternUnits="userSpaceOnUse">
          <path
            d="M 28 0 L 0 0 0 28"
            fill="none"
            stroke="#152033"
            strokeWidth="0.7"
            opacity="0.72"
          />
        </pattern>
        <radialGradient id="topology-glow" cx="50%" cy="10%" r="78%">
          <stop offset="0%" stopColor="#0ea5e9" stopOpacity="0.10" />
          <stop offset="55%" stopColor="#0b1c30" stopOpacity="0.04" />
          <stop offset="100%" stopColor="#090D14" stopOpacity="0" />
        </radialGradient>
        <linearGradient id="client-card" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stopColor="#101e32" />
          <stop offset="100%" stopColor="#0b1524" />
        </linearGradient>
        <linearGradient id="hub-card" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stopColor="#14263e" />
          <stop offset="100%" stopColor="#0d1728" />
        </linearGradient>
        <linearGradient id="endpoint-card" x1="0" y1="0" x2="1" y2="1">
          <stop offset="0%" stopColor="#101f34" />
          <stop offset="100%" stopColor="#0c1625" />
        </linearGradient>
        <marker
          id="topo-arrow-flow"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="5.5"
          markerHeight="5.5"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#38bdf8" />
        </marker>
        <marker
          id="topo-arrow-chain"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="6"
          markerHeight="6"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#e0f7ff" />
        </marker>
        <marker
          id="topo-arrow-idle"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="5"
          markerHeight="5"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#4d6580" />
        </marker>
        <marker
          id="topo-arrow-stale"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="5"
          markerHeight="5"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#5b6b80" />
        </marker>
      </defs>

      <rect width={VIEW_W} height={viewH} fill="url(#topology-grid)" rx="10" />
      <rect width={VIEW_W} height={viewH} fill="url(#topology-glow)" rx="10" />

      {/* Top semantic caption */}
      <text x={FLOW_LEFT_X} y={FLOW_TOP_TAG_Y} className="topology-control-kicker">
        {t("topology.zeroInboundTag")}
      </text>
      <text
        x={VIEW_W - 20}
        y={FLOW_TOP_TAG_Y}
        textAnchor="end"
        className="topology-column-tag"
      >
        {t("topology.dataPlaneTag")}
      </text>
      <line
        x1="20"
        y1={FLOW_HEADER_DIVIDER_Y}
        x2={VIEW_W - 20}
        y2={FLOW_HEADER_DIVIDER_Y}
        stroke="#182a40"
        strokeWidth="0.9"
      />

      {/* Column headers */}
      <text x={FLOW_LEFT_X} y={FLOW_HEAD_Y} className="topology-column-label">
        {t("topology.clientsColLeft")}
      </text>
      <text x={FLOW_LEFT_X} y={FLOW_HEAD_SUB_Y} className="topology-column-sub">
        {t("topology.clientsColLeftSub")}
      </text>
      <text
        x={FLOW_CELL_X + FLOW_CELL_W / 2}
        y={FLOW_HEAD_Y}
        textAnchor="middle"
        className="topology-column-label"
      >
        {t("topology.clientsColHub")}
      </text>
      <text
        x={FLOW_CELL_X + FLOW_CELL_W / 2}
        y={FLOW_HEAD_SUB_Y}
        textAnchor="middle"
        className="topology-column-sub"
      >
        {t("topology.clientsColHubSub")}
      </text>
      <text
        x={FLOW_RIGHT_X + FLOW_RIGHT_W}
        y={FLOW_HEAD_Y}
        textAnchor="end"
        className="topology-column-label"
      >
        {t("topology.clientsColRight")}
      </text>
      <text
        x={FLOW_RIGHT_X + FLOW_RIGHT_W}
        y={FLOW_HEAD_SUB_Y}
        textAnchor="end"
        className="topology-column-sub"
      >
        {t("topology.clientsColRightSub")}
      </text>
      <text
        x={(FLOW_LEFT_X + FLOW_LEFT_W + FLOW_CELL_X) / 2}
        y={FLOW_HEAD_Y + 1}
        textAnchor="middle"
        className="topology-column-arrow"
        aria-hidden="true"
      >
        ──▶
      </text>
      <text
        x={(FLOW_CELL_X + FLOW_CELL_W + FLOW_RIGHT_X + FLOW_RIGHT_W) / 2}
        y={FLOW_HEAD_Y + 1}
        textAnchor="middle"
        className="topology-column-arrow"
        aria-hidden="true"
      >
        ◀──
      </text>
      <line
        x1="20"
        y1={FLOW_DATA_DIVIDER_Y}
        x2={VIEW_W - 20}
        y2={FLOW_DATA_DIVIDER_Y}
        stroke="#182a40"
        strokeWidth="0.9"
      />

      {/* Flow lines behind cards */}
      {blocks.map((block) => {
        const hubLeft = FLOW_CELL_X;
        const hubRight = FLOW_CELL_X + FLOW_CELL_W;
        const clientTotal = block.clientCards.length + block.overflowGroups.length;
        const endpointTotal = block.endpoints.length;
        const hubOffset = (index: number, total: number, max: number) =>
          total <= 1 ? 0 : clamp((index - (total - 1) / 2) * 6, -max, max);
        return (
          <g key={`client-flows-${block.cell.cell_id}`}>
            {block.clientCards.map((card, index) => {
              const inChain = chain.leaseIds.has(card.lease.lease_id);
              const y2 =
                block.centerY +
                hubOffset(
                  index + block.overflowGroups.length,
                  clientTotal,
                  FLOW_CELL_H / 2 - 14,
                );
              const d = flowPath(
                card.x + card.w,
                card.y + card.h / 2,
                hubLeft - 4,
                y2,
              );
              return (
                <g
                  key={`client-flow-${card.lease.lease_id}`}
                  className={`topology-flow-group ${card.active ? "" : "stale"} ${
                    inChain ? "in-chain" : ""
                  } ${chain.dimData && !inChain ? "dimmed" : ""}`}
                >
                  <path
                    d={d}
                    className={card.active ? "topology-flow-base" : "topology-flow-stale"}
                    markerEnd={
                      inChain
                        ? "url(#topo-arrow-chain)"
                        : card.active
                          ? "url(#topo-arrow-flow)"
                          : "url(#topo-arrow-stale)"
                    }
                  />
                  {card.active && <path d={d} className="topology-flow-pulse" />}
                </g>
              );
            })}
            {block.overflowGroups.map((group, index) => {
              const inChain =
                (selected?.kind === "cell" && selected.id === block.cell.cell_id) ||
                (selected?.kind === "endpoint" && selected.id === group.endpointId) ||
                (selected?.kind === "lease" &&
                  group.hiddenLeases.some((lease) =>
                    chain.leaseIds.has(lease.lease_id),
                  ));
              const d = flowPath(
                group.x + group.w,
                group.y + group.h / 2,
                hubLeft - 4,
                block.centerY +
                  hubOffset(index, clientTotal, FLOW_CELL_H / 2 - 14),
              );
              return (
                <g
                  key={`client-overflow-flow-${block.cell.cell_id}-${group.endpointId}`}
                  className={`topology-flow-group ${group.active ? "" : "stale"} ${
                    inChain ? "in-chain" : ""
                  } ${chain.dimData && !inChain ? "dimmed" : ""}`}
                >
                  <path
                    d={d}
                    className={
                      group.active ? "topology-flow-base" : "topology-flow-stale"
                    }
                    markerEnd={
                      inChain
                        ? "url(#topo-arrow-chain)"
                        : group.active
                          ? "url(#topo-arrow-flow)"
                          : "url(#topo-arrow-stale)"
                    }
                  />
                  {group.active && <path d={d} className="topology-flow-pulse" />}
                </g>
              );
            })}
            {block.endpoints.map((endpoint, index) => {
              const key = endpointKey(endpoint.cellId, endpoint.endpointId);
              const inChain = chain.endpointKeys.has(key);
              const y2 =
                block.centerY +
                hubOffset(index, endpointTotal, FLOW_CELL_H / 2 - 16);
              const d = flowPath(
                endpoint.x,
                endpoint.y + endpoint.h / 2,
                hubRight + 4,
                y2,
              );
              if (endpoint.active) {
                return (
                  <g
                    key={`endpoint-flow-${key}`}
                    className={`topology-flow-group ${inChain ? "in-chain" : ""} ${
                      chain.dimData && !inChain ? "dimmed" : ""
                    }`}
                  >
                    <path
                      d={d}
                      className="topology-flow-base"
                      markerEnd={
                        inChain ? "url(#topo-arrow-chain)" : "url(#topo-arrow-flow)"
                      }
                    />
                    <path d={d} className="topology-flow-pulse" />
                  </g>
                );
              }
              const stale = endpoint.stale;
              return (
                <path
                  key={`endpoint-flow-${key}`}
                  d={d}
                  className={`${stale ? "topology-flow-stale" : "topology-flow-idle"} ${
                    inChain ? "chain" : ""
                  } ${chain.dimData && !inChain ? "dimmed" : ""}`}
                  markerEnd={
                    inChain
                      ? "url(#topo-arrow-chain)"
                      : stale
                        ? "url(#topo-arrow-stale)"
                        : "url(#topo-arrow-idle)"
                  }
                />
              );
            })}
          </g>
        );
      })}

      {/* Blocks */}
      {blocks.map((block) => {
        const { cell } = block;
        const statusKind = cellStatus(cell);
        const color = STATUS_COLORS[statusKind];
        const isSelectedCell =
          selected?.kind === "cell" && selected.id === cell.cell_id;
        const inChainCell = chain.cellIds.has(cell.cell_id);
        const ratio = cell.capacity > 0 ? Math.min(1, cell.active_splices / cell.capacity) : 0;
        const activeLeaseCount = (status.leases ?? []).filter(
          (lease) =>
            lease.cell_id === cell.cell_id &&
            isLeaseActive(lease, status),
        ).length;
        const totalCellLeases = (status.leases ?? []).filter(
          (lease) => lease.cell_id === cell.cell_id,
        ).length;
        const metric = cellMetrics?.[cell.cell_id];
        const hubBadgeText = t(CELL_BADGE_KEYS[statusKind]);
        const hubBadgeW = Math.max(54, estimateTextWidth(hubBadgeText, 5.8) + 13);
        return (
          <g key={`client-block-${cell.cell_id}`}>
            {/* Dialer client cards */}
            {block.clientCards.map((card) => {
              const { lease } = card;
              const isSelected =
                selected?.kind === "lease" && selected.id === lease.lease_id;
              const inChain = chain.leaseIds.has(lease.lease_id);
              const ttl = formatTtl(lease.expires_at_unix_ms, now, locale);
              const subject = truncateLabel(lease.subject, 24);
              const meta = t("topology.leaseMeta", {
                id: tailId(lease.lease_id, 6),
                endpoint: truncateLabel(lease.endpoint_id, 18),
              });
              const stateLabel = card.active
                ? t("topology.leaseLinkActive")
                : t("topology.leaseLinkInactive");
              return (
                <g
                  key={`lease-${lease.lease_id}`}
                  role="button"
                  tabIndex={0}
                  aria-label={t("topology.leaseAria", {
                    id: lease.lease_id,
                    subject: lease.subject,
                    endpoint: lease.endpoint_id,
                  })}
                  className={`lease-card ${card.active ? "active" : "stale"} ${
                    isSelected ? "selected" : ""
                  } ${inChain ? "in-chain" : ""} ${
                    chain.dimData && !inChain ? "dimmed" : ""
                  }`}
                  onClick={() => onSelect({ kind: "lease", id: lease.lease_id })}
                  onKeyDown={(event) =>
                    onKeySelect(event, () =>
                      onSelect({ kind: "lease", id: lease.lease_id }),
                    )
                  }
                >
                  <rect
                    x={card.x}
                    y={card.y}
                    width={card.w}
                    height={card.h}
                    rx="8"
                    fill={isSelected ? "#102a44" : card.active ? "#0d1a2b" : "#0b111a"}
                    stroke={
                      isSelected
                        ? "#38bdf8"
                        : inChain
                          ? "#2e7ba6"
                          : card.active
                            ? "#1f4463"
                            : "#2a3546"
                    }
                    strokeWidth={isSelected ? 1.7 : 1}
                    className="lease-card-bg"
                  />
                  {card.active && (
                    <rect
                      x={card.x}
                      y={card.y + 5}
                      width="2.5"
                      height={card.h - 10}
                      rx="1.25"
                      fill="#38bdf8"
                    />
                  )}
                  <circle
                    cx={card.x + 13}
                    cy={card.y + card.h / 2}
                    r="2.9"
                    fill={card.active ? "#38bdf8" : "#5c6a7d"}
                  />
                  {card.active && (
                    <circle
                      cx={card.x + 13}
                      cy={card.y + card.h / 2}
                      r="6.4"
                      fill="none"
                      stroke="#38bdf8"
                      strokeWidth="0.9"
                      className="node-pulse"
                    />
                  )}
                  <text
                    x={card.x + 24}
                    y={card.y + 11}
                    className={`topology-lease-subject ${card.active ? "" : "stale"}`}
                  >
                    {subject}
                  </text>
                  <text
                    x={card.x + card.w - 12}
                    y={card.y + 11}
                    textAnchor="end"
                    className={`topology-lease-ttl ${card.active ? "" : "stale"}`}
                  >
                    {t("topology.leaseTtl", { ttl })}
                  </text>
                  <text
                    x={card.x + 24}
                    y={card.y + 22.5}
                    className={`topology-lease-meta ${card.active ? "" : "stale"}`}
                  >
                    {meta}
                  </text>
                  <text
                    x={card.x + card.w - 12}
                    y={card.y + 22.5}
                    textAnchor="end"
                    className={`topology-lease-state ${card.active ? "active" : "stale"}`}
                  >
                    {stateLabel}
                  </text>
                </g>
              );
            })}

            {/* Aggregated leases per endpoint */}
            {block.overflowGroups.map((group) => {
              const inChain =
                (selected?.kind === "cell" && selected.id === cell.cell_id) ||
                (selected?.kind === "endpoint" && selected.id === group.endpointId) ||
                (selected?.kind === "lease" &&
                  group.hiddenLeases.some((lease) =>
                    chain.leaseIds.has(lease.lease_id),
                  ));
              return (
                <g
                  key={`overflow-${cell.cell_id}-${group.endpointId}`}
                  role="button"
                  tabIndex={0}
                  aria-label={t("topology.moreLeasesAria", {
                    count: group.count,
                    endpoint: group.endpointId,
                  })}
                  className={`topology-overflow-capsule ${group.active ? "" : "stale"} ${
                    inChain ? "in-chain" : ""
                  } ${chain.dimData && !inChain ? "dimmed" : ""}`}
                  onClick={() =>
                    onSelect({ kind: "endpoint", id: group.endpointId })
                  }
                  onKeyDown={(event) =>
                    onKeySelect(event, () =>
                      onSelect({ kind: "endpoint", id: group.endpointId }),
                    )
                  }
                >
                  <rect
                    x={group.x}
                    y={group.y}
                    width={group.w}
                    height={group.h}
                    rx={group.h / 2}
                    fill="#0b1728"
                    stroke={inChain ? "#38bdf8" : group.active ? "#244b6a" : "#2a3546"}
                    strokeWidth="0.9"
                    className="topology-overflow-bg"
                  />
                  <text
                    x={group.x + group.w / 2}
                    y={group.y + 10.2}
                    textAnchor="middle"
                    className={`topology-overflow-text ${group.active ? "" : "stale"}`}
                  >
                    {t("topology.moreLeases", { count: group.count })}
                  </text>
                </g>
              );
            })}

            {/* Cell splice hub */}
            <g
              role="button"
              tabIndex={0}
              aria-label={t("topology.hubAria", { id: cell.cell_id })}
              className={`topology-node client-hub-node status-${statusKind} ${
                isSelectedCell ? "selected" : inChainCell ? "in-chain" : ""
              } ${chain.dimData && !inChainCell ? "dimmed" : ""}`}
              onClick={() => onSelect({ kind: "cell", id: cell.cell_id })}
              onKeyDown={(event) =>
                onKeySelect(event, () =>
                  onSelect({ kind: "cell", id: cell.cell_id }),
                )
              }
            >
              <rect
                x={FLOW_CELL_X}
                y={block.cellTop}
                width={FLOW_CELL_W}
                height={FLOW_CELL_H}
                rx="12"
                fill="url(#hub-card)"
                stroke={
                  isSelectedCell
                    ? "#38bdf8"
                    : statusKind === "draining"
                      ? "#b7791f"
                      : statusKind === "unhealthy"
                        ? color
                        : "#24344d"
                }
                strokeWidth={isSelectedCell ? 1.8 : 1.1}
                className="node-card"
              />
              {statusKind === "draining" && (
                <rect
                  x={FLOW_CELL_X}
                  y={block.cellTop}
                  width={FLOW_CELL_W}
                  height={FLOW_CELL_H}
                  rx="12"
                  fill="#f59e0b"
                  fillOpacity="0.07"
                  pointerEvents="none"
                />
              )}
              <rect
                x={FLOW_CELL_X}
                y={block.cellTop}
                width="3.5"
                height={FLOW_CELL_H}
                rx="1.7"
                fill={color}
              />
              <circle
                cx={FLOW_CELL_X + 20}
                cy={block.cellTop + 17}
                r="4.3"
                fill={color}
              />
              {statusKind === "healthy" && (
                <circle
                  cx={FLOW_CELL_X + 20}
                  cy={block.cellTop + 17}
                  r="8"
                  fill="none"
                  stroke={color}
                  strokeWidth="0.9"
                  className="node-pulse"
                />
              )}
              <text
                x={FLOW_CELL_X + 32}
                y={block.cellTop + 21}
                className="svg-node-title"
              >
                {cell.cell_id}
              </text>
              <g className={`cluster-status-badge hub ${statusKind}`}>
                <rect
                  x={FLOW_CELL_X + FLOW_CELL_W - 12 - hubBadgeW}
                  y={block.cellTop + 8}
                  width={hubBadgeW}
                  height="16"
                  rx="8"
                  fill={color}
                  fillOpacity="0.11"
                  stroke={color}
                  strokeOpacity="0.38"
                  strokeWidth="0.8"
                />
                <text
                  x={FLOW_CELL_X + FLOW_CELL_W - 12 - hubBadgeW / 2}
                  y={block.cellTop + 18.2}
                  textAnchor="middle"
                  className="cluster-status-text"
                  fill={color}
                >
                  {hubBadgeText}
                </text>
              </g>
              <text
                x={FLOW_CELL_X + 14}
                y={block.cellTop + 35}
                className="svg-node-sub"
              >
                {t("topology.hubEpochSub", {
                  epoch: cell.epoch,
                  blind: t("topology.blindRelay"),
                })}
              </text>
              <text
                x={FLOW_CELL_X + 14}
                y={block.cellTop + 49}
                className="svg-node-micro"
              >
                {t("topology.splices", {
                  active: formatCount(cell.active_splices),
                  capacity: formatCount(cell.capacity),
                })}
              </text>
              <text
                x={FLOW_CELL_X + FLOW_CELL_W - 14}
                y={block.cellTop + 49}
                textAnchor="end"
                className="svg-node-micro"
              >
                {(ratio * 100).toFixed(1)}%
              </text>
              <rect
                x={FLOW_CELL_X + 14}
                y={block.cellTop + 53}
                width={FLOW_CELL_W - 28}
                height="4"
                rx="2"
                fill="#1b2940"
              />
              <rect
                x={FLOW_CELL_X + 14}
                y={block.cellTop + 53}
                width={
                  cell.active_splices > 0
                    ? Math.max(3, (FLOW_CELL_W - 28) * ratio)
                    : 0
                }
                height="4"
                rx="2"
                fill={color}
              />
              <text
                x={FLOW_CELL_X + 14}
                y={block.cellTop + 68}
                className="svg-node-micro"
              >
                {t("topology.hubLeaseSummary", {
                  active: formatCount(activeLeaseCount),
                  total: formatCount(totalCellLeases),
                })}
              </text>
              <text
                x={FLOW_CELL_X + FLOW_CELL_W - 14}
                y={block.cellTop + 68}
                textAnchor="end"
                className="svg-node-micro"
              >
                {t("topology.hubControlSummary", {
                  controls: metric ? formatCount(metric.controls) : "—",
                  endpoints: formatCount(cell.endpoints.length),
                })}
              </text>
            </g>

            {/* HostAgent client cards */}
            {block.endpoints.map((endpoint) => {
              const key = endpointKey(endpoint.cellId, endpoint.endpointId);
              const isSelected =
                selected?.kind === "endpoint" && selected.id === endpoint.endpointId;
              const inChain = chain.endpointKeys.has(key);
              const stateLabel = endpoint.active
                ? t("topology.endpointStateActive")
                : endpoint.stale
                  ? t("topology.endpointStateStale")
                  : t("topology.endpointStateIdle");
              return (
                <g
                  key={`endpoint-${key}`}
                  role="button"
                  tabIndex={0}
                  aria-label={t("topology.endpointAria", {
                    id: endpoint.endpointId,
                  })}
                  className={`topology-node endpoint-card-node ${
                    endpoint.active
                      ? "active"
                      : endpoint.stale
                        ? "stale"
                        : "idle"
                  } ${isSelected ? "selected" : ""} ${inChain ? "in-chain" : ""} ${
                    chain.dimData && !inChain ? "dimmed" : ""
                  }`}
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
                    x={endpoint.x}
                    y={endpoint.y}
                    width={endpoint.w}
                    height={endpoint.h}
                    rx="8"
                    fill={
                      endpoint.active
                        ? "#0f1c2f"
                        : endpoint.stale
                          ? "#0b111a"
                          : "#0c1522"
                    }
                    stroke={
                      isSelected
                        ? "#38bdf8"
                        : inChain
                          ? "#2e7ba6"
                          : endpoint.active
                            ? "#2b5478"
                            : endpoint.stale
                              ? "#2a3546"
                              : "#203047"
                    }
                    strokeWidth={isSelected ? 1.7 : 1}
                    className="node-card"
                  />
                  {endpoint.active && (
                    <rect
                      x={endpoint.x}
                      y={endpoint.y + 5}
                      width="2.5"
                      height={endpoint.h - 10}
                      rx="1.25"
                      fill="#38bdf8"
                    />
                  )}
                  <circle
                    cx={endpoint.x + 17}
                    cy={endpoint.y + endpoint.h / 2}
                    r="3.8"
                    fill={
                      endpoint.active
                        ? "#38bdf8"
                        : endpoint.stale
                          ? "#5c6a7d"
                          : "#475569"
                    }
                  />
                  {endpoint.active && (
                    <circle
                      cx={endpoint.x + 17}
                      cy={endpoint.y + endpoint.h / 2}
                      r="7.2"
                      fill="none"
                      stroke="#38bdf8"
                      strokeWidth="0.9"
                      className="node-pulse"
                    />
                  )}
                  <text
                    x={endpoint.x + 29}
                    y={endpoint.y + 11.5}
                    className={`svg-node-title small ${
                      endpoint.active ? "" : "muted"
                    }`}
                  >
                    {endpoint.endpointId}
                  </text>
                  <text
                    x={endpoint.x + endpoint.w - 12}
                    y={endpoint.y + 11.5}
                    textAnchor="end"
                    className={`topology-endpoint-state ${
                      endpoint.active ? "active" : endpoint.stale ? "stale" : ""
                    }`}
                  >
                    {stateLabel}
                  </text>
                  <text
                    x={endpoint.x + 29}
                    y={endpoint.y + 22}
                    className="svg-node-sub"
                  >
                    {endpoint.hasRoute
                      ? t("topology.endpointSub", {
                          cell: endpoint.cellId,
                          epoch: endpoint.epoch,
                        })
                      : t("topology.endpointSubRemoved", {
                          cell: endpoint.cellId,
                        })}
                  </text>
                </g>
              );
            })}
          </g>
        );
      })}
    </svg>
  );
}

export function Topology({
  status,
  selected,
  onSelect,
  nowUnixMs,
  cellMetrics,
}: TopologyProps) {
  const { t } = useI18n();
  const [view, setView] = useState<TopologyView>("cluster");
  const [cellFilter, setCellFilter] = useState<"all" | string>("all");
  const chain = useMemo(() => buildChain(status, selected), [status, selected]);
  const sortedCells = useMemo(
    () => [...status.cells].sort((a, b) => a.cell_id.localeCompare(b.cell_id)),
    [status.cells],
  );
  const effectiveFilter =
    cellFilter === "all" || sortedCells.some((cell) => cell.cell_id === cellFilter)
      ? cellFilter
      : "all";

  function openConnections(cellId: string): void {
    setCellFilter(cellId);
    setView("clients");
  }

  // Keep nowUnixMs used for future TTL updates; client cards receive status clock.
  void nowUnixMs;

  return (
    <div className="topology-stage" data-topology-view={view}>
      <div className="topology-viewbar">
        <div
          className="topology-view-tabs"
          role="tablist"
          aria-label={t("topology.viewSwitcherAria")}
        >
          <button
            type="button"
            role="tab"
            aria-selected={view === "cluster"}
            className={`topology-view-tab ${view === "cluster" ? "active" : ""}`}
            onClick={() => setView("cluster")}
          >
            {t("topology.viewCluster")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={view === "clients"}
            className={`topology-view-tab ${view === "clients" ? "active" : ""}`}
            onClick={() => setView("clients")}
          >
            {t("topology.viewClients")}
          </button>
        </div>
        {view === "clients" ? (
          <div
            className="topology-cell-filter"
            role="group"
            aria-label={t("topology.cellFilterAria")}
          >
            <button
              type="button"
              className={`topology-filter-chip ${
                effectiveFilter === "all" ? "active" : ""
              }`}
              aria-pressed={effectiveFilter === "all"}
              onClick={() => setCellFilter("all")}
            >
              {t("topology.filterAllCells")}
            </button>
            {sortedCells.map((cell) => (
              <button
                type="button"
                key={cell.cell_id}
                className={`topology-filter-chip ${
                  effectiveFilter === cell.cell_id ? "active" : ""
                } ${cell.draining ? "draining" : ""}`}
                aria-pressed={effectiveFilter === cell.cell_id}
                onClick={() => setCellFilter(cell.cell_id)}
              >
                {cell.draining && <i className="filter-dot draining" />}
                {cell.cell_id}
              </button>
            ))}
          </div>
        ) : (
          <span className="topology-view-note">{t("topology.viewClusterHint")}</span>
        )}
      </div>

      {status.cells.length === 0 && (
        <div className="topology-empty">
          <span className="pulse-dot unhealthy" />
          {t("topology.empty")}
        </div>
      )}

      {view === "cluster" ? (
        <>
          <ClusterTopology
            status={status}
            selected={selected}
            onSelect={onSelect}
            onOpenConnections={openConnections}
            chain={chain}
            cellMetrics={cellMetrics}
          />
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
              <i className="legend-dot control" /> {t("topology.legendControl")}
            </span>
            <span className="legend-hint">{t("topology.clusterLegendHint")}</span>
          </div>
        </>
      ) : (
        <>
          <ClientConnections
            status={status}
            selected={selected}
            onSelect={onSelect}
            chain={chain}
            cellFilter={effectiveFilter}
            cellMetrics={cellMetrics}
          />
          <div className="topology-legend">
            <span>
              <i className="legend-dot healthy" /> {t("topology.legendHealthy")}
            </span>
            <span>
              <i className="legend-dot draining" /> {t("topology.legendDraining")}
            </span>
            <span>
              <i className="legend-dot active" /> {t("topology.clientsLegendActive")}
            </span>
            <span>
              <i className="legend-dot idle" /> {t("topology.clientsLegendIdle")}
            </span>
            <span>
              <i className="legend-dot inactive" /> {t("topology.clientsLegendInactive")}
            </span>
            <span className="legend-hint">{t("topology.clientsLegendHint")}</span>
          </div>
        </>
      )}
    </div>
  );
}
