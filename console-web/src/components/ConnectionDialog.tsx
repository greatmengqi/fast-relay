import { useState } from "react";
import { Check, Globe, Plus, Server, Trash2 } from "lucide-react";
import type { DirectorEnvironment } from "../environments";
import { describeBaseUrl, normalizeBaseUrl } from "../environments";
import { localizedEnvironmentName, useI18n } from "../i18n";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";
import { Input } from "./ui/input";
import { cn } from "../lib/utils";

interface ConnectionDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  currentBaseUrl: string;
  environments: DirectorEnvironment[];
  onConnect: (baseUrl: string) => void;
  onSaveEnvironment: (name: string, baseUrl: string) => void;
  onDeleteEnvironment: (id: string) => void;
}

export function ConnectionDialog({
  open,
  onOpenChange,
  currentBaseUrl,
  environments,
  onConnect,
  onSaveEnvironment,
  onDeleteEnvironment,
}: ConnectionDialogProps) {
  const { locale, t } = useI18n();
  const [name, setName] = useState("");
  const [baseUrlInput, setBaseUrlInput] = useState("");
  const [error, setError] = useState<string | null>(null);

  function reset(): void {
    setName("");
    setBaseUrlInput("");
    setError(null);
  }

  function handleSave(): void {
    try {
      const normalized = normalizeBaseUrl(baseUrlInput, {
        protocol: t("env.errorProtocol"),
        invalid: t("env.errorInvalid"),
      });
      onSaveEnvironment(name.trim(), normalized);
      reset();
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          reset();
        }
        onOpenChange(next);
      }}
    >
      <DialogContent className="w-[640px]">
        <DialogHeader>
          <div className="flex items-center gap-2">
            <Server className="h-4 w-4 text-[#38bdf8]" />
            <DialogTitle className="font-mono text-[15px] font-semibold uppercase tracking-[0.16em] text-[#bfe0ff]">
              {t("connection.title")}
            </DialogTitle>
          </div>
          <DialogDescription className="font-mono text-[12px] leading-relaxed tracking-[0.04em] text-[#7d8da6]">
            {t("connection.description")}
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-4 px-5 py-4">
          <div className="rounded-lg border border-[#1c2a3d] bg-[#070d16] px-3 py-2.5">
            <div className="font-mono text-[12px] uppercase tracking-[0.14em] text-[#5f7692]">
              {t("connection.currentLink")}
            </div>
            <div className="mt-1 flex items-center gap-2 font-mono text-[14px] text-[#d7e6f8]">
              <span className="h-1.5 w-1.5 rounded-full bg-emerald-400 shadow-[0_0_8px_rgba(52,211,153,0.7)]" />
              {describeBaseUrl(currentBaseUrl, t("common.sameOrigin"))}
            </div>
          </div>

          <div className="space-y-2">
            <div className="font-mono text-[12px] uppercase tracking-[0.14em] text-[#5f7692]">
              {t("connection.savedEnvironments")}
            </div>
            {environments.length === 0 && (
              <div className="rounded-lg border border-dashed border-[#1f3148] px-3 py-4 text-center font-mono text-[12px] text-[#566780]">
                {t("connection.empty")}
              </div>
            )}
            <div className="max-h-[190px] space-y-1.5 overflow-y-auto pr-0.5">
              {environments.map((environment) => {
                const active = environment.baseUrl === currentBaseUrl;
                const displayName = localizedEnvironmentName(environment.name, locale);
                return (
                  <div
                    key={environment.id}
                    className={cn(
                      "flex items-center gap-2.5 rounded-lg border px-3 py-2",
                      active
                        ? "border-[#2b5a7d] bg-[#0e2134]"
                        : "border-[#1a2b41] bg-[#0a1320]",
                    )}
                  >
                    <Globe
                      className={cn(
                        "h-3.5 w-3.5 shrink-0",
                        active ? "text-[#38bdf8]" : "text-[#5f7692]",
                      )}
                    />
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-mono text-[13.5px] font-medium text-[#e7eefb]">
                        {displayName}
                      </div>
                      <div className="truncate font-mono text-[13px] text-[#7d8da6]">
                        {describeBaseUrl(environment.baseUrl, t("common.sameOrigin"))}
                      </div>
                    </div>
                    {active ? (
                      <span className="inline-flex items-center gap-1 rounded border border-emerald-400/35 bg-emerald-400/10 px-1.5 py-0.5 font-mono text-[11px] font-semibold uppercase tracking-[0.08em] text-emerald-300">
                        <Check className="h-2.5 w-2.5" /> {t("connection.active")}
                      </span>
                    ) : (
                      <Button
                        size="sm"
                        variant="outline"
                        onClick={() => {
                          onConnect(environment.baseUrl);
                          onOpenChange(false);
                        }}
                      >
                        {t("connection.connect")}
                      </Button>
                    )}
                    <Button
                      size="icon"
                      variant="ghost"
                      className="h-6 w-6 text-[#7d8da6] hover:text-rose-300"
                      aria-label={t("connection.deleteAria", { name: displayName })}
                      onClick={() => onDeleteEnvironment(environment.id)}
                    >
                      <Trash2 className="h-3 w-3" />
                    </Button>
                  </div>
                );
              })}
            </div>
          </div>

          <div className="rounded-lg border border-[#1c2a3d] bg-[#0a1320] p-3">
            <div className="mb-2 font-mono text-[12px] uppercase tracking-[0.14em] text-[#5f7692]">
              {t("connection.addEnvironment")}
            </div>
            <div className="grid grid-cols-[1fr_1.5fr_auto] gap-2">
              <Input
                value={name}
                onChange={(event) => setName(event.target.value)}
                placeholder={t("connection.namePlaceholder")}
                aria-label={t("connection.nameAria")}
              />
              <Input
                value={baseUrlInput}
                onChange={(event) => setBaseUrlInput(event.target.value)}
                placeholder="http://127.0.0.1:19480"
                aria-label={t("connection.baseUrlAria")}
              />
              <Button onClick={handleSave}>
                <Plus className="h-3 w-3" /> {t("connection.save")}
              </Button>
            </div>
            {error && (
              <div className="mt-2 font-mono text-[12px] text-rose-300">{error}</div>
            )}
          </div>
        </div>

        <DialogFooter>
          <Button variant="outline" onClick={() => onOpenChange(false)}>
            {t("common.close")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
