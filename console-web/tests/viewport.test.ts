import assert from "node:assert/strict";
import test from "node:test";
import {
  FIT_MAX_SCALE,
  FIT_MIN_SCALE,
  FIT_VIEW,
  IDENTITY,
  MAX_SCALE,
  MIN_SCALE,
  actualSizeTransform,
  exceedsDragThreshold,
  fitTransform,
  moveView,
  panBy,
  resolveTransform,
  toScreen,
  toWorld,
  wheelZoomFactor,
  zoomAt,
  zoomPercent,
} from "../src/viewport.ts";

const EPSILON = 1e-9;
const NO_INSETS = { top: 0, right: 0, bottom: 0, left: 0 };

function close(actual, expected, message) {
  assert.ok(
    Math.abs(actual - expected) < EPSILON,
    `${message ?? "value"}: expected ${expected}, got ${actual}`,
  );
}

function insets(padding) {
  return { top: padding, right: padding, bottom: padding, left: padding };
}

test("zooming keeps the world point under the cursor where it is", () => {
  const start = { x: 37, y: -112, k: 0.8 };
  for (const anchor of [
    { x: 0, y: 0 },
    { x: 640, y: 360 },
    { x: 1279.5, y: 12.25 },
  ]) {
    // Every factor keeps the result inside the zoom range, so none of them is clamped.
    for (const factor of [1.25, 0.8, 2.6, 0.35]) {
      const before = toWorld(start, anchor);
      const zoomed = zoomAt(start, anchor, factor);
      const after = toWorld(zoomed, anchor);
      close(after.x, before.x, `world x at factor ${factor}`);
      close(after.y, before.y, `world y at factor ${factor}`);
      close(zoomed.k, start.k * factor, `scale at factor ${factor}`);
      // The same point maps back to the cursor, so nothing slides under it.
      const back = toScreen(zoomed, before);
      close(back.x, anchor.x, "screen x");
      close(back.y, anchor.y, "screen y");
    }
  }
});

test("zoom is clamped to 0.25..3.5 and stays anchored at the limits", () => {
  const anchor = { x: 300, y: 200 };
  const start = { x: 10, y: 20, k: 1 };
  const world = toWorld(start, anchor);

  const farIn = zoomAt(start, anchor, 1000);
  assert.equal(farIn.k, MAX_SCALE);
  assert.equal(farIn.k, 3.5);
  close(toWorld(farIn, anchor).x, world.x, "anchored at the upper limit");
  close(toWorld(farIn, anchor).y, world.y, "anchored at the upper limit");

  const farOut = zoomAt(start, anchor, 0.0001);
  assert.equal(farOut.k, MIN_SCALE);
  assert.equal(farOut.k, 0.25);
  close(toWorld(farOut, anchor).x, world.x, "anchored at the lower limit");
  close(toWorld(farOut, anchor).y, world.y, "anchored at the lower limit");

  // At a limit, pushing further changes nothing at all.
  assert.deepEqual(zoomAt(farIn, anchor, 1.25), farIn);
  assert.deepEqual(zoomAt(farOut, anchor, 0.8), farOut);
});

test("a view fitted below the zoom range zooms in from where it is but never further out", () => {
  const fitted = { x: 500, y: 40, k: 0.16 };
  const anchor = { x: 700, y: 300 };
  assert.deepEqual(zoomAt(fitted, anchor, 0.8), fitted);
  const zoomedIn = zoomAt(fitted, anchor, 1.25);
  close(zoomedIn.k, 0.2, "one step in from a small fit");
  close(toWorld(zoomedIn, anchor).x, toWorld(fitted, anchor).x, "anchored");
});

test("fit centers the content at the largest scale that shows all of it", () => {
  // Height binds: (400 - 2*20) / 720 = 0.5.
  const tall = fitTransform(
    { x: 0, y: 0, width: 600, height: 720 },
    { width: 1000, height: 400 },
    insets(20),
  );
  close(tall.k, 0.5, "scale bound by height");
  close(tall.x, (1000 - 600 * 0.5) / 2, "centered horizontally");
  close(tall.y, 20, "flush with the vertical inset");

  // Width binds: (500 - 2*50) / 800 = 0.5.
  const wide = fitTransform(
    { x: 0, y: 0, width: 800, height: 100 },
    { width: 500, height: 900 },
    insets(50),
  );
  close(wide.k, 0.5, "scale bound by width");
  close(wide.x, 50, "flush with the horizontal inset");
  close(wide.y, (900 - 100 * 0.5) / 2, "centered vertically");
});

