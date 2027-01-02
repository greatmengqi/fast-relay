import { useCallback, useMemo, useState } from "react";
import type { AdminStatusResponse, CellView, LeaseView } from "../generated";
import { formatBytesRate, formatCount, formatTtl, tailId } from "../format";
import { useI18n, type MessageKey } from "../i18n";
import {
  cellConnections,
  endpointLinkInfo,
  isLeaseActive,
  leaseLinkInfo,
} from "../linkState";
import type { CellMetricView, Selection } from "../types";
import type { Box, ViewMode } from "../viewport";
import { PanZoomCanvas } from "./PanZoomCanvas";

interface TopologyProps {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  nowUnixMs?: number;
  cellMetrics?: Record<string, CellMetricView>;
}

type TopologyView = "cluster" | "clients";

/** The pan and zoom each canvas was left at, so returning to one finds it as it was. */
type ViewMemory = Map<string, ViewMode>;

function useRememberedView(memory: ViewMemory, key: string) {
  return {
    initialMode: memory.get(key),
    onModeChange: useCallback(
      (mode: ViewMode) => {
        memory.set(key, mode);
      },
      [memory, key],
    ),
  };
}

const VIEW_W = 1320;

const DIR_W = 360;
const DIR_H = 56;
const DIR_X = (VIEW_W - DIR_W) / 2;
const DIR_Y = 28;
const DIR_CX = VIEW_W / 2;

const CLUSTER_PAD_X = 32;
const CLUSTER_GAP_Y = 52;
const CLUSTER_TOP = DIR_Y + DIR_H + CLUSTER_GAP_Y;
const CLUSTER_CARD_H = 112;
const CLUSTER_GAP_X = 112;
const CLUSTER_GAP_X_3 = 80;
const CLUSTER_ROW_GAP = 28;
const CLUSTER_CARD_W_2 = 480;

const FLOW_TOP = 10;
const FLOW_TOP_TAG_Y = 24;
const FLOW_HEAD_Y = 48;
const FLOW_HEAD_SUB_Y = 64;
const FLOW_DATA_TOP = 80;

const FLOW_LEFT_X = 48;
const FLOW_LEFT_W = 372;
const FLOW_CELL_X = 520;
const FLOW_CELL_W = 280;
const FLOW_CELL_H = 82;
const FLOW_RIGHT_X = 900;
const FLOW_RIGHT_W = 372;
const FLOW_END_H = 32;
const FLOW_END_GAP = 7;
const FLOW_CLIENT_H = 36;
const FLOW_CLIENT_GAP = 6;
const FLOW_ENDPOINT_GROUP_GAP = 10;
const FLOW_MAX_VISIBLE_PER_ENDPOINT = 3;
const FLOW_OVERFLOW_H = 20;
const FLOW_OVERFLOW_GAP = 6;
const FLOW_BLOCK_GAP = 22;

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
  const dx = Math.abs(x2 - x1);
  const sway = Math.max(36, dx * 0.55);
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

function estimateTextWidth(text: string, fontSize: number): number {
  let width = 0;
  for (const char of Array.from(text)) {
    width += char.codePointAt(0)! > 0x2e80 ? fontSize : fontSize * 0.62;
  }
  return width;
}

/** The longest leading run of `parts` that fits `room` once joined; never fewer than the first. */
function joinFitting(
  parts: string[],
  separator: string,
  room: number,
  fontSize: number,
): string {
  return (
    parts
      .map((_, index) => parts.slice(0, index + 1).join(separator))
      .filter((line, index) => index === 0 || estimateTextWidth(line, fontSize) <= room)
      .at(-1) ?? ""
  );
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
  if (count <= 3) {
    return count;
  }
  return 2;
}

