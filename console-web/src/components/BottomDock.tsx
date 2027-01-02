import {
  createContext,
  useContext,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import { ChevronDown, ChevronUp, Maximize2, Minimize2 } from "lucide-react";
import {
  DOCK_DEFAULT_HEIGHT,
  DOCK_KEYBOARD_STEP,
  DOCK_MIN_HEIGHT,
  STAGE_MIN_HEIGHT,
  clampDockHeight,
  selectDockTab,
  toggleDockMaximized,
  toggleDockMode,
  type DockLayout,
} from "../dockLayout";
import { useI18n } from "../i18n";
import type { DockTab } from "../types";
import { ResizeSash } from "./ResizeSash";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "./ui/tabs";

export interface DockTabSpec {
  id: DockTab;
  label: string;
  icon: ReactNode;
  count: string;
}

interface BottomDockProps {
  tabs: readonly DockTabSpec[];
  layout: DockLayout;
  onLayoutChange: (update: (layout: DockLayout) => DockLayout) => void;
  children: ReactNode;
}

const DockToolsContext = createContext<HTMLElement | null>(null);

/** Renders its children in the dock header, beside the tabs, while the dock is open. */
export function DockTools({ children }: { children: ReactNode }) {
  const container = useContext(DockToolsContext);
  return container ? createPortal(children, container) : null;
}

/**
 * The panel docked to the bottom edge of the stage. It collapses downward
 * into a bar of its own tabs, and any of those tabs opens it again.
 */
export function BottomDock({ tabs, layout, onLayoutChange, children }: BottomDockProps) {
  const { t } = useI18n();
  const dockRef = useRef<HTMLElement>(null);
  const [dragHeight, setDragHeight] = useState<number | null>(null);
  const [toolsContainer, setToolsContainer] = useState<HTMLElement | null>(null);
  const collapsed = layout.mode === "collapsed";
  const height = dragHeight ?? layout.height;

  // The dock and the stage above it share their parent's height.
  const measure = () => ({
    size: dockRef.current?.getBoundingClientRect().height ?? layout.height,
    room:
      dockRef.current?.parentElement?.clientHeight ??
      DOCK_MIN_HEIGHT + STAGE_MIN_HEIGHT,
  });

  return (
    <Tabs
      asChild
      value={layout.tab}
      activationMode="manual"
      onValueChange={(value) =>
        onLayoutChange((current) => selectDockTab(current, value as DockTab))
      }
    >
      <section
        ref={dockRef}
        className="bottom-dock"
        data-mode={layout.mode}
        data-resizing={dragHeight !== null ? "" : undefined}
        style={{ "--dock-height": `${height}px` } as React.CSSProperties}
        aria-label={t("dock.aria")}
      >
        {layout.mode === "open" && (
          <ResizeSash
            edge="top"
            value={height}
            min={DOCK_MIN_HEIGHT}
            defaultValue={DOCK_DEFAULT_HEIGHT}
            keyboardStep={DOCK_KEYBOARD_STEP}
            ariaLabel={t("dock.resizeAria")}
            title={t("dock.resizeTitle")}
            measure={measure}
            clamp={clampDockHeight}
            onPreview={setDragHeight}
            onCommit={(next) =>
              onLayoutChange((current) => ({ ...current, height: next }))
            }
          />
        )}
        <div className="dock-header">
          <TabsList className="dock-tabs" aria-label={t("dock.tabsAria")}>
            {tabs.map((tab) => (
              <TabsTrigger
                key={tab.id}
                value={tab.id}
                className="dock-tab"
                onClick={() =>
                  onLayoutChange((current) => selectDockTab(current, tab.id))
                }
              >
                {tab.icon}
                <span className="dock-tab-label">{tab.label}</span>
                <span className="tab-count">{tab.count}</span>
              </TabsTrigger>
            ))}
          </TabsList>
          {!collapsed && <div className="dock-tools" ref={setToolsContainer} />}
          <div className="dock-actions">
            {!collapsed && (
              <button
                type="button"
                className="collapse-button"
                aria-pressed={layout.mode === "maximized"}
                aria-label={t(
                  layout.mode === "maximized" ? "dock.restoreAria" : "dock.maximizeAria",
                )}
                title={t(
                  layout.mode === "maximized" ? "dock.restoreAria" : "dock.maximizeAria",
                )}
                onClick={() =>
                  onLayoutChange((current) => ({
                    ...current,
                    mode: toggleDockMaximized(current.mode),
                  }))
                }
              >
                {layout.mode === "maximized" ? (
                  <Minimize2 className="h-3.5 w-3.5" />
                ) : (
                  <Maximize2 className="h-3.5 w-3.5" />
                )}
              </button>
            )}
            <button
              type="button"
              className="collapse-button"
              aria-expanded={!collapsed}
              aria-label={t(collapsed ? "dock.expandAria" : "dock.collapseAria")}
              title={t(collapsed ? "dock.expandTitle" : "dock.collapseTitle")}
              onClick={() =>
                onLayoutChange((current) => ({
                  ...current,
                  mode: toggleDockMode(current.mode),
                }))
              }
            >
              {collapsed ? (
                <ChevronUp className="h-3.5 w-3.5" />
              ) : (
                <ChevronDown className="h-3.5 w-3.5" />
              )}
            </button>
          </div>
        </div>
        <DockToolsContext.Provider value={collapsed ? null : toolsContainer}>
          <TabsContent
            value={layout.tab}
            forceMount
            hidden={collapsed}
            tabIndex={-1}
            className="dock-body"
          >
            {children}
          </TabsContent>
        </DockToolsContext.Provider>
      </section>
    </Tabs>
  );
}
