import assert from "node:assert/strict";
import test from "node:test";
import {
  CENTER_MIN_WIDTH,
  DEFAULT_DOCK_LAYOUT,
  DOCK_MIN_HEIGHT,
  DOCK_TABS,
  INSPECTOR_MAX_WIDTH,
  INSPECTOR_MIN_WIDTH,
  STAGE_MIN_HEIGHT,
  clampDockHeight,
  clampInspectorWidth,
  isTablePanel,
  parseDockLayout,
  selectDockTab,
  toggleDockMaximized,
  toggleDockMode,
} from "../src/dockLayout.ts";

test("a layout that was never saved is the default one", () => {
  assert.deepEqual(parseDockLayout(null), DEFAULT_DOCK_LAYOUT);
  assert.equal(DEFAULT_DOCK_LAYOUT.mode, "open");
  assert.equal(DEFAULT_DOCK_LAYOUT.tab, "cells");
});

test("a saved layout is read back as it was written", () => {
  const saved = { mode: "collapsed", height: 311, tab: "events", inspectorWidth: 500 };
  assert.deepEqual(parseDockLayout(JSON.stringify(saved)), saved);
  for (const mode of ["open", "collapsed", "maximized"]) {
    assert.equal(parseDockLayout(JSON.stringify({ ...saved, mode })).mode, mode);
  }
  for (const tab of DOCK_TABS) {
    assert.equal(parseDockLayout(JSON.stringify({ ...saved, tab })).tab, tab);
  }
});

test("corrupt storage falls back to the defaults and says so", (t) => {
  const warn = t.mock.method(console, "warn", () => undefined);
  assert.deepEqual(parseDockLayout("{not json"), DEFAULT_DOCK_LAYOUT);
  assert.equal(warn.mock.callCount(), 1);
  assert.deepEqual(parseDockLayout("null"), DEFAULT_DOCK_LAYOUT);
  assert.deepEqual(parseDockLayout('"open"'), DEFAULT_DOCK_LAYOUT);
  assert.deepEqual(parseDockLayout("[1,2]"), DEFAULT_DOCK_LAYOUT);
});

test("one bad field costs only that field its saved value", () => {
  const parsed = parseDockLayout(
    JSON.stringify({ mode: "sideways", height: 300, tab: "leases", inspectorWidth: "wide" }),
  );
  assert.deepEqual(parsed, {
    mode: DEFAULT_DOCK_LAYOUT.mode,
    height: 300,
    tab: "leases",
    inspectorWidth: DEFAULT_DOCK_LAYOUT.inspectorWidth,
  });
  for (const height of [0, -40, null, "280", Number.NaN]) {
    assert.equal(
      parseDockLayout(JSON.stringify({ height })).height,
      DEFAULT_DOCK_LAYOUT.height,
    );
  }
  assert.equal(parseDockLayout(JSON.stringify({ tab: "topology" })).tab, "cells");
});

test("the dock's chevron and shortcut open a collapsed dock and put any other away", () => {
  assert.equal(toggleDockMode("collapsed"), "open");
  assert.equal(toggleDockMode("open"), "collapsed");
  assert.equal(toggleDockMode("maximized"), "collapsed");
});

test("maximize covers the stage and restore gives it back", () => {
  assert.equal(toggleDockMaximized("open"), "maximized");
  assert.equal(toggleDockMaximized("maximized"), "open");
  assert.equal(toggleDockMaximized("collapsed"), "maximized");
});

test("choosing a tab in the collapsed bar opens the dock on that tab", () => {
  const collapsed = { ...DEFAULT_DOCK_LAYOUT, mode: "collapsed", tab: "cells", height: 300 };
  assert.deepEqual(selectDockTab(collapsed, "leases"), {
    ...collapsed,
    mode: "open",
    tab: "leases",
  });
  // The tab already shown still opens the dock.
  assert.equal(selectDockTab(collapsed, "cells").mode, "open");
  // An open or maximized dock only changes tab.
  assert.equal(selectDockTab({ ...collapsed, mode: "open" }, "api").mode, "open");
  assert.equal(selectDockTab({ ...collapsed, mode: "maximized" }, "api").mode, "maximized");
  assert.equal(selectDockTab(collapsed, "metrics").height, 300);
});

test("the dock can be neither thinner than its minimum nor tall enough to hide the stage", () => {
  const column = 700;
  assert.equal(clampDockHeight(300, column), 300);
  assert.equal(clampDockHeight(10, column), DOCK_MIN_HEIGHT);
  assert.equal(clampDockHeight(5000, column), column - STAGE_MIN_HEIGHT);
  assert.equal(clampDockHeight(280.6, column), 281);
  // A column too short for both keeps the dock at its minimum rather than inverting the range.
  assert.equal(clampDockHeight(400, 200), DOCK_MIN_HEIGHT);
  assert.equal(clampDockHeight(400, 0), DOCK_MIN_HEIGHT);
});

test("the inspector can be neither narrower than its minimum nor wide enough to starve the stage", () => {
  assert.equal(clampInspectorWidth(432, 1440), 432);
  assert.equal(clampInspectorWidth(100, 1440), INSPECTOR_MIN_WIDTH);
  assert.equal(clampInspectorWidth(5000, 1440), INSPECTOR_MAX_WIDTH);
  assert.equal(clampInspectorWidth(5000, 1120), 1120 - CENTER_MIN_WIDTH);
  assert.equal(clampInspectorWidth(432, 700), INSPECTOR_MIN_WIDTH);
});

test("only the resource tables are table panels", () => {
  assert.deepEqual(
    DOCK_TABS.filter((tab) => isTablePanel(tab)),
    ["cells", "routes", "leases"],
  );
});
