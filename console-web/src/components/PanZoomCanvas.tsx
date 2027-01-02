import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { Minus, Plus, Scan } from "lucide-react";
import { useI18n } from "../i18n";
import { cn } from "../lib/utils";
import {
  FIT_VIEW,
  MAX_SCALE,
  MIN_SCALE,
  ZOOM_STEP,
  actualSizeTransform,
  exceedsDragThreshold,
  moveView,
  panBy,
  resolveTransform,
  wheelZoomFactor,
  zoomAt,
  zoomPercent,
  type Box,
  type Insets,
  type Point,
  type Size,
  type ViewMode,
  type ViewTransform,
} from "../viewport";

interface PanZoomCanvasProps {
  /** Bounding box of the drawing, in the drawing's own units. */
  content: Box;
  ariaLabel: string;
  /** Where the view starts; fitted when absent. */
  initialMode?: ViewMode;
  /** Told of every view change, so an owner can hand it back as `initialMode`. */
  onModeChange?: (mode: ViewMode) => void;
  children: ReactNode;
}

interface Gesture {
  readonly pointerId: number;
  readonly start: Point;
  readonly last: Point;
  readonly dragging: boolean;
}

const NO_VIEWPORT: Size = { width: 0, height: 0 };
// The top inset is the band the floating toolbar occupies, so a fitted drawing never lies under it.
const CANVAS_INSETS: Insets = { top: 44, right: 16, bottom: 16, left: 16 };

/**
 * An SVG viewport the user can pan by dragging and zoom with the wheel. It
 * starts fitted to its content and stays fitted until the user moves it; from
 * then on only the user moves it, whatever the content does.
 */
