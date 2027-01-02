import type { AdminStatusResponse, CellView, LeaseView } from "../generated";
import { formatCount, formatTtl, tailId } from "../format";
import { useI18n, type MessageKey } from "../i18n";
import type { Selection } from "../types";

interface TopologyProps {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  nowUnixMs?: number;
}

const VIEW_W = 1320;
const MIN_VIEW_H = 290;
const DIR_X = 440;
const DIR_Y = 10;
const DIR_W = 440;
const DIR_H = 46;
const DIR_CX = DIR_X + DIR_W / 2;

const CONTROL_BUS_Y = 70;
const CONTROL_X = 524;
const CONTROL_STUB_DY = 14;

const HEADER_Y = 84;
const DIVIDER_Y = 92;
const DATA_TOP = 100;
const BOTTOM_RESERVE = 48;

const LEFT_X = 20;
const LEFT_W = 390;
const CELL_X = 548;
const CELL_W = 224;
const CELL_H = 68;
const RIGHT_X = 910;
const RIGHT_W = 390;
const END_H = 30;
const END_GAP = 8;
const BLOCK_GAP = 10;

const CLIENT_H = 23;
const CLIENT_GAP = 3;
const MAX_VISIBLE_LEASES = 4;
const OVERFLOW_W = 160;
const OVERFLOW_H = 14;
const OVERFLOW_GAP = 3;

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

interface ClientLeaseLayout {
  lease: LeaseView;
  x: number;
  y: number;
  width: number;
  height: number;
}