test("fit accounts for a content box that does not start at the origin", () => {
  const content = { x: 48, y: 10, width: 1224, height: 300 };
  const viewport = { width: 1440, height: 400 };
  const fitted = fitTransform(content, viewport, NO_INSETS);
  const topLeft = toScreen(fitted, { x: content.x, y: content.y });
  const bottomRight = toScreen(fitted, {
    x: content.x + content.width,
    y: content.y + content.height,
  });
  close(topLeft.x, viewport.width - bottomRight.x, "equal side margins");
  close(topLeft.y, viewport.height - bottomRight.y, "equal top and bottom margins");
  assert.ok(topLeft.x >= 0 && topLeft.y >= -EPSILON);
});

test("fit keeps the content clear of an uneven inset such as a toolbar band", () => {
  const content = { x: 0, y: 0, width: 400, height: 400 };
  const viewport = { width: 1000, height: 500 };
  const band = { top: 44, right: 16, bottom: 16, left: 16 };
  const fitted = fitTransform(content, viewport, band);
  close(fitted.k, (500 - 44 - 16) / 400, "scale leaves the band free");
  close(fitted.y, 44, "content starts below the band");
  close(fitted.y + content.height * fitted.k, 500 - 16, "and ends above the bottom inset");
});

test("fit does not magnify a small graph past its cap", () => {
  const fitted = fitTransform(
    { x: 0, y: 0, width: 100, height: 50 },
    { width: 2000, height: 1000 },
    insets(16),
  );
  assert.equal(fitted.k, FIT_MAX_SCALE);
  close(fitted.x, (2000 - 100 * FIT_MAX_SCALE) / 2, "centered");
  close(fitted.y, (1000 - 50 * FIT_MAX_SCALE) / 2, "centered");
});

test("a stress-test graph taller than the zoom range allows still fits whole", () => {
  const content = { x: 48, y: 10, width: 1224, height: 1650 };
  const viewport = { width: 1440, height: 373 };
  const fitted = fitTransform(content, viewport, insets(16));
  assert.ok(fitted.k < MIN_SCALE, "the fit goes below the manual zoom range");
  assert.ok(fitted.k >= FIT_MIN_SCALE);
  const top = toScreen(fitted, { x: content.x, y: content.y });
  const bottom = toScreen(fitted, {
    x: content.x + content.width,
    y: content.y + content.height,
  });
  assert.ok(top.x >= 16 - EPSILON && top.y >= 16 - EPSILON);
  assert.ok(bottom.x <= viewport.width - 16 + EPSILON);
  assert.ok(bottom.y <= viewport.height - 16 + EPSILON);
});

test("content too large for the smallest fit opens on its top left corner", () => {
  const fitted = fitTransform(
    { x: 100, y: 200, width: 50_000, height: 40_000 },
    { width: 800, height: 600 },
    insets(16),
  );
  assert.equal(fitted.k, FIT_MIN_SCALE);
  const corner = toScreen(fitted, { x: 100, y: 200 });
  close(corner.x, 16, "left edge at the inset");
  close(corner.y, 16, "top edge at the inset");
});

test("fit falls back to the identity when there is nothing to fit or nowhere to fit it", () => {
  const content = { x: 0, y: 0, width: 300, height: 200 };
  assert.deepEqual(fitTransform(content, { width: 0, height: 0 }), IDENTITY);
  assert.deepEqual(fitTransform(content, { width: 20, height: 20 }, insets(16)), IDENTITY);
  assert.deepEqual(
    fitTransform({ x: 0, y: 0, width: 0, height: 0 }, { width: 800, height: 600 }),
    IDENTITY,
  );
});

test("1:1 shows the content at one unit per pixel, centered when it fits", () => {
  const small = actualSizeTransform(
    { x: 10, y: 20, width: 300, height: 100 },
    { width: 1000, height: 500 },
    insets(16),
  );
  assert.equal(small.k, 1);
  assert.equal(zoomPercent(small), 100);
  close(small.x, (1000 - 300) / 2 - 10, "centered horizontally");
  close(small.y, (500 - 100) / 2 - 20, "centered vertically");

  const large = actualSizeTransform(
    { x: 10, y: 20, width: 3000, height: 2000 },
    { width: 1000, height: 500 },
    insets(16),
  );
  assert.equal(large.k, 1);
  close(large.x, 16 - 10, "starts at the left inset");
  close(large.y, 16 - 20, "starts at the top inset");
});

test("a fitted view follows its content, a manual view survives any refresh of it", () => {
  const viewport = { width: 1200, height: 600 };
  const twoLeases = { x: 0, y: 0, width: 1200, height: 200 };
  const thirtyLeases = { x: 0, y: 0, width: 1200, height: 1800 };

  const fittedSmall = resolveTransform(FIT_VIEW, twoLeases, viewport);
  const fittedLarge = resolveTransform(FIT_VIEW, thirtyLeases, viewport);
  assert.notDeepEqual(fittedSmall, fittedLarge);
  assert.deepEqual(fittedLarge, fitTransform(thirtyLeases, viewport));

  // What a poll changes is the content; the user's own transform is not derived from it.
  const manual = { kind: "manual", transform: { x: -340, y: 75.5, k: 1.7 } };
  for (const content of [twoLeases, thirtyLeases, { x: 5, y: 5, width: 1, height: 1 }]) {
    for (const size of [viewport, { width: 400, height: 300 }, { width: 0, height: 0 }]) {
      assert.equal(resolveTransform(manual, content, size), manual.transform);
    }
  }
});