function buildClusterLayout(cells: CellView[]): {
  items: ClusterCellLayout[];
  bounds: Box;
} {
  const sorted = [...cells].sort((a, b) => a.cell_id.localeCompare(b.cell_id));
  const count = sorted.length;
  const cols = clusterColumns(count);
  const rows = Math.max(1, Math.ceil(count / cols));
  const available = VIEW_W - CLUSTER_PAD_X * 2;
  const gapX = cols === 3 ? CLUSTER_GAP_X_3 : CLUSTER_GAP_X;
  const cardW =
    cols === 3 ? (available - gapX * 2) / 3 : CLUSTER_CARD_W_2;
  const items: ClusterCellLayout[] = sorted.map((cell, index) => {
    const row = Math.floor(index / cols);
    const col = index % cols;
    const rowCount = Math.min(cols, count - row * cols);
    const rowWidth = rowCount * cardW + Math.max(0, rowCount - 1) * gapX;
    const rowStart = (VIEW_W - rowWidth) / 2;
    const x = rowStart + col * (cardW + gapX);
    const y = CLUSTER_TOP + row * (CLUSTER_CARD_H + CLUSTER_ROW_GAP);
    return { cell, x, y, w: cardW, h: CLUSTER_CARD_H, cx: x + cardW / 2 };
  });
  const left = Math.min(DIR_X, ...items.map((item) => item.x));
  const right = Math.max(DIR_X + DIR_W, ...items.map((item) => item.x + item.w));
  const bottom =
    count === 0
      ? DIR_Y + DIR_H
      : CLUSTER_TOP + rows * CLUSTER_CARD_H + (rows - 1) * CLUSTER_ROW_GAP;
  return {
    items,
    bounds: { x: left, y: DIR_Y, width: right - left, height: bottom - DIR_Y },
  };
}