export function PanZoomCanvas({
  content,
  ariaLabel,
  initialMode,
  onModeChange,
  children,
}: PanZoomCanvasProps) {
  const { t } = useI18n();
  const containerRef = useRef<HTMLDivElement>(null);
  const svgRef = useRef<SVGSVGElement>(null);
  const gestureRef = useRef<Gesture | null>(null);
  const swallowClickRef = useRef(false);
  const [viewport, setViewport] = useState<Size>(NO_VIEWPORT);
  const [mode, setMode] = useState<ViewMode>(initialMode ?? FIT_VIEW);
  const [panning, setPanning] = useState(false);

  const box = useMemo<Box>(
    () => ({
      x: content.x,
      y: content.y,
      width: content.width,
      height: content.height,
    }),
    [content.x, content.y, content.width, content.height],
  );
  const resolve = useCallback(
    (current: ViewMode) => resolveTransform(current, box, viewport, CANVAS_INSETS),
    [box, viewport],
  );
  const transform = resolve(mode);
  const moveBy = useCallback(
    (move: (shown: ViewTransform) => ViewTransform) =>
      setMode((current) => moveView(current, resolve(current), move)),
    [resolve],
  );

  useLayoutEffect(() => {
    const container = containerRef.current;
    if (!container) {
      return;
    }
    const measure = () =>
      setViewport((previous) =>
        previous.width === container.clientWidth &&
        previous.height === container.clientHeight
          ? previous
          : { width: container.clientWidth, height: container.clientHeight },
      );
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(container);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    onModeChange?.(mode);
  }, [mode, onModeChange]);

  // React registers wheel listeners as passive, and a passive one cannot stop the page scrolling.
  useEffect(() => {
    const svg = svgRef.current;
    if (!svg) {
      return;
    }
    const onWheel = (event: WheelEvent) => {
      event.preventDefault();
      const bounds = svg.getBoundingClientRect();
      const anchor = {
        x: event.clientX - bounds.left,
        y: event.clientY - bounds.top,
      };
      const factor = wheelZoomFactor(event);
      moveBy((shown) => zoomAt(shown, anchor, factor));
    };
    svg.addEventListener("wheel", onWheel, { passive: false });
    return () => svg.removeEventListener("wheel", onWheel);
  }, [moveBy]);

  const zoomAroundCenter = (factor: number) =>
    moveBy((shown) =>
      zoomAt(shown, { x: viewport.width / 2, y: viewport.height / 2 }, factor),
    );

  const endGesture = (event: React.PointerEvent<SVGSVGElement>) => {
    const gesture = gestureRef.current;
    if (!gesture || gesture.pointerId !== event.pointerId) {
      return;
    }
    gestureRef.current = null;
    if (!gesture.dragging) {
      return;
    }
    // The click that ends a drag belongs to the drag, not to the node under it.
    swallowClickRef.current = event.type === "pointerup";
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    setPanning(false);
  };

  const percent = zoomPercent(transform);

  return (
    <div
      ref={containerRef}
      className={cn("pan-zoom-canvas", panning && "is-panning")}
    >
      <svg
        ref={svgRef}
        className="topology-svg"
        role="group"
        aria-label={ariaLabel}
        onPointerDown={(event) => {
          if (event.button !== 0 || !event.isPrimary) {
            return;
          }
          const point = { x: event.clientX, y: event.clientY };
          swallowClickRef.current = false;
          gestureRef.current = {
            pointerId: event.pointerId,
            start: point,
            last: point,
            dragging: false,
          };
        }}
        onPointerMove={(event) => {
          const gesture = gestureRef.current;
          if (!gesture || gesture.pointerId !== event.pointerId) {
            return;
          }
          const point = { x: event.clientX, y: event.clientY };
          if (!gesture.dragging) {
            if (!exceedsDragThreshold(gesture.start, point)) {
              return;
            }
            // Captured only once it is a drag: a captured press would retarget its click to the canvas.
            event.currentTarget.setPointerCapture(event.pointerId);
            setPanning(true);
          }
          const delta = { x: point.x - gesture.last.x, y: point.y - gesture.last.y };
          gestureRef.current = { ...gesture, last: point, dragging: true };
          moveBy((shown) => panBy(shown, delta));
        }}
        onPointerUp={endGesture}
        onPointerCancel={endGesture}
        onClickCapture={(event) => {
          if (swallowClickRef.current) {
            swallowClickRef.current = false;
            event.preventDefault();
            event.stopPropagation();
          }
        }}
        onDoubleClick={(event) => {
          if (!(event.target as Element).closest('[role="button"]')) {
            setMode(FIT_VIEW);
          }
        }}
      >
        <g transform={`translate(${transform.x} ${transform.y}) scale(${transform.k})`}>
          {children}
        </g>
      </svg>
      <div
        className="canvas-toolbar"
        role="toolbar"
        aria-label={t("canvas.toolbarAria")}
      >
        <button
          type="button"
          className="canvas-tool"
          aria-label={t("canvas.zoomOut")}
          title={t("canvas.zoomOut")}
          disabled={transform.k <= MIN_SCALE}
          onClick={() => zoomAroundCenter(1 / ZOOM_STEP)}
        >
          <Minus className="h-3.5 w-3.5" />
        </button>
        <output
          className="canvas-zoom-badge"
          aria-label={t("canvas.zoomLevelAria", { percent })}
        >
          {percent}%
        </output>
        <button
          type="button"
          className="canvas-tool"
          aria-label={t("canvas.zoomIn")}
          title={t("canvas.zoomIn")}
          disabled={transform.k >= MAX_SCALE}
          onClick={() => zoomAroundCenter(ZOOM_STEP)}
        >
          <Plus className="h-3.5 w-3.5" />
        </button>
        <span className="canvas-tool-divider" aria-hidden="true" />
        <button
          type="button"
          className="canvas-tool labelled"
          aria-pressed={mode.kind === "fit"}
          title={t("canvas.fitTitle")}
          onClick={() => setMode(FIT_VIEW)}
        >
          <Scan className="h-3.5 w-3.5" />
          {t("canvas.fit")}
        </button>
        <button
          type="button"
          className="canvas-tool labelled"
          aria-label={t("canvas.resetAria")}
          title={t("canvas.resetAria")}
          onClick={() =>
            setMode({
              kind: "manual",
              transform: actualSizeTransform(box, viewport, CANVAS_INSETS),
            })
          }
        >
          1:1
        </button>
      </div>
    </div>
  );
}
