export type Selection =
  | { kind: "director"; id: string }
  | { kind: "cell"; id: string }
  | { kind: "endpoint"; id: string }
  | { kind: "lease"; id: string }
  | { kind: "device"; id: string };

export type TablePanel = "cells" | "routes" | "leases";
export type DevicesPanelTab = "devices";
export type LowerTab = "events" | "metrics" | "api";
export type DockTab = TablePanel | LowerTab | DevicesPanelTab;
export type MetricsView = "trends" | "parsed" | "raw";

export interface CellMetricView {
  bytesTotal: number;
  bytesRate: number;
  controls: number;
  splicesCreatedTotal: number;
}