function ClusterTopology({
  status,
  selected,
  onSelect,
  onHover,
  onOpenConnections,
  chain,
  cellMetrics,
  viewMemory,
}: {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  onHover: (selection: Selection | null) => void;
  onOpenConnections: (cellId: string) => void;
  chain: ChainState;
  cellMetrics?: Record<string, CellMetricView>;
  viewMemory: ViewMemory;
}) {
  const { t } = useI18n();
  const rememberedView = useRememberedView(viewMemory, "cluster");
  const layout = useMemo(() => buildClusterLayout(status.cells), [status.cells]);
  const directorStatus: NodeStatus =
    status.cells.length === 0
      ? "unhealthy"
      : status.cells.some((cell) => cell.healthy)
        ? "healthy"
        : "unhealthy";
  const directorColor = STATUS_COLORS[directorStatus];
  const directorSelected = chain.directorSelected;

  return (
    <PanZoomCanvas
      content={layout.bounds}
      ariaLabel={t("topology.clusterSvgAria")}
      {...rememberedView}
    >
      {/* Soft curved control links: Director -> Cells */}
      {layout.items.map((item) => {
        const startY = DIR_Y + DIR_H;
        const dy = item.y - startY;
        const cp = dy * 0.55;
        const path = `M ${DIR_CX} ${startY} C ${DIR_CX} ${startY + cp}, ${item.cx} ${item.y - cp}, ${item.cx} ${item.y}`;
        const inChain = chain.cellIds.has(item.cell.cell_id);
        return (
          <path
            key={`cluster-control-${item.cell.cell_id}`}
            d={path}
            className={`topology-control-edge ${
              directorSelected || inChain ? "chain" : ""
            } ${chain.dimData && !inChain ? "dimmed" : ""}`}
          />
        );
      })}

      {/* Compact, centered Director node */}
      <g
        role="button"
        tabIndex={0}
        aria-label={t("topology.directorNodeAria")}
        className={`topology-node director-node ${
          directorSelected ? "selected in-chain" : ""
        } ${chain.dimData && !directorSelected ? "dimmed" : ""}`}
        onMouseEnter={() => onHover({ kind: "director", id: "director" })}
        onMouseLeave={() => onHover(null)}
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
          rx="10"
          fill={directorSelected ? "#122238" : "#0f1a29"}
          stroke={directorSelected ? "#5aa9d6" : "#26384f"}
          strokeWidth={directorSelected ? 1.4 : 1}
          className="node-card"
        />
        <circle
          cx={DIR_X + 22}
          cy={DIR_Y + 21}
          r="3.2"
          fill={directorColor}
        />
        <text x={DIR_X + 34} y={DIR_Y + 25} className="svg-node-title">
          DIRECTOR
        </text>
        <text
          x={DIR_X + DIR_W - 18}
          y={DIR_Y + 24}
          textAnchor="end"
          className="svg-node-sub"
          fill={directorColor}
        >
          {t(directorStatus === "healthy" ? "common.healthy" : "common.unhealthy")}
        </text>
        <text x={DIR_X + 18} y={DIR_Y + 44} className="svg-node-sub">
          {t("topology.directorMeta", {
            version: status.version,
            routes: formatCount(status.routes.length),
            leases: formatCount(status.active_leases),
          })}
        </text>
      </g>

      {/* Airy horizontal Cell cards */}
      {layout.items.map((item) => {
        const { cell } = item;
        const statusKind = cellStatus(cell);
        const color = STATUS_COLORS[statusKind];
        const isSelected = selected?.kind === "cell" && selected.id === cell.cell_id;
        const inChain = chain.cellIds.has(cell.cell_id);
        const badgeText = t(CELL_BADGE_KEYS[statusKind]);
        const metric = cellMetrics?.[cell.cell_id];
        const linkText = t("topology.openConnections");
        const linkFont = 13.5;
        const linkW = estimateTextWidth(linkText, linkFont) + 8;
        const linkX = item.x + item.w - 20 - linkW;
        // The link shares this line, so the summary gives up its last parts to stay clear of it.
        const summaryLine = joinFitting(
          [
            `${t("metrics.splicesTotal")} ${
              metric ? formatCount(metric.splicesCreatedTotal) : "—"
            }`,
            `${t("topology.statEndpoints")} ${formatCount(cell.endpoints.length)}`,
            `${t("detail.colEpoch")} ${cell.epoch}`,
          ],
          item.w >= 420 ? "  ·  " : " · ",
          linkX - item.x - 32,
          11,
        );
        const spliceLine = t("topology.splices", {
          active: formatCount(cell.active_splices),
          capacity: formatCount(cell.capacity),
        });
        const rateValue = metric ? formatBytesRate(metric.bytesRate) : "—";
        const rateLabelled = `${t("metrics.bytesRate")} ${rateValue}`;
        // Both share a line; in a narrow card the rate drops its label to stay clear of the count.
        const rateLine =
          estimateTextWidth(spliceLine, 12.5) + estimateTextWidth(rateLabelled, 12) + 52 <=
          item.w
            ? rateLabelled
            : rateValue;

        return (
          <g
            key={`cluster-cell-${cell.cell_id}`}
            role="button"
            tabIndex={0}
            aria-label={t("topology.cellAria", { id: cell.cell_id })}
            className={`topology-node cluster-cell-node status-${statusKind} ${
              isSelected ? "selected" : inChain ? "in-chain" : ""
            } ${chain.dimData && !inChain ? "dimmed" : ""}`}
            onMouseEnter={() => onHover({ kind: "cell", id: cell.cell_id })}
            onMouseLeave={() => onHover(null)}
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
              rx="10"
              fill={
                isSelected
                  ? "#122338"
                  : statusKind === "draining"
                    ? "#171c22"
                    : "#0f1a29"
              }
              stroke={
                isSelected
                  ? "#5aa9d6"
                  : statusKind === "draining"
                    ? "#8d6b2f"
                    : statusKind === "unhealthy"
                      ? "#8f4a55"
                      : inChain
                        ? "#3c6d8d"
                        : "#24364c"
              }
              strokeWidth={isSelected ? 1.4 : 1}
              className="node-card"
            />
            <circle cx={item.x + 22} cy={item.y + 25} r="3.2" fill={color} />
            <text x={item.x + 34} y={item.y + 29} className="svg-node-title">
              {cell.cell_id}
            </text>
            <g className={`cluster-status-badge ${statusKind}`}>
              <text
                x={item.x + item.w - 20}
                y={item.y + 28}
                textAnchor="end"
                className="cluster-status-text"
                fill={color}
              >
                {badgeText}
              </text>
            </g>
            <text
              x={item.x + 20}
              y={item.y + 61}
              className="cluster-card-primary"
            >
              {spliceLine}
            </text>
            <text
              x={item.x + item.w - 20}
              y={item.y + 61}
              textAnchor="end"
              className="cluster-card-secondary"
            >
              {rateLine}
            </text>
            <text
              x={item.x + 20}
              y={item.y + 91}
              className="cluster-card-meta"
            >
              {summaryLine}
            </text>
            <g
              className="cluster-cell-link"
              role="button"
              tabIndex={-1}
              aria-label={t("topology.openConnectionsAria", { id: cell.cell_id })}
              onMouseEnter={() => onHover({ kind: "cell", id: cell.cell_id })}
              onMouseLeave={() => onHover(null)}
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
                x={linkX - 4}
                y={item.y + 77}
                width={linkW + 8}
                height="20"
                rx="4"
                fill="transparent"
                stroke="none"
              />
              <text
                x={linkX}
                y={item.y + 91}
                className="cluster-cell-link-text"
              >
                {linkText}
              </text>
            </g>
          </g>
        );
      })}
    </PanZoomCanvas>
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
  /** Splice leases bound to the Cell; host control tickets are not dialers. */
  dialers: LeaseView[];
  cellTop: number;
  centerY: number;
  clientCards: ClientCardLayout[];
  overflowGroups: OverflowGroupLayout[];
  endpoints: EndpointCardLayout[];
}

function buildClientBlocks(
  status: AdminStatusResponse,
  visibleCells: CellView[],
): { blocks: ClientBlockLayout[]; bounds: Box } {
  const sortedCells = [...visibleCells].sort((a, b) => a.cell_id.localeCompare(b.cell_id));
  const drafts = sortedCells.map((cell) => {
    const { endpointIds, dialers } = cellConnections(status, cell.cell_id);
    const groupsWithLeases = endpointIds
      .map((endpointId) => {
        const leases = dialers.filter((lease) => lease.endpoint_id === endpointId);
        return {
          endpointId,
          visible: leases.slice(0, FLOW_MAX_VISIBLE_PER_ENDPOINT),
          hidden: leases.slice(FLOW_MAX_VISIBLE_PER_ENDPOINT),
        };
      })
      .filter((group) => group.visible.length > 0);
    const leftHeight = groupsWithLeases.reduce(
      (height, group, index) =>
        height +
        group.visible.length * FLOW_CLIENT_H +
        (group.visible.length - 1) * FLOW_CLIENT_GAP +
        (group.hidden.length > 0 ? FLOW_OVERFLOW_GAP + FLOW_OVERFLOW_H : 0) +
        (index < groupsWithLeases.length - 1 ? FLOW_ENDPOINT_GROUP_GAP : 0),
      0,
    );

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
      dialers,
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
  const available = Math.max(FLOW_CELL_H, totalHeight);
  let cursor = FLOW_DATA_TOP + (available - totalHeight) / 2;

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
      dialers: draft.dialers,
      cellTop,
      centerY,
      clientCards,
      overflowGroups,
      endpoints,
    };
    cursor += draft.blockHeight + FLOW_BLOCK_GAP;
    return block;
  });

  return {
    blocks,
    bounds: {
      x: FLOW_LEFT_X,
      y: FLOW_TOP,
      width: FLOW_RIGHT_X + FLOW_RIGHT_W - FLOW_LEFT_X,
      height: FLOW_DATA_TOP + available - FLOW_TOP,
    },
  };
}