interface OverflowLayout {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface CellLayout {
  cell: CellView;
  centerY: number;
  cellTop: number;
  endpoints: EndpointLayout[];
  allLeases: LeaseView[];
  clientCards: ClientLeaseLayout[];
  overflow: number;
  overflowBox: OverflowLayout | null;
}

interface TopologyLayout {
  cells: CellLayout[];
  viewH: number;
}

interface CellGroupDraft {
  cell: CellView;
  endpointLeases: Omit<EndpointLayout, "centerY">[];
  cellLeases: LeaseView[];
  visibleLeases: LeaseView[];
  overflow: number;
  clientsHeight: number;
  clientBlockHeight: number;
  endpointsHeight: number;
  blockHeight: number;
}

function leaseSort(a: LeaseView, b: LeaseView): number {
  return (
    a.endpoint_id.localeCompare(b.endpoint_id) ||
    a.subject.localeCompare(b.subject) ||
    a.lease_id.localeCompare(b.lease_id)
  );
}

function buildLayout(status: AdminStatusResponse): TopologyLayout {
  const leases = status.leases ?? [];
  const drafts: CellGroupDraft[] = [...status.cells]
    .sort((a, b) => a.cell_id.localeCompare(b.cell_id))
    .map((cell) => {
      const routeEndpoints = status.routes
        .filter((route) => route.cell_id === cell.cell_id)
        .map((route) => route.endpoint_id);
      const endpointIds = Array.from(
        new Set([...routeEndpoints, ...cell.endpoints]),
      ).sort();
      const endpointLeases = endpointIds.map((endpointId) => {
        const route = status.routes.find((item) => item.endpoint_id === endpointId);
        return {
          endpointId,
          cellId: cell.cell_id,
          epoch: route?.epoch ?? cell.epoch,
          leases: leases.filter(
            (lease) =>
              lease.endpoint_id === endpointId && lease.cell_id === cell.cell_id,
          ),
        };
      });
      const cellLeases = leases
        .filter((lease) => lease.cell_id === cell.cell_id)
        .sort(leaseSort);
      const visibleLeases = cellLeases.slice(0, MAX_VISIBLE_LEASES);
      const overflow = cellLeases.length - visibleLeases.length;
      const clientsHeight =
        visibleLeases.length === 0
          ? 0
          : visibleLeases.length * CLIENT_H +
            (visibleLeases.length - 1) * CLIENT_GAP;
      const clientBlockHeight =
        clientsHeight + (overflow > 0 ? OVERFLOW_GAP + OVERFLOW_H : 0);
      const endpointsHeight =
        endpointLeases.length === 0
          ? 0
          : endpointLeases.length * END_H +
            (endpointLeases.length - 1) * END_GAP;
      return {
        cell,
        endpointLeases,
        cellLeases,
        visibleLeases,
        overflow,
        clientsHeight,
        clientBlockHeight,
        endpointsHeight,
        blockHeight: Math.max(CELL_H, clientBlockHeight, endpointsHeight),
      };
    });

  const totalHeight =
    drafts.reduce((sum, group) => sum + group.blockHeight, 0) +
    BLOCK_GAP * Math.max(0, drafts.length - 1);
  const viewH = Math.max(MIN_VIEW_H, DATA_TOP + totalHeight + BOTTOM_RESERVE);
  const dataAreaHeight = viewH - BOTTOM_RESERVE - DATA_TOP;
  let cursor = DATA_TOP + Math.max(0, (dataAreaHeight - totalHeight) / 2);

  const cells: CellLayout[] = drafts.map((group) => {
    const centerY = cursor + group.blockHeight / 2;
    const cellTop = centerY - CELL_H / 2;
    const endpointStart = centerY - group.endpointsHeight / 2;
    const endpoints: EndpointLayout[] = group.endpointLeases.map(
      (endpoint, index) => ({
        ...endpoint,
        centerY:
          endpointStart + index * (END_H + END_GAP) + END_H / 2,
      }),
    );
    const clientsStart = centerY - group.clientBlockHeight / 2;
    const clientCards: ClientLeaseLayout[] = group.visibleLeases.map(
      (lease, index) => ({
        lease,
        x: LEFT_X,
        y: clientsStart + index * (CLIENT_H + CLIENT_GAP),
        width: LEFT_W,
        height: CLIENT_H,
      }),
    );
    const overflowBox =
      group.overflow > 0
        ? {
            x: LEFT_X + (LEFT_W - OVERFLOW_W) / 2,
            y: clientsStart + group.clientsHeight + OVERFLOW_GAP,
            width: OVERFLOW_W,
            height: OVERFLOW_H,
          }
        : null;
    const layout: CellLayout = {
      cell: group.cell,
      centerY,
      cellTop,
      endpoints,
      allLeases: group.cellLeases,
      clientCards,
      overflow: group.overflow,
      overflowBox,
    };
    cursor += group.blockHeight + BLOCK_GAP;
    return layout;
  });

  return { cells, viewH };
}

function flowPath(x1: number, y1: number, x2: number, y2: number): string {
  const sway = Math.max(30, (x2 - x1) * 0.45);
  return `M ${x1} ${y1} C ${x1 + sway} ${y1}, ${x2 - sway} ${y2}, ${x2} ${y2}`;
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

export function Topology({
  status,
  selected,
  onSelect,
  nowUnixMs,
}: TopologyProps) {
  const { t, locale } = useI18n();
  const layout = buildLayout(status);
  const now = nowUnixMs ?? status.server_time_unix_ms;
  const selectedLeaseId = selected?.kind === "lease" ? selected.id : null;
  const directorStatus: NodeStatus =
    status.cells.length === 0
      ? "unhealthy"
      : status.cells.some((cell) => cell.healthy)
        ? "healthy"
        : "unhealthy";

  const chainCellIds = new Set<string>();
  const chainEndpointKeys = new Set<string>();
  const chainLeaseIds = new Set<string>();
  if (selected) {
    if (selected.kind === "director") {
      layout.cells.forEach((item) => chainCellIds.add(item.cell.cell_id));
    } else if (selected.kind === "cell") {
      const item = layout.cells.find((entry) => entry.cell.cell_id === selected.id);
      if (item) {
        chainCellIds.add(item.cell.cell_id);
        item.endpoints.forEach((endpoint) =>
          chainEndpointKeys.add(endpointKey(endpoint.cellId, endpoint.endpointId)),
        );
        item.allLeases.forEach((lease) => chainLeaseIds.add(lease.lease_id));
      }
    } else if (selected.kind === "endpoint") {
      layout.cells.forEach((item) => {
        const matching = item.endpoints.filter(
          (endpoint) => endpoint.endpointId === selected.id,
        );
        if (matching.length === 0) {
          return;
        }
        chainCellIds.add(item.cell.cell_id);
        matching.forEach((endpoint) =>
          chainEndpointKeys.add(endpointKey(endpoint.cellId, endpoint.endpointId)),
        );
        item.allLeases
          .filter((lease) => lease.endpoint_id === selected.id)
          .forEach((lease) => chainLeaseIds.add(lease.lease_id));
      });
    } else {
      const lease = (status.leases ?? []).find(
        (item) => item.lease_id === selected.id,
      );
      if (lease) {
        chainCellIds.add(lease.cell_id);
        chainEndpointKeys.add(endpointKey(lease.cell_id, lease.endpoint_id));
        chainLeaseIds.add(lease.lease_id);
      }
    }
  }
  const directorSelected = selected?.kind === "director";
  const dimData = selected !== null && !directorSelected && chainCellIds.size > 0;
  const lastCellLayout = layout.cells[layout.cells.length - 1];

  return (
    <div className="topology-stage">
      {layout.cells.length === 0 && (
        <div className="topology-empty">
          <span className="pulse-dot unhealthy" />
          {t("topology.empty")}
        </div>
      )}
      <svg
        className="topology-svg"
        viewBox={`0 0 ${VIEW_W} ${layout.viewH}`}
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
          height="56"
          rx="12"
          fill="#0a1626"
          fillOpacity="0.56"
          stroke="#213b57"
          strokeWidth="0.9"
          strokeDasharray="4 5"
        />
        <text x="30" y="25" className="topology-control-kicker">
          {t("topology.controlPlaneKicker")}
        </text>
        <text x="30" y="40" className="topology-control-sub">
          {t("topology.controlPlaneTag")}
        </text>

        {/* Control bus: Director -> Cells */}
        {layout.cells.length > 0 && (
          <>
            <path
              d={`M ${DIR_CX} ${DIR_Y + DIR_H} L ${DIR_CX} ${CONTROL_BUS_Y} L ${CONTROL_X} ${CONTROL_BUS_Y} L ${CONTROL_X} ${
                (lastCellLayout?.cellTop ?? DATA_TOP) + CONTROL_STUB_DY
              }`}
              className={`topology-control-edge ${
                directorSelected || chainCellIds.size > 0 ? "chain" : ""
              } ${dimData && chainCellIds.size === 0 ? "dimmed" : ""}`}
            />
            <circle
              cx={DIR_CX}
              cy={DIR_Y + DIR_H}
              r="2.4"
              fill={STATUS_COLORS[directorStatus]}
            />
            {layout.cells.map((item) => {
              const inChain = chainCellIds.has(item.cell.cell_id);
              return (
                <g key={`control-link-${item.cell.cell_id}`}>
                  <path
                    d={`M ${CONTROL_X} ${
                      item.cellTop + CONTROL_STUB_DY
                    } L ${CELL_X} ${item.cellTop + CONTROL_STUB_DY}`}
                    className={`topology-control-edge ${inChain ? "chain" : ""} ${
                      dimData && !inChain ? "dimmed" : ""
                    }`}
                  />
                  <circle
                    cx={CELL_X - 8}
                    cy={item.cellTop + CONTROL_STUB_DY}
                    r="2.2"
                    fill={inChain ? "#7dd3fc" : "#6d8fb5"}
                    opacity={dimData && !inChain ? 0.25 : 0.9}
                  />
                </g>
              );
            })}
          </>
        )}

        {/* Data flows: clients -> cells */}
        {layout.cells.flatMap((item) =>
          item.clientCards.map((card, index) => {
            const count = item.clientCards.length;
            const offset = Math.max(
              -12,
              Math.min(12, (index - (count - 1) / 2) * 6),
            );
            const inChain = chainLeaseIds.has(card.lease.lease_id);
            const d = flowPath(
              card.x + card.width,
              card.y + card.height / 2,
              CELL_X,
              item.centerY + offset,
            );
            return (
              <g
                key={`client-flow-${card.lease.lease_id}`}
                className={`topology-flow-group ${inChain ? "in-chain" : ""} ${
                  dimData && !inChain ? "dimmed" : ""
                }`}
              >
                <path d={d} className="topology-flow-base" />
                <path d={d} className="topology-flow-pulse" />
              </g>
            );
          }),
        )}
        {layout.cells.map((item) => {
          if (!item.overflowBox) {
            return null;
          }
          const hiddenLeases = item.allLeases.slice(MAX_VISIBLE_LEASES);
          const inChain =
            (selected?.kind === "cell" && chainCellIds.has(item.cell.cell_id)) ||
            (selected?.kind === "lease" &&
              hiddenLeases.some((lease) => chainLeaseIds.has(lease.lease_id))) ||
            (selected?.kind === "endpoint" &&
              hiddenLeases.some((lease) => lease.endpoint_id === selected.id));
          const d = flowPath(
            item.overflowBox.x + item.overflowBox.width,
            item.overflowBox.y + item.overflowBox.height / 2,
            CELL_X,
            item.centerY + 14,
          );
          return (
            <g
              key={`client-overflow-flow-${item.cell.cell_id}`}
              className={`topology-flow-group ${inChain ? "in-chain" : ""} ${
                dimData && !inChain ? "dimmed" : ""
              }`}
            >
              <path d={d} className="topology-flow-base" />
              <path d={d} className="topology-flow-pulse" />
            </g>
          );
        })}

        {/* Data flows: cells -> endpoints */}
        {layout.cells.flatMap((item) =>
          item.endpoints.map((endpoint, index) => {
            const active = endpoint.leases.length > 0;
            const key = endpointKey(item.cell.cell_id, endpoint.endpointId);
            const inChain = chainEndpointKeys.has(key);
            const offset =
              item.endpoints.length <= 1
                ? 0
                : (index - (item.endpoints.length - 1) / 2) * 5;
            const d = flowPath(
              CELL_X + CELL_W,
              item.centerY + offset,
              RIGHT_X,
              endpoint.centerY,
            );
            if (!active) {
              return (
                <path
                  key={`endpoint-flow-${key}`}
                  d={d}
                  className={`topology-flow-idle ${inChain ? "chain" : ""} ${
                    dimData && !inChain ? "dimmed" : ""
                  }`}
                />
              );
            }
            return (
              <g
                key={`endpoint-flow-${key}`}
                className={`topology-flow-group ${inChain ? "in-chain" : ""} ${
                  dimData && !inChain ? "dimmed" : ""
                }`}
              >
                <path d={d} className="topology-flow-base" />
                <path d={d} className="topology-flow-pulse" />
              </g>
            );
          }),
        )}

        {/* Column headers */}
        <text x={LEFT_X} y={HEADER_Y} className="topology-column-label">
          {t("topology.columnClients")}
        </text>
        <text x={CELL_X} y={HEADER_Y} className="topology-column-label">
          {t("topology.columnCells")}
        </text>
        <text x={RIGHT_X} y={HEADER_Y} className="topology-column-label">
          {t("topology.columnEndpoints")}
        </text>
        <text
          x={(LEFT_X + LEFT_W + CELL_X) / 2}
          y={HEADER_Y}
          textAnchor="middle"
          className="topology-column-arrow"
          aria-hidden="true"
        >
          →
        </text>
        <text
          x={(CELL_X + CELL_W + RIGHT_X) / 2}
          y={HEADER_Y}
          textAnchor="middle"
          className="topology-column-arrow"
          aria-hidden="true"
        >
          →
        </text>
        <text
          x={VIEW_W - 20}
          y={HEADER_Y}
          textAnchor="end"
          className="topology-column-tag"
        >
          {t("topology.dataPlaneTag")}
        </text>
        <line
          x1={LEFT_X}
          y1={DIVIDER_Y}
          x2={VIEW_W - 20}
          y2={DIVIDER_Y}
          stroke="#182a40"
          strokeWidth="0.9"
        />

        {/* Director (control plane) */}
        <g
          role="button"
          tabIndex={0}
          aria-label={t("topology.directorNodeAria")}
          className={`topology-node director-node ${
            directorSelected ? "selected in-chain" : ""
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

        {/* Cells (center column) */}
        {layout.cells.map((item) => {
          const { cell } = item;
          const statusKind = cellStatus(cell);
          const color = STATUS_COLORS[statusKind];
          const isSelected = selected?.kind === "cell" && selected.id === cell.cell_id;
          const inChain = chainCellIds.has(cell.cell_id);
          const nodeY = item.cellTop;
          const ratio =
            cell.capacity > 0 ? Math.min(1, cell.active_splices / cell.capacity) : 0;
          const barWidth = CELL_W - 28;
          const fillWidth =
            cell.active_splices > 0 ? Math.max(3, barWidth * ratio) : 0;
          return (
            <g
              key={`cell-${cell.cell_id}`}
              role="button"
              tabIndex={0}
              aria-label={t("topology.cellAria", { id: cell.cell_id })}
              className={`topology-node ${
                isSelected ? "selected" : inChain ? "in-chain" : ""
              } ${dimData && !inChain ? "dimmed" : ""}`}
              onClick={() => onSelect({ kind: "cell", id: cell.cell_id })}
              onKeyDown={(event) =>
                onKeySelect(event, () =>
                  onSelect({ kind: "cell", id: cell.cell_id }),
                )
              }
            >
              <rect
                x={CELL_X}
                y={nodeY}
                width={CELL_W}
                height={CELL_H}
                rx="11"
                fill="url(#cell-card)"
                stroke={
                  isSelected
                    ? "#38bdf8"
                    : statusKind === "unhealthy"
                      ? color
                      : "#24344d"
                }
                strokeWidth={isSelected ? 1.8 : 1.1}
                className="node-card"
              />
              <rect
                x={CELL_X}
                y={nodeY}
                width="3.5"
                height={CELL_H}
                rx="1.7"
                fill={color}
              />
              <circle
                cx={CELL_X + 20}
                cy={nodeY + 18}
                r="4.5"
                fill={color}
              />
              {statusKind === "healthy" && (
                <circle
                  cx={CELL_X + 20}
                  cy={nodeY + 18}
                  r="8.5"
                  fill="none"
                  stroke={color}
                  strokeWidth="1"
                  className="node-pulse"
                />
              )}
              <text x={CELL_X + 32} y={nodeY + 21} className="svg-node-title">
                {cell.cell_id}
              </text>
              <text
                x={CELL_X + CELL_W - 14}
                y={nodeY + 21}
                textAnchor="end"
                className="topology-cell-tag"
              >
                {t("topology.blindRelay")}
              </text>
              <text x={CELL_X + 32} y={nodeY + 36} className="svg-node-sub">
                {t("topology.cellSub", {
                  status: t(STATUS_KEYS[statusKind]),
                  epoch: cell.epoch,
                })}
              </text>
              <rect
                x={CELL_X + 14}
                y={nodeY + 45}
                width={barWidth}
                height="4"
                rx="2"
                fill="#1b2940"
              />
              <rect
                x={CELL_X + 14}
                y={nodeY + 45}
                width={fillWidth}
                height="4"
                rx="2"
                fill={color}
              />
              <text x={CELL_X + 14} y={nodeY + 61} className="svg-node-micro">
                {t("topology.splices", {
                  active: formatCount(cell.active_splices),
                  capacity: formatCount(cell.capacity),
                })}
              </text>
              <text
                x={CELL_X + CELL_W - 14}
                y={nodeY + 61}
                textAnchor="end"
                className="svg-node-micro"
              >
                {t("topology.endpointCount", { count: cell.endpoints.length })}
              </text>
            </g>
          );
        })}

        {/* Endpoints (right column) */}
        {layout.cells.flatMap((item) =>
          item.endpoints.map((endpoint) => {
            const key = endpointKey(item.cell.cell_id, endpoint.endpointId);
            const active = endpoint.leases.length > 0;
            const isSelected =
              selected?.kind === "endpoint" && selected.id === endpoint.endpointId;
            const inChain = chainEndpointKeys.has(key);
            const top = endpoint.centerY - END_H / 2;
            return (
              <g
                key={`endpoint-${key}`}
                role="button"
                tabIndex={0}
                aria-label={t("topology.endpointAria", { id: endpoint.endpointId })}
                className={`topology-node ${
                  isSelected ? "selected" : inChain ? "in-chain" : ""
                } ${dimData && !inChain ? "dimmed" : ""}`}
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
                  x={RIGHT_X}
                  y={top}
                  width={RIGHT_W}
                  height={END_H}
                  rx="8"
                  fill={active ? "#0f1c2f" : "#0c1522"}
                  stroke={
                    isSelected
                      ? "#38bdf8"
                      : active
                        ? "#2b5478"
                        : "#203047"
                  }
                  strokeWidth={isSelected ? 1.8 : 1}
                  className="node-card"
                />
                {active && (
                  <rect
                    x={RIGHT_X}
                    y={top + 5}
                    width="2.5"
                    height={END_H - 10}
                    rx="1.25"
                    fill="#38bdf8"
                  />
                )}
                <circle
                  cx={RIGHT_X + 18}
                  cy={endpoint.centerY}
                  r="3.8"
                  fill={active ? "#38bdf8" : "#475569"}
                />
                {active && (
                  <circle
                    cx={RIGHT_X + 18}
                    cy={endpoint.centerY}
                    r="7.5"
                    fill="none"
                    stroke="#38bdf8"
                    strokeWidth="1"
                    className="node-pulse"
                  />
                )}
                <text
                  x={RIGHT_X + 30}
                  y={top + 13}
                  className="svg-node-title small"
                >
                  {endpoint.endpointId}
                </text>
                <text
                  x={RIGHT_X + RIGHT_W - 12}
                  y={top + 12}
                  textAnchor="end"
                  className={`topology-endpoint-state ${active ? "active" : ""}`}
                >
                  {active
                    ? t("topology.endpointStateActive")
                    : t("topology.endpointStateIdle")}
                </text>
                <text x={RIGHT_X + 30} y={top + 25} className="svg-node-sub">
                  {t("topology.endpointSub", {
                    cell: endpoint.cellId,
                    epoch: endpoint.epoch,
                  })}
                </text>
              </g>
            );
          }),
        )}

        {/* Client lease cards (left column) */}
        {layout.cells.flatMap((item) => {
          const cards = item.clientCards.map((card) => {
            const { lease } = card;
            const isSelected = selectedLeaseId === lease.lease_id;
            const inChain = chainLeaseIds.has(lease.lease_id);
            const ttl = formatTtl(lease.expires_at_unix_ms, now, locale);
            const subject = truncateLabel(lease.subject, 24);
            const meta = t("topology.leaseMeta", {
              id: tailId(lease.lease_id, 6),
              endpoint: truncateLabel(lease.endpoint_id, 18),
            });
            const aria = t("topology.leaseAria", {
              id: lease.lease_id,
              subject: lease.subject,
              endpoint: lease.endpoint_id,
            });
            return (
              <g
                key={`lease-${lease.lease_id}`}
                role="button"
                tabIndex={0}
                aria-label={aria}
                className={`lease-card ${isSelected ? "selected" : ""} ${
                  inChain ? "in-chain" : ""
                } ${dimData && !inChain ? "dimmed" : ""}`}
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
                  width={card.width}
                  height={card.height}
                  rx="7"
                  fill={isSelected ? "#102a44" : "#0d1a2b"}
                  stroke={
                    isSelected
                      ? "#38bdf8"
                      : inChain
                        ? "#2e7ba6"
                        : "#1e3b56"
                  }
                  strokeWidth={isSelected ? 1.7 : 1}
                  className="lease-card-bg"
                />
                <circle
                  cx={card.x + 11}
                  cy={card.y + card.height / 2}
                  r="2.8"
                  fill="#38bdf8"
                />
                <text
                  x={card.x + 20}
                  y={card.y + 10.5}
                  className="topology-lease-subject"
                >
                  {subject}
                </text>
                <text
                  x={card.x + card.width - 9}
                  y={card.y + 10.5}
                  textAnchor="end"
                  className="topology-lease-ttl"
                >
                  {t("topology.leaseTtl", { ttl })}
                </text>
                <text
                  x={card.x + 20}
                  y={card.y + 20}
                  className="topology-lease-meta"
                >
                  {meta}
                </text>
              </g>
            );
          });
          if (!item.overflowBox) {
            return cards;
          }
          const hiddenLeases = item.allLeases.slice(MAX_VISIBLE_LEASES);
          const inChain =
            (selected?.kind === "cell" && chainCellIds.has(item.cell.cell_id)) ||
            (selected?.kind === "lease" &&
              hiddenLeases.some((lease) => chainLeaseIds.has(lease.lease_id))) ||
            (selected?.kind === "endpoint" &&
              hiddenLeases.some((lease) => lease.endpoint_id === selected.id));
          const box = item.overflowBox;
          return [
            ...cards,
            <g
              key={`overflow-${item.cell.cell_id}`}
              className={`topology-overflow-capsule ${
                inChain ? "in-chain" : ""
              } ${dimData && !inChain ? "dimmed" : ""}`}
              aria-label={t("topology.moreLeases", { count: item.overflow })}
            >
              <rect
                x={box.x}
                y={box.y}
                width={box.width}
                height={box.height}
                rx={box.height / 2}
                fill="#0b1728"
                stroke={inChain ? "#38bdf8" : "#244b6a"}
                strokeWidth="0.9"
                className="topology-overflow-bg"
              />
              <text
                x={box.x + box.width / 2}
                y={box.y + 10}
                textAnchor="middle"
                className="topology-overflow-text"
              >
                {t("topology.moreLeases", { count: item.overflow })}
              </text>
            </g>,
          ];
        })}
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