test("a move makes the view manual, and a move that changes nothing leaves it fitted", () => {
  const shown = { x: 500, y: 40, k: 0.16 };
  const anchor = { x: 700, y: 300 };

  const zoomedIn = moveView(FIT_VIEW, shown, (view) => zoomAt(view, anchor, 1.25));
  assert.equal(zoomedIn.kind, "manual");
  assert.deepEqual(zoomedIn.transform, zoomAt(shown, anchor, 1.25));

  const panned = moveView(FIT_VIEW, shown, (view) => panBy(view, { x: 6, y: 0 }));
  assert.deepEqual(panned, { kind: "manual", transform: { x: 506, y: 40, k: 0.16 } });

  // Zooming out of a view already at the limit is not a move: the view keeps following its content.
  assert.equal(moveView(FIT_VIEW, shown, (view) => zoomAt(view, anchor, 0.8)), FIT_VIEW);
  const manual = { kind: "manual", transform: { x: 1, y: 2, k: MIN_SCALE } };
  assert.equal(moveView(manual, manual.transform, (view) => zoomAt(view, anchor, 0.5)), manual);
});

test("panning moves the view by the pointer's travel and leaves the scale alone", () => {
  const start = { x: 12, y: -4, k: 2.25 };
  const moved = panBy(panBy(start, { x: 30, y: 10 }), { x: -5, y: 40 });
  assert.deepEqual(moved, { x: 37, y: 46, k: 2.25 });
  // A dragged point stays under the pointer: the screen position moves by the same delta.
  const world = { x: 100, y: 100 };
  close(toScreen(moved, world).x - toScreen(start, world).x, 25, "screen x travel");
  close(toScreen(moved, world).y - toScreen(start, world).y, 50, "screen y travel");
});

test("a wheel tick zooms in or out smoothly, and a pinch zooms with its own gain", () => {
  const wheelIn = wheelZoomFactor({ deltaY: -100, deltaMode: 0, ctrlKey: false });
  const wheelOut = wheelZoomFactor({ deltaY: 100, deltaMode: 0, ctrlKey: false });
  assert.ok(wheelIn > 1 && wheelIn < 1.25);
  assert.ok(wheelOut < 1 && wheelOut > 0.8);
  close(wheelIn * wheelOut, 1, "in and out cancel");
  assert.equal(wheelZoomFactor({ deltaY: 0, deltaMode: 0, ctrlKey: false }), 1);

  // A pinch reports small deltas with ctrlKey set.
  const pinch = wheelZoomFactor({ deltaY: -4, deltaMode: 0, ctrlKey: true });
  const sameDeltaWheel = wheelZoomFactor({ deltaY: -4, deltaMode: 0, ctrlKey: false });
  assert.ok(pinch > sameDeltaWheel && sameDeltaWheel > 1);

  // Line and page deltas are converted, and one event is bounded however large it is.
  close(
    wheelZoomFactor({ deltaY: -3, deltaMode: 1, ctrlKey: false }),
    wheelZoomFactor({ deltaY: -48, deltaMode: 0, ctrlKey: false }),
    "three lines",
  );
  assert.equal(
    wheelZoomFactor({ deltaY: -10_000, deltaMode: 0, ctrlKey: false }),
    wheelZoomFactor({ deltaY: -240, deltaMode: 0, ctrlKey: false }),
  );
  assert.equal(
    wheelZoomFactor({ deltaY: 5, deltaMode: 2, ctrlKey: false }),
    wheelZoomFactor({ deltaY: 240, deltaMode: 0, ctrlKey: false }),
  );
});

test("a press becomes a drag only after more than four pixels of travel", () => {
  const start = { x: 100, y: 100 };
  assert.equal(exceedsDragThreshold(start, start), false);
  assert.equal(exceedsDragThreshold(start, { x: 104, y: 100 }), false);
  assert.equal(exceedsDragThreshold(start, { x: 100, y: 96 }), false);
  assert.equal(exceedsDragThreshold(start, { x: 102, y: 103 }), false);
  assert.equal(exceedsDragThreshold(start, { x: 104.5, y: 100 }), true);
  assert.equal(exceedsDragThreshold(start, { x: 103, y: 103 }), true);
  assert.equal(exceedsDragThreshold(start, { x: 95, y: 100 }), true);
});
