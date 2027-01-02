import { useRef, useState, type ReactNode } from "react";
import {
  CENTER_MIN_WIDTH,
  DOCK_KEYBOARD_STEP,
  INSPECTOR_DEFAULT_WIDTH,
  INSPECTOR_MIN_WIDTH,
  clampInspectorWidth,
} from "../dockLayout";
import { useI18n } from "../i18n";
import { ResizeSash } from "./ResizeSash";

interface InspectorDockProps {
  width: number;
  onWidthChange: (width: number) => void;
  children: ReactNode;
}

/**
 * The inspector docked to the right edge of the workspace. It takes its
 * width from the stage beside it instead of covering it, so the stage stays
 * usable while something is inspected.
 */
export function InspectorDock({ width, onWidthChange, children }: InspectorDockProps) {
  const { t } = useI18n();
  const dockRef = useRef<HTMLDivElement>(null);
  const [dragWidth, setDragWidth] = useState<number | null>(null);
  const shown = dragWidth ?? width;

  return (
    <div
      ref={dockRef}
      className="inspector-dock"
      data-resizing={dragWidth !== null ? "" : undefined}
      style={{ "--inspector-width": `${shown}px` } as React.CSSProperties}
    >
      <ResizeSash
        edge="left"
        value={shown}
        min={INSPECTOR_MIN_WIDTH}
        defaultValue={INSPECTOR_DEFAULT_WIDTH}
        keyboardStep={DOCK_KEYBOARD_STEP}
        ariaLabel={t("inspector.resizeAria")}
        title={t("dock.resizeTitle")}
        measure={() => ({
          size: dockRef.current?.getBoundingClientRect().width ?? width,
          room:
            dockRef.current?.parentElement?.clientWidth ??
            INSPECTOR_MIN_WIDTH + CENTER_MIN_WIDTH,
        })}
        clamp={clampInspectorWidth}
        onPreview={setDragWidth}
        onCommit={onWidthChange}
      />
      {children}
    </div>
  );
}
