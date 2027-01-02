export type Selection =
  | { kind: "director"; id: string }
  | { kind: "cell"; id: string }
  | { kind: "endpoint"; id: string }
  | { kind: "lease"; id: string };

export type TablePanel = "cells" | "routes" | "leases";
export type LowerTab = "events" | "metrics" | "api";
export type MetricsView = "trends" | "parsed" | "raw";

export interface CellMetricView {
  bytesTotal: number;
  bytesRate: number;
  controls: number;
  splicesCreatedTotal: number;
}

export type CollapsiblePanel = "topology" | "cells" | "routes" | "leases" | "workbench";
export type CollapsedPanels = Record<CollapsiblePanel, boolean>;
