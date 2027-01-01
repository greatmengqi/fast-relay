import { useEffect, useMemo, useRef, useState } from "react";
import { fuzzyScore } from "../fuzzy";

export interface PaletteEntry {
  id: string;
  kind: "cell" | "endpoint" | "lease" | "action";
  label: string;
  meta: string;
  keywords?: string;
  action: () => void;
}

interface CommandPaletteProps {
  open: boolean;
  entries: PaletteEntry[];
  onClose: () => void;
}

export function CommandPalette({ open, entries, onClose }: CommandPaletteProps) {
  const [query, setQuery] = useState("");
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!open) {
      return;
    }
    setQuery("");
    setActiveIndex(0);
    const timer = window.setTimeout(() => inputRef.current?.focus(), 20);
    return () => window.clearTimeout(timer);
  }, [open]);

  const results = useMemo(() => {
    const normalized = query.trim().toLowerCase();
    if (normalized.length === 0) {
      return entries.slice(0, 18);
    }
    const commandMode = ["drain", "revoke", "refresh", "toggle", "pause"].some(
      (word) => normalized === word || normalized.startsWith(`${word} `),
    );
    const pool = commandMode
      ? entries.filter((entry) => entry.kind === "action")
      : entries;
    return pool
      .map((entry) => ({
        entry,
        score: fuzzyScore(query, `${entry.label} ${entry.meta} ${entry.keywords ?? ""}`),
      }))
      .filter((item): item is { entry: PaletteEntry; score: number } => item.score !== null)
      .sort((a, b) => b.score - a.score)
      .slice(0, 18)
      .map((item) => item.entry);
  }, [entries, query]);

  useEffect(() => {
    if (!open) {
      return;
    }
    if (activeIndex >= results.length) {
      setActiveIndex(0);
    }
  }, [open, results.length, activeIndex]);

  if (!open) {
    return null;
  }

  const run = (entry: PaletteEntry | undefined): void => {
    if (!entry) {
      return;
    }
    onClose();
    entry.action();
  };

  return (
    <div
      className="palette-overlay"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) {
          onClose();
        }
      }}
    >
      <div className="palette-panel" role="dialog" aria-label="Command palette">
        <div className="palette-input-row">
          <span className="palette-prompt">⌘K</span>
          <input
            ref={inputRef}
            id="command-input"
            className="palette-input"
            value={query}
            placeholder="Search cells, endpoints, leases, drain/revoke, refresh, toggle pause…"
            aria-label="Command palette query"
            onChange={(event) => {
              setQuery(event.target.value);
              setActiveIndex(0);
            }}
            onKeyDown={(event) => {
              if (event.key === "ArrowDown") {
                event.preventDefault();
                setActiveIndex((index) =>
                  results.length === 0 ? 0 : (index + 1) % results.length,
                );
              } else if (event.key === "ArrowUp") {
                event.preventDefault();
                setActiveIndex((index) =>
                  results.length === 0 ? 0 : (index - 1 + results.length) % results.length,
                );
              } else if (event.key === "Enter") {
                event.preventDefault();
                run(results[activeIndex]);
              } else if (event.key === "Escape") {
                event.preventDefault();
                onClose();
              }
            }}
          />
          <kbd>ESC</kbd>
        </div>
        <div className="palette-results">
          {results.length === 0 && (
            <div className="dense-empty">NO COMMAND OR RESOURCE MATCHES</div>
          )}
          {results.map((entry, index) => (
            <button
              key={entry.id}
              className={`palette-item ${index === activeIndex ? "active" : ""}`}
              onMouseEnter={() => setActiveIndex(index)}
              onClick={() => run(entry)}
            >
              <span className={`palette-kind kind-${entry.kind}`}>
                {entry.kind === "action" ? "OP" : entry.kind.toUpperCase()}
              </span>
              <span className="palette-copy">
                <span className="palette-label">{entry.label}</span>
                <span className="palette-meta">{entry.meta}</span>
              </span>
              <span className="palette-enter">{index === activeIndex ? "↵" : ""}</span>
            </button>
          ))}
        </div>
        <div className="palette-footer">
          <span>
            <kbd>↑</kbd>
            <kbd>↓</kbd> navigate
          </span>
          <span>
            <kbd>↵</kbd> run
          </span>
          <span>
            <kbd>esc</kbd> close
          </span>
          <span className="palette-footer-count">{results.length} results</span>
        </div>
      </div>
    </div>
  );
}
