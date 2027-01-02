import type { DockTab, TablePanel } from "./types";

/** `maximized` covers the stage above it; it cannot be collapsed at the same time. */
export type DockMode = "open" | "collapsed" | "maximized";

export interface DockLayout {
  readonly mode: DockMode;
  /** Height of the open dock in pixels, before it is fitted to the window. */
  readonly height: number;
  readonly tab: DockTab;
  readonly inspectorWidth: number;
}

export const DOCK_LAYOUT_STORAGE_KEY = "fast-relay.console.dockLayout.v1";
export const DOCK_TABS: readonly DockTab[] = [
  "cells",
  "routes",
  "leases",
  "devices",
  "events",
  "metrics",
  "api",
];
export const DOCK_MIN_HEIGHT = 132;
export const DOCK_DEFAULT_HEIGHT = 232;
/** What an open dock always leaves to the stage above it. */
export const STAGE_MIN_HEIGHT = 220;
export const DOCK_KEYBOARD_STEP = 24;
export const INSPECTOR_MIN_WIDTH = 340;
export const INSPECTOR_DEFAULT_WIDTH = 432;
export const INSPECTOR_MAX_WIDTH = 720;
/** What an open inspector always leaves to the column beside it. */
export const CENTER_MIN_WIDTH = 520;

export const DEFAULT_DOCK_LAYOUT: DockLayout = {
  mode: "open",
  height: DOCK_DEFAULT_HEIGHT,
  tab: "cells",
  inspectorWidth: INSPECTOR_DEFAULT_WIDTH,
};

const DOCK_MODES: readonly DockMode[] = ["open", "collapsed", "maximized"];
const TABLE_PANELS: readonly TablePanel[] = ["cells", "routes", "leases"];

export function isTablePanel(tab: DockTab): tab is TablePanel {
  return (TABLE_PANELS as readonly DockTab[]).includes(tab);
}

/** The bar's chevron and the keyboard shortcut: open it, or put it away. */
export function toggleDockMode(mode: DockMode): DockMode {
  switch (mode) {
    case "collapsed":
      return "open";
    case "open":
    case "maximized":
      return "collapsed";
  }
}

export function toggleDockMaximized(mode: DockMode): DockMode {
  switch (mode) {
    case "maximized":
      return "open";
    case "open":
    case "collapsed":
      return "maximized";
  }
}

/** Choosing a tab always shows it: a collapsed dock opens, a maximized one stays so. */
export function selectDockTab(layout: DockLayout, tab: DockTab): DockLayout {
  return {
    ...layout,
    tab,
    mode: layout.mode === "collapsed" ? "open" : layout.mode,
  };
}

/** Keeps the dock tall enough to use and the stage above it visible. */
export function clampDockHeight(height: number, columnHeight: number): number {
  const ceiling = Math.max(DOCK_MIN_HEIGHT, columnHeight - STAGE_MIN_HEIGHT);
  return Math.round(Math.max(DOCK_MIN_HEIGHT, Math.min(ceiling, height)));
}

export function clampInspectorWidth(width: number, workspaceWidth: number): number {
  const ceiling = Math.max(
    INSPECTOR_MIN_WIDTH,
    Math.min(INSPECTOR_MAX_WIDTH, workspaceWidth - CENTER_MIN_WIDTH),
  );
  return Math.round(Math.max(INSPECTOR_MIN_WIDTH, Math.min(ceiling, width)));
}

/**
 * Reads a stored layout. Each field is checked on its own, so one bad value
 * costs only that field its saved state.
 */
export function parseDockLayout(raw: string | null): DockLayout {
  if (raw === null) {
    return DEFAULT_DOCK_LAYOUT;
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (error) {
    console.warn("console: stored dock layout is not JSON, using defaults", error);
    return DEFAULT_DOCK_LAYOUT;
  }
  if (typeof parsed !== "object" || parsed === null) {
    return DEFAULT_DOCK_LAYOUT;
  }
  const stored = parsed as Record<string, unknown>;
  return {
    mode: DOCK_MODES.find((mode) => mode === stored.mode) ?? DEFAULT_DOCK_LAYOUT.mode,
    height: positiveNumber(stored.height) ?? DEFAULT_DOCK_LAYOUT.height,
    tab: DOCK_TABS.find((tab) => tab === stored.tab) ?? DEFAULT_DOCK_LAYOUT.tab,
    inspectorWidth:
      positiveNumber(stored.inspectorWidth) ?? DEFAULT_DOCK_LAYOUT.inspectorWidth,
  };
}

function positiveNumber(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? value
    : undefined;
}
