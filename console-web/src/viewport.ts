/** Maps canvas content to pixels: `screen = world * k + (x, y)`. */
export interface ViewTransform {
  readonly x: number;
  readonly y: number;
  readonly k: number;
}

export interface Point {
  readonly x: number;
  readonly y: number;
}

export interface Size {
  readonly width: number;
  readonly height: number;
}

export interface Box extends Point, Size {}

/** Space kept clear between the viewport's edges and the content placed in it. */
export interface Insets {
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly left: number;
}

/**
 * How a canvas chooses its transform. `fit` is derived from the content and
 * the viewport on every render, so it follows a graph that grows. `manual` is
 * only ever written by the user's own pan and zoom, so a refresh of the data
 * cannot move it.
 */
export type ViewMode =
  | { readonly kind: "fit" }
  | { readonly kind: "manual"; readonly transform: ViewTransform };

export const MIN_SCALE = 0.25;
export const MAX_SCALE = 3.5;
/** A fit never magnifies a small graph past this. */
export const FIT_MAX_SCALE = 1.5;
/** A fit may go below `MIN_SCALE` to show all of a large graph, but not below this. */
export const FIT_MIN_SCALE = 0.1;
export const FIT_INSETS: Insets = { top: 16, right: 16, bottom: 16, left: 16 };
export const ZOOM_STEP = 1.25;
export const DRAG_THRESHOLD_PX = 4;
export const IDENTITY: ViewTransform = { x: 0, y: 0, k: 1 };
export const FIT_VIEW: ViewMode = { kind: "fit" };

const WHEEL_LINE_PX = 16;
const WHEEL_PAGE_PX = 400;
const WHEEL_MAX_PX = 240;
const WHEEL_SENSITIVITY = 0.0015;
const PINCH_SENSITIVITY = 0.01;

export function toWorld(transform: ViewTransform, screen: Point): Point {
  return {
    x: (screen.x - transform.x) / transform.k,
    y: (screen.y - transform.y) / transform.k,
  };
}

export function toScreen(transform: ViewTransform, world: Point): Point {
  return {
    x: world.x * transform.k + transform.x,
    y: world.y * transform.k + transform.y,
  };
}

/**
 * Scales by `factor`, keeping the world point under `anchor` where it is. The
 * result stays within `MIN_SCALE..MAX_SCALE`; a view fitted below that range
 * can be zoomed in from where it is but not out any further.
 */
export function zoomAt(
  transform: ViewTransform,
  anchor: Point,
  factor: number,
): ViewTransform {
  const k = Math.max(
    Math.min(MIN_SCALE, transform.k),
    Math.min(MAX_SCALE, transform.k * factor),
  );
  const ratio = k / transform.k;
  return {
    k,
    x: anchor.x - (anchor.x - transform.x) * ratio,
    y: anchor.y - (anchor.y - transform.y) * ratio,
  };
}

export function panBy(transform: ViewTransform, delta: Point): ViewTransform {
  return { k: transform.k, x: transform.x + delta.x, y: transform.y + delta.y };
}

/**
 * Centers `content` in the part of `viewport` inside `insets`, at the largest
 * scale that shows all of it. Content that is still too large at the smallest
 * fit scale is aligned to the top left instead, so the view opens on its start
 * and not on its middle.
 */
export function fitTransform(
  content: Box,
  viewport: Size,
  insets: Insets = FIT_INSETS,
): ViewTransform {
  const availableWidth = viewport.width - insets.left - insets.right;
  const availableHeight = viewport.height - insets.top - insets.bottom;
  if (
    content.width <= 0 ||
    content.height <= 0 ||
    availableWidth <= 0 ||
    availableHeight <= 0
  ) {
    return IDENTITY;
  }
  const scale = Math.min(
    availableWidth / content.width,
    availableHeight / content.height,
  );
  return placeAtScale(
    content,
    viewport,
    Math.max(FIT_MIN_SCALE, Math.min(FIT_MAX_SCALE, scale)),
    insets,
  );
}

/** The 1:1 view: one content unit per pixel. */
export function actualSizeTransform(
  content: Box,
  viewport: Size,
  insets: Insets = FIT_INSETS,
): ViewTransform {
  return placeAtScale(content, viewport, 1, insets);
}

export function resolveTransform(
  mode: ViewMode,
  content: Box,
  viewport: Size,
  insets: Insets = FIT_INSETS,
): ViewTransform {
  switch (mode.kind) {
    case "fit":
      return fitTransform(content, viewport, insets);
    case "manual":
      return mode.transform;
  }
}

/**
 * The view after the user applied `move` to what is shown. A move that changes
 * nothing, such as zooming out at the limit, leaves a fitted view fitted.
 */
export function moveView(
  mode: ViewMode,
  shown: ViewTransform,
  move: (transform: ViewTransform) => ViewTransform,
): ViewMode {
  const next = move(shown);
  return next.x === shown.x && next.y === shown.y && next.k === shown.k
    ? mode
    : { kind: "manual", transform: next };
}

/**
 * Zoom factor of one wheel event. A pinch arrives as a wheel event with
 * `ctrlKey` set and much smaller deltas, hence the second sensitivity.
 */
export function wheelZoomFactor(wheel: {
  deltaY: number;
  deltaMode: number;
  ctrlKey: boolean;
}): number {
  const pixels =
    wheel.deltaMode === 1
      ? wheel.deltaY * WHEEL_LINE_PX
      : wheel.deltaMode === 2
        ? wheel.deltaY * WHEEL_PAGE_PX
        : wheel.deltaY;
  const bounded = Math.max(-WHEEL_MAX_PX, Math.min(WHEEL_MAX_PX, pixels));
  return Math.exp(-bounded * (wheel.ctrlKey ? PINCH_SENSITIVITY : WHEEL_SENSITIVITY));
}

/** Whether the pointer moved far enough from where it went down to be a drag. */
export function exceedsDragThreshold(
  start: Point,
  current: Point,
  threshold: number = DRAG_THRESHOLD_PX,
): boolean {
  return Math.hypot(current.x - start.x, current.y - start.y) > threshold;
}

export function zoomPercent(transform: ViewTransform): number {
  return Math.round(transform.k * 100);
}

function placeAtScale(
  content: Box,
  viewport: Size,
  k: number,
  insets: Insets,
): ViewTransform {
  return {
    k,
    x:
      alignAxis(content.width * k, viewport.width, insets.left, insets.right) -
      content.x * k,
    y:
      alignAxis(content.height * k, viewport.height, insets.top, insets.bottom) -
      content.y * k,
  };
}

/** Where `extent` starts: centered between the two insets, or at the first when it does not fit. */
function alignAxis(
  extent: number,
  available: number,
  before: number,
  after: number,
): number {
  const room = available - before - after;
  return extent <= room ? before + (room - extent) / 2 : before;
}