function ClientConnections({
  status,
  selected,
  onSelect,
  onHover,
  chain,
  cellFilter,
  viewMemory,
}: {
  status: AdminStatusResponse;
  selected: Selection | null;
  onSelect: (selection: Selection) => void;
  onHover: (selection: Selection | null) => void;
  chain: ChainState;
  cellFilter: "all" | string;
  viewMemory: ViewMemory;
}) {
  const { t, locale } = useI18n();
  const viewKey = `clients:${cellFilter}`;
  const rememberedView = useRememberedView(viewMemory, viewKey);
  const now = status.server_time_unix_ms;
  const visibleCells =
    cellFilter === "all"
      ? status.cells
      : status.cells.filter((cell) => cell.cell_id === cellFilter);
  const { blocks, bounds } = useMemo(
    () => buildClientBlocks(status, visibleCells),
    [status, visibleCells],
  );

  const hubOffset = (index: number, total: number): number => {
    if (total <= 1) {
      return 0;
    }
    const max = FLOW_CELL_H / 2 - 22;
    const step = Math.min(15, (max * 2) / (total - 1));
    return clamp((index - (total - 1) / 2) * step, -max, max);
  };

  return (
    <PanZoomCanvas
      key={viewKey}
      content={bounds}
      ariaLabel={t("topology.clientsSvgAria")}
      {...rememberedView}
    >
      <defs>
        <marker
          id="topo-arrow-flow"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="4.6"
          markerHeight="4.6"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#5fa8c7" />
        </marker>
        <marker
          id="topo-arrow-chain"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="5"
          markerHeight="5"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#c9efff" />
        </marker>
        <marker
          id="topo-arrow-idle"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="4.2"
          markerHeight="4.2"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#3f536a" />
        </marker>
        <marker
          id="topo-arrow-stale"
          viewBox="0 0 10 10"
          refX="8"
          refY="5"
          markerWidth="4.2"
          markerHeight="4.2"
          orient="auto"
          markerUnits="userSpaceOnUse"
        >
          <path d="M 0 0 L 10 5 L 0 10 z" fill="#4e5a68" />
        </marker>
      </defs>

      {/* Top semantic captions */}
      <text x={FLOW_LEFT_X} y={FLOW_TOP_TAG_Y} className="topology-control-kicker">
        {t("topology.zeroInboundTag")}
      </text>
      <text
        x={FLOW_RIGHT_X + FLOW_RIGHT_W}
        y={FLOW_TOP_TAG_Y}
        textAnchor="end"
        className="topology-column-tag"
      >
        {t("topology.dataPlaneTag")}
      </text>

      {/* Three balanced column headers */}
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
        x={(FLOW_CELL_X + FLOW_CELL_W + FLOW_RIGHT_X) / 2}
        y={FLOW_HEAD_Y + 1}
        textAnchor="middle"
        className="topology-column-arrow"
        aria-hidden="true"
      >
        ◀──
      </text>

      {/* Flow lines behind cards */}
      {blocks.map((block) => {
        const hubLeft = FLOW_CELL_X;
        const hubRight = FLOW_CELL_X + FLOW_CELL_W;
        const clientTotal = block.clientCards.length + block.overflowGroups.length;
        const endpointTotal = block.endpoints.length;
        return (
          <g key={`client-flows-${block.cell.cell_id}`}>
            {block.clientCards.map((card, index) => {
              const inChain = chain.leaseIds.has(card.lease.lease_id);
              const y2 = block.centerY + hubOffset(index, clientTotal);
              const d = flowPath(
                card.x + card.w,
                card.y + card.h / 2,
                hubLeft - 12,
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
                hubLeft - 12,
                block.centerY +
                  hubOffset(block.clientCards.length + index, clientTotal),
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
              const y2 = block.centerY + hubOffset(index, endpointTotal);
              const d = flowPath(
                endpoint.x,
                endpoint.y + endpoint.h / 2,
                hubRight + 12,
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
        const activeLeaseCount = block.dialers.filter((lease) =>
          isLeaseActive(lease, status),
        ).length;
        const totalCellLeases = block.dialers.length;
        const hubBadgeText = t(CELL_BADGE_KEYS[statusKind]);
        const hubSummary = `${t("detail.colEpoch")} ${cell.epoch} · ${t(
          "topology.statEndpoints",
        )} ${formatCount(cell.endpoints.length)}`;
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
                  onMouseEnter={() => onHover({ kind: "lease", id: lease.lease_id })}
                  onMouseLeave={() => onHover(null)}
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
                    rx="9"
                    fill={
                      isSelected
                        ? "#12253a"
                        : card.active
                          ? "#0f1b2c"
                          : "#0c141f"
                    }
                    stroke={
                      isSelected
                        ? "#5aa9d6"
                        : inChain
                          ? "#3c6d8d"
                          : card.active
                            ? "#284864"
                            : "#2a3546"
                    }
                    strokeWidth={isSelected ? 1.4 : 1}
                    className="lease-card-bg"
                  />
                  <circle
                    cx={card.x + 20}
                    cy={card.y + card.h / 2}
                    r="3"
                    fill={card.active ? "#4fa8d3" : "#566477"}
                  />
                  <text
                    x={card.x + 32}
                    y={card.y + 14}
                    className={`topology-lease-subject ${card.active ? "" : "stale"}`}
                  >
                    {subject}
                  </text>
                  <text
                    x={card.x + card.w - 18}
                    y={card.y + 14}
                    textAnchor="end"
                    className={`topology-lease-ttl ${card.active ? "" : "stale"}`}
                  >
                    {t("topology.leaseTtl", { ttl })}
                  </text>
                  <text
                    x={card.x + 32}
                    y={card.y + 27.5}
                    className={`topology-lease-meta ${card.active ? "" : "stale"}`}
                  >
                    {meta}
                  </text>
                  <text
                    x={card.x + card.w - 18}
                    y={card.y + 27.5}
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
                  onMouseEnter={() =>
                    onHover({ kind: "endpoint", id: group.endpointId })
                  }
                  onMouseLeave={() => onHover(null)}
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
                    rx="6"
                    fill="#0d1725"
                    stroke={inChain ? "#5aa9d6" : group.active ? "#284864" : "#2a3546"}
                    strokeWidth="1"
                    className="topology-overflow-bg"
                  />
                  <text
                    x={group.x + group.w / 2}
                    y={group.y + 13.5}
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
              onMouseEnter={() => onHover({ kind: "cell", id: cell.cell_id })}
              onMouseLeave={() => onHover(null)}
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
                rx="10"
                fill={
                  isSelectedCell
                    ? "#122338"
                    : statusKind === "draining"
                      ? "#171c22"
                      : "#0f1a29"
                }
                stroke={
                  isSelectedCell
                    ? "#5aa9d6"
                    : statusKind === "draining"
                      ? "#8d6b2f"
                      : statusKind === "unhealthy"
                        ? "#8f4a55"
                        : inChainCell
                          ? "#3c6d8d"
                          : "#24364c"
                }
                strokeWidth={isSelectedCell ? 1.4 : 1}
                className="node-card"
              />
              <circle
                cx={FLOW_CELL_X + 20}
                cy={block.cellTop + 21}
                r="3.2"
                fill={color}
              />
              <text
                x={FLOW_CELL_X + 32}
                y={block.cellTop + 25}
                className="svg-node-title"
              >
                {cell.cell_id}
              </text>
              <g className={`cluster-status-badge hub ${statusKind}`}>
                <text
                  x={FLOW_CELL_X + FLOW_CELL_W - 16}
                  y={block.cellTop + 24}
                  textAnchor="end"
                  className="cluster-status-text"
                  fill={color}
                >
                  {hubBadgeText}
                </text>
              </g>
              <text
                x={FLOW_CELL_X + 16}
                y={block.cellTop + 48}
                className="svg-node-sub"
              >
                {t("topology.splices", {
                  active: formatCount(cell.active_splices),
                  capacity: formatCount(cell.capacity),
                })}
              </text>
              <text
                x={FLOW_CELL_X + FLOW_CELL_W - 16}
                y={block.cellTop + 48}
                textAnchor="end"
                className="svg-node-sub"
              >
                {(Math.min(1, cell.capacity > 0 ? cell.active_splices / cell.capacity : 0) * 100).toFixed(1)}%
              </text>
              <text
                x={FLOW_CELL_X + 16}
                y={block.cellTop + 70}
                className="svg-node-micro"
              >
                {t("topology.hubLeaseSummary", {
                  active: formatCount(activeLeaseCount),
                  total: formatCount(totalCellLeases),
                })}
              </text>
              <text
                x={FLOW_CELL_X + FLOW_CELL_W - 16}
                y={block.cellTop + 70}
                textAnchor="end"
                className="svg-node-micro"
              >
                {hubSummary}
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
                  onMouseEnter={() =>
                    onHover({ kind: "endpoint", id: endpoint.endpointId })
                  }
                  onMouseLeave={() => onHover(null)}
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
                    rx="9"
                    fill={
                      isSelected
                        ? "#122338"
                        : endpoint.active
                          ? "#0f1b2b"
                          : endpoint.stale
                            ? "#0c141f"
                            : "#0d1622"
                    }
                    stroke={
                      isSelected
                        ? "#5aa9d6"
                        : inChain
                          ? "#3c6d8d"
                          : endpoint.active
                            ? "#284864"
                            : endpoint.stale
                              ? "#2a3546"
                              : "#223247"
                    }
                    strokeWidth={isSelected ? 1.4 : 1}
                    className="node-card"
                  />
                  <circle
                    cx={endpoint.x + 20}
                    cy={endpoint.y + 17}
                    r="3"
                    fill={
                      endpoint.active
                        ? "#4fa8d3"
                        : endpoint.stale
                          ? "#566477"
                          : "#42566e"
                    }
                  />
                  <text
                    x={endpoint.x + 32}
                    y={endpoint.y + 14}
                    className={`svg-node-title small ${
                      endpoint.active ? "" : "muted"
                    }`}
                  >
                    {endpoint.endpointId}
                  </text>
                  <text
                    x={endpoint.x + endpoint.w - 18}
                    y={endpoint.y + 14}
                    textAnchor="end"
                    className={`topology-endpoint-state ${
                      endpoint.active ? "active" : endpoint.stale ? "stale" : ""
                    }`}
                  >
                    {stateLabel}
                  </text>
                  <text
                    x={endpoint.x + 32}
                    y={endpoint.y + 27}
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
    </PanZoomCanvas>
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
  const [hover, setHover] = useState<Selection | null>(null);
  const [viewMemory] = useState<ViewMemory>(() => new Map());
  const chain = useMemo(
    () => buildChain(status, hover ?? selected),
    [status, hover, selected],
  );
  const sortedCells = useMemo(
    () => [...status.cells].sort((a, b) => a.cell_id.localeCompare(b.cell_id)),
    [status.cells],
  );
  const effectiveFilter =
    cellFilter === "all" || sortedCells.some((cell) => cell.cell_id === cellFilter)
      ? cellFilter
      : "all";

  function openConnections(cellId: string): void {
    setHover(null);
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
            onClick={() => {
              setHover(null);
              setView("cluster");
            }}
          >
            {t("topology.viewCluster")}
          </button>
          <button
            type="button"
            role="tab"
            aria-selected={view === "clients"}
            className={`topology-view-tab ${view === "clients" ? "active" : ""}`}
            onClick={() => {
              setHover(null);
              setView("clients");
            }}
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
            onHover={setHover}
            onOpenConnections={openConnections}
            chain={chain}
            cellMetrics={cellMetrics}
            viewMemory={viewMemory}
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
            <span className="legend-hint">{t("canvas.hint")}</span>
          </div>
        </>
      ) : (
        <>
          <ClientConnections
            status={status}
            selected={selected}
            onSelect={onSelect}
            onHover={setHover}
            chain={chain}
            cellFilter={effectiveFilter}
            viewMemory={viewMemory}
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
            <span className="legend-hint">{t("canvas.hint")}</span>
          </div>
        </>
      )}
    </div>
  );
}
