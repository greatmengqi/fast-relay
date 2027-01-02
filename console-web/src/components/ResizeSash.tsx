import { useRef } from "react";

interface ResizeSashProps {
  /** The edge of the docked panel the sash lies on; the panel grows toward it. */
  edge: "top" | "left";
  value: number;
  min: number;
  defaultValue: number;
  keyboardStep: number;
  ariaLabel: string;
  title: string;
  /** The panel's size on screen, and the room it shares with its neighbour. */
  measure: () => { size: number; room: number };
  clamp: (size: number, room: number) => number;
  /** The size under the pointer while it drags, then `null` once it lets go. */
  onPreview: (size: number | null) => void;
  onCommit: (size: number) => void;
}

interface SashDrag {
  readonly pointerId: number;
  readonly origin: number;
  readonly startSize: number;
  readonly room: number;
  readonly size: number | null;
}

/**
 * The draggable edge of a docked panel. A drag is previewed by the panel
 * alone and committed once, when the pointer is released.
 */
export function ResizeSash({
  edge,
  value,
  min,
  defaultValue,
  keyboardStep,
  ariaLabel,
  title,
  measure,
  clamp,
  onPreview,
  onCommit,
}: ResizeSashProps) {
  const dragRef = useRef<SashDrag | null>(null);
  const position = (event: React.PointerEvent): number =>
    edge === "top" ? event.clientY : event.clientX;
  const growKey = edge === "top" ? "ArrowUp" : "ArrowLeft";
  const shrinkKey = edge === "top" ? "ArrowDown" : "ArrowRight";

  const endDrag = (event: React.PointerEvent<HTMLDivElement>) => {
    const drag = dragRef.current;
    if (!drag || drag.pointerId !== event.pointerId) {
      return;
    }
    dragRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    onPreview(null);
    if (event.type === "pointerup" && drag.size !== null) {
      onCommit(drag.size);
    }
  };

  return (
    <div
      className={`resize-sash ${edge}`}
      role="separator"
      aria-orientation={edge === "top" ? "horizontal" : "vertical"}
      aria-label={ariaLabel}
      aria-valuemin={min}
      aria-valuenow={Math.round(value)}
      tabIndex={0}
      title={title}
      onPointerDown={(event) => {
        if (event.button !== 0) {
          return;
        }
        event.preventDefault();
        event.currentTarget.setPointerCapture(event.pointerId);
        const { size, room } = measure();
        dragRef.current = {
          pointerId: event.pointerId,
          origin: position(event),
          startSize: size,
          room,
          size: null,
        };
      }}
      onPointerMove={(event) => {
        const drag = dragRef.current;
        if (!drag || drag.pointerId !== event.pointerId) {
          return;
        }
        const size = clamp(drag.startSize + drag.origin - position(event), drag.room);
        dragRef.current = { ...drag, size };
        onPreview(size);
      }}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onDoubleClick={() => onCommit(clamp(defaultValue, measure().room))}
      onKeyDown={(event) => {
        if (event.key === growKey || event.key === shrinkKey) {
          event.preventDefault();
          const { size, room } = measure();
          onCommit(
            clamp(size + (event.key === growKey ? keyboardStep : -keyboardStep), room),
          );
        } else if (event.key === "Enter") {
          event.preventDefault();
          onCommit(clamp(defaultValue, measure().room));
        }
      }}
    />
  );
}
