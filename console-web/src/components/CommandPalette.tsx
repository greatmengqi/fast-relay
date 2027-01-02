import { useEffect, useMemo, useState } from "react";
import { Command } from "cmdk";
import { Activity, Boxes, CornerDownLeft, Gauge, KeyRound, Search, ShieldCheck, Zap } from "lucide-react";
import { Dialog, DialogContent, DialogTitle } from "./ui/dialog";
import { LanguageToggle } from "./LanguageToggle";
import { cn } from "../lib/utils";
import { useI18n, type MessageKey } from "../i18n";

export interface PaletteEntry {
  id: string;
  kind: "cell" | "endpoint" | "lease" | "device" | "action";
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

const GROUPS: Array<{ kind: PaletteEntry["kind"]; headingKey: MessageKey }> = [
  { kind: "action", headingKey: "palette.groupOperations" },
  { kind: "cell", headingKey: "palette.groupCells" },
  { kind: "endpoint", headingKey: "palette.groupEndpoints" },
  { kind: "lease", headingKey: "palette.groupLeases" },
  { kind: "device", headingKey: "palette.groupDevices" },
];

function KindIcon({ kind }: { kind: PaletteEntry["kind"] }) {
  if (kind === "cell") {
    return <Boxes className="h-3.5 w-3.5" />;
  }
  if (kind === "endpoint") {
    return <Activity className="h-3.5 w-3.5" />;
  }
  if (kind === "lease") {
    return <KeyRound className="h-3.5 w-3.5" />;
  }
  if (kind === "device") {
    return <ShieldCheck className="h-3.5 w-3.5" />;
  }
  return <Zap className="h-3.5 w-3.5" />;
}

export function CommandPalette({ open, entries, onClose }: CommandPaletteProps) {
  const { t } = useI18n();
  const [query, setQuery] = useState("");

  useEffect(() => {
    if (!open) {
      setQuery("");
    }
  }, [open]);

  const grouped = useMemo(
    () =>
      GROUPS.map((group) => ({
        ...group,
        items: entries.filter((entry) => entry.kind === group.kind),
      })).filter((group) => group.items.length > 0),
    [entries],
  );

  const kindLabel = (kind: PaletteEntry["kind"]): string => {
    if (kind === "action") {
      return t("palette.kindAction");
    }
    if (kind === "cell") {
      return t("common.cell");
    }
    if (kind === "endpoint") {
      return t("common.endpoint");
    }
    if (kind === "device") {
      return t("common.device");
    }
    return t("common.lease");
  };

  const run = (entry: PaletteEntry | undefined): void => {
    if (!entry) {
      return;
    }
    onClose();
    entry.action();
  };

  return (
    <Dialog open={open} onOpenChange={(next) => (next ? undefined : onClose())}>
      <DialogContent
        showClose={false}
        className="palette-panel top-[72px] w-[660px] max-w-[calc(100vw-40px)] translate-y-0 border-[#2a4664] bg-[#0b1422] p-0"
        aria-label={t("palette.aria")}
      >
        <DialogTitle className="sr-only">{t("palette.title")}</DialogTitle>
        <Command
          label={t("palette.title")}
          className="flex max-h-[560px] flex-col overflow-hidden rounded-xl bg-gradient-to-b from-[#111c2e] to-[#0a111c]"
          loop
        >
          <div className="palette-input-row flex items-center gap-2.5 border-b border-[#1c2a3d] bg-[#0a1320] px-3 py-2.5">
            <span className="palette-prompt">⌘K</span>
            <Search className="h-3.5 w-3.5 text-[#5f7692]" />
            <Command.Input
              id="command-input"
              value={query}
              onValueChange={setQuery}
              autoFocus
              placeholder={t("palette.placeholder")}
              className="palette-input flex-1 border-0 bg-transparent font-mono text-[14.5px] text-[#eef5ff] outline-none placeholder:text-[#4f647f]"
            />
            <LanguageToggle compact />
            <kbd className="rounded border border-[#26445f] bg-[#0c1a2a] px-1.5 py-0.5 font-mono text-[12px] text-[#7dd3fc]">
              ESC
            </kbd>
          </div>
          <Command.List className="palette-results max-h-[430px] flex-1 overflow-y-auto p-1.5">
            <Command.Empty className="dense-empty flex items-center justify-center px-2 py-6 font-mono text-[12px] tracking-[0.08em] text-[#566780]">
              {t("palette.empty")}
            </Command.Empty>
            {grouped.map((group) => (
              <Command.Group
                key={group.kind}
                heading={
                  <span className="flex items-center gap-1.5 px-2 pb-1 pt-2 font-mono text-[12px] font-semibold uppercase tracking-[0.16em] text-[#5f7692]">
                    <Gauge className="h-2.5 w-2.5" />
                    {t(group.headingKey)}
                    <span className="text-[#3c5068]">· {group.items.length}</span>
                  </span>
                }
              >
                {group.items.map((entry) => (
                  <Command.Item
                    key={entry.id}
                    value={`${entry.label} ${entry.meta} ${entry.keywords ?? ""}`}
                    keywords={[kindLabel(entry.kind), entry.kind, entry.label]}
                    onSelect={() => run(entry)}
                    className={cn(
                      "group flex cursor-pointer items-center gap-2.5 rounded-lg border border-transparent px-2.5 py-2 outline-none transition-colors data-[selected=true]:border-[#23486d] data-[selected=true]:bg-[#10243a]",
                    )}
                  >
                    <span
                      className={cn(
                        "flex h-6 w-6 shrink-0 items-center justify-center rounded-md border border-[#22364f] bg-[#0a1320] text-[#7dd3fc] group-data-[selected=true]:border-[#38bdf8]/50 group-data-[selected=true]:text-[#bae6fd]",
                        entry.kind === "cell" && "text-emerald-300",
                        entry.kind === "lease" && "text-rose-300",
                        entry.kind === "device" && "text-indigo-300",
                        entry.kind === "action" && "text-amber-300",
                      )}
                    >
                      <KindIcon kind={entry.kind} />
                    </span>
                    <span className="palette-copy flex min-w-0 flex-1 flex-col gap-0.5">
                      <span className="palette-label truncate font-mono text-[14px] font-medium text-[#e7eefb]">
                        {entry.label}
                      </span>
                      <span className="palette-meta truncate font-mono text-[13px] text-[#7d8da6]">
                        {entry.meta}
                      </span>
                    </span>
                    <span className="palette-kind rounded border border-[#22364f] bg-[#0a1320] px-1.5 py-0.5 font-mono text-[11px] font-semibold tracking-[0.1em] text-[#7d8da6]">
                      {kindLabel(entry.kind)}
                    </span>
                    <CornerDownLeft className="h-3 w-3 shrink-0 text-[#3c5068] group-data-[selected=true]:text-[#7dd3fc]" />
                  </Command.Item>
                ))}
              </Command.Group>
            ))}
          </Command.List>
          <div className="palette-footer flex items-center gap-3 border-t border-[#1c2a3d] bg-[#080f19] px-3 py-2 font-mono text-[12px] text-[#5f7692]">
            <span className="inline-flex items-center gap-1">
              <kbd>↑</kbd>
              <kbd>↓</kbd> {t("palette.navigate")}
            </span>
            <span className="inline-flex items-center gap-1">
              <kbd>↵</kbd> {t("palette.run")}
            </span>
            <span className="inline-flex items-center gap-1">
              <kbd>esc</kbd> {t("palette.close")}
            </span>
            <span className="ml-auto text-[#475c75]">{t("palette.engine")}</span>
          </div>
        </Command>
      </DialogContent>
    </Dialog>
  );
}
