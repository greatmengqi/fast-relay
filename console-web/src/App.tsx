import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowDownUp,
  Ban,
  Boxes,
  ChevronDown,
  Command,
  Gauge,
  KeyRound,
  Layers,
  LogOut,
  Network,
  RefreshCw,
  Server,
  ShieldCheck,
} from "lucide-react";
import { toast } from "sonner";
import type { AdminStatusResponse, DrainResponse, RevokeResponse } from "./generated";
import type { ApiCall, AuthCredential, AuthKind } from "./api";
import { ApiError, DirectorClient } from "./api";
import { CommandPalette, type PaletteEntry } from "./components/CommandPalette";
import { ConnectionDialog } from "./components/ConnectionDialog";
import { DetailTables } from "./components/DetailTables";
import { Inspector } from "./components/Inspector";
import { Topology } from "./components/Topology";
import { Workbench } from "./components/Workbench";
import { Sheet, SheetContent } from "./components/ui/sheet";
import { Tooltip, TooltipContent, TooltipTrigger } from "./components/ui/tooltip";
import { createDiffState, diffStatus, type DiffState, type EventDraft, type LiveEvent } from "./events";
import {
  clearSession,
  describeBaseUrl,
  loadEnvironments,
  loadSelectedBaseUrl,
  loadStoredSession,
  normalizeBaseUrl,
  saveEnvironments,
  saveSelectedBaseUrl,
  saveSession,
  upsertEnvironment,
  type DirectorEnvironment,
} from "./environments";
import { getDesktopBridge } from "./desktop";
import { formatBytesRate, formatClock, formatCompact, formatCount } from "./format";
import { matchesFilter } from "./fuzzy";
import {
  appendMetricSample,
  buildRawScrape,
  mergeDirectorWithCells,
  parsePrometheus,
  parsePrometheusRows,
  type MetricSample,
  type PrometheusRow,
} from "./metrics";
import type { LowerTab, Selection, TablePanel } from "./types";

const API_LOG_LIMIT = 120;
const EVENT_LIMIT = 240;

function loadInitialBaseUrl(): string {
  const session = loadStoredSession();
  if (session) {
    return session.baseUrl;
  }
  return loadSelectedBaseUrl();
}

function loadInitialAuth(): AuthCredential | null {
  const session = loadStoredSession();
  if (!session) {
    return null;
  }
  return { kind: session.kind, value: session.value };
}

function errorText(error: unknown): string {
  if (error instanceof ApiError) {
    return `${error.message} (HTTP ${error.status})`;
  }
  return error instanceof Error ? error.message : String(error);
}

interface MetricsBundle {
  directorRaw: string;
  cellScrapes: Array<{ cellId: string; text: string }>;
  parsed: ReturnType<typeof parsePrometheus>;
  rows: PrometheusRow[];
  rawMetrics: string;
}

export default function App() {
  const queryClient = useQueryClient();
  const desktop = getDesktopBridge();

  const [baseUrl, setBaseUrl] = useState<string>(() => loadInitialBaseUrl());
  const [auth, setAuth] = useState<AuthCredential | null>(() => loadInitialAuth());
  const [environments, setEnvironments] = useState<DirectorEnvironment[]>(() => loadEnvironments());
  const [authKind, setAuthKind] = useState<AuthKind>("secret");
  const [authInput, setAuthInput] = useState("");
  const [authError, setAuthError] = useState<string | null>(null);
  const [authenticating, setAuthenticating] = useState(false);
  const [connectionOpen, setConnectionOpen] = useState(false);

  const [health, setHealth] = useState<null | { role: string; version: string }>(null);
  const [history, setHistory] = useState<MetricSample[]>([]);
  const [lastSync, setLastSync] = useState<number | null>(null);
  const [pollSeconds, setPollSeconds] = useState<number>(2);
  const [selected, setSelected] = useState<Selection | null>(null);

  const [events, setEvents] = useState<LiveEvent[]>([]);
  const [apiCalls, setApiCalls] = useState<ApiCall[]>([]);
  const [metricRows, setMetricRows] = useState<PrometheusRow[]>([]);
  const [rawMetrics, setRawMetrics] = useState("");
  const [filters, setFilters] = useState<Record<TablePanel, string>>({
    cells: "",
    routes: "",
    leases: "",
  });
  const [activePanel, setActivePanel] = useState<TablePanel>("cells");
  const [lowerTab, setLowerTab] = useState<LowerTab>("events");
  const [paletteOpen, setPaletteOpen] = useState(false);

  const prevStatusRef = useRef<AdminStatusResponse | null>(null);
  const diffStateRef = useRef<DiffState>(createDiffState());
  const eventIdRef = useRef(1);

  const pushEvent = useCallback((draft: EventDraft) => {
    const event: LiveEvent = { id: eventIdRef.current++, ...draft };
    setEvents((current) => [event, ...current].slice(0, EVENT_LIMIT));
  }, []);

  const client = useMemo(() => {
    if (!auth) {
      return null;
    }
    return new DirectorClient(baseUrl, auth, (call) => {
      setApiCalls((current) => [call, ...current].slice(0, API_LOG_LIMIT));
    });
  }, [baseUrl, auth]);

  const pollInterval = pollSeconds > 0 ? pollSeconds * 1000 : false;

  const statusQuery = useQuery({
    queryKey: ["director", baseUrl, "status"],
    enabled: client !== null,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async () => {
      if (!client) {
        throw new Error("Director client is not connected");
      }
      return client.status();
    },
  });

  const healthQuery = useQuery({
    queryKey: ["director", baseUrl, "health"],
    enabled: client !== null,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async () => {
      if (!client) {
        throw new Error("Director client is not connected");
      }
      return client.health();
    },
  });

  const statusData = statusQuery.data;
  const cellIdKey = useMemo(
    () =>
      (statusData?.cells ?? [])
        .map((cell) => cell.cell_id)
        .sort()
        .join(","),
    [statusData],
  );

  const metricsQuery = useQuery({
    queryKey: ["director", baseUrl, "metrics", cellIdKey],
    enabled: client !== null && statusData !== undefined,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async (): Promise<MetricsBundle> => {
      if (!client) {
        throw new Error("Director client is not connected");
      }
      const directorRaw = await client.metrics();
      const cellScrapes: Array<{ cellId: string; text: string }> = [];
      if (statusData && statusData.role !== "combined" && statusData.cells.length > 0) {
        const results = await Promise.all(
          statusData.cells.map(async (cell) => {
            try {
              const text = await client.cellMetricsText(cell.cell_id);
              return { cellId: cell.cell_id, text };
            } catch {
              return { cellId: cell.cell_id, text: "" };
            }
          }),
        );
        for (const result of results) {
          if (result.text.length > 0) {
            cellScrapes.push(result);
          }
        }
      }
      const directorMetrics = parsePrometheus(directorRaw);
      const parsed =
        cellScrapes.length > 0
          ? mergeDirectorWithCells(
              directorMetrics,
              cellScrapes.map((scrape) => parsePrometheus(scrape.text)),
            )
          : directorMetrics;
      return {
        directorRaw,
        cellScrapes,
        parsed,
        rows: [
          ...parsePrometheusRows(directorRaw, "director"),
          ...cellScrapes.flatMap((scrape) =>
            parsePrometheusRows(scrape.text, scrape.cellId),
          ),
        ],
        rawMetrics: buildRawScrape(directorRaw, cellScrapes),
      };
    },
  });

  useEffect(() => {
    const nextHealth = healthQuery.data;
    if (nextHealth) {
      setHealth({ role: nextHealth.role, version: nextHealth.version });
    }
  }, [healthQuery.data]);

  useEffect(() => {
    const status = statusQuery.data;
    if (!status) {
      return;
    }
    const now = status.server_time_unix_ms || Date.now();
    const drafts = diffStatus(prevStatusRef.current, status, now, diffStateRef.current);
    prevStatusRef.current = status;
    if (drafts.length > 0) {
      const stamped = drafts.map((draft) => ({
        id: eventIdRef.current++,
        ...draft,
      }));
      setEvents((current) => [...stamped.reverse(), ...current].slice(0, EVENT_LIMIT));
    }
    setLastSync(Date.now());
  }, [statusQuery.data, statusQuery.dataUpdatedAt]);

  useEffect(() => {
    const bundle = metricsQuery.data;
    if (!bundle) {
      return;
    }
    const now = Date.now();
    setHistory((previous) => appendMetricSample(previous, bundle.parsed, now));
    setMetricRows(bundle.rows);
    setRawMetrics(bundle.rawMetrics);
    setLastSync(now);
  }, [metricsQuery.data, metricsQuery.dataUpdatedAt]);

  useEffect(() => {
    prevStatusRef.current = null;
    diffStateRef.current = createDiffState();
    eventIdRef.current = 1;
  }, [baseUrl, auth]);

  useEffect(() => {
    if (!desktop) {
      return;
    }
    desktop.onOpenCommandPalette(() => setPaletteOpen(true));
  }, [desktop]);

  const resetConsoleState = useCallback(() => {
    setEvents([]);
    setApiCalls([]);
    setHistory([]);
    setSelected(null);
    setLastSync(null);
    setMetricRows([]);
    setRawMetrics("");
    setFilters({ cells: "", routes: "", leases: "" });
    setActivePanel("cells");
    setLowerTab("events");
    setPollSeconds(2);
    setPaletteOpen(false);
    setHealth(null);
  }, []);

  const refreshNow = useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
  }, [queryClient, baseUrl]);

  const togglePause = useCallback(() => {
    const next = pollSeconds === 0 ? 2 : 0;
    setPollSeconds(next);
    toast.info(next === 0 ? "Live polling paused" : "Live polling resumed · 2s");
  }, [pollSeconds]);

  const drainMutation = useMutation({
    mutationFn: async (variables: { cellId: string; deadlineMs?: number }) => {
      if (!client) {
        throw new Error("Director client is not connected");
      }
      return client.drain(
        variables.cellId,
        variables.deadlineMs === undefined ? {} : { deadline_ms: variables.deadlineMs },
      );
    },
    onSuccess: (response, variables) => {
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "warn",
        code: "API DRAIN",
        target: variables.cellId,
        detail: `POST /v1/admin/cells/${variables.cellId}/drain → draining=${response.draining} · notified_cell=${response.notified_cell}${variables.deadlineMs === undefined ? "" : ` · deadline_ms=${variables.deadlineMs}`}`,
      });
      toast.success(`Drain ${variables.cellId} · notified=${response.notified_cell}`);
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, variables) => {
      const message = errorText(error);
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API ERROR",
        target: variables.cellId,
        detail: `drain failed · ${message}`,
      });
      toast.error(`Drain ${variables.cellId} failed: ${message}`);
    },
  });

  const revokeMutation = useMutation({
    mutationFn: async (target: { endpointId?: string; leaseId?: string; reason: string }) => {
      if (!client) {
        throw new Error("Director client is not connected");
      }
      return client.revoke({
        endpoint_id: target.endpointId,
        lease_id: target.leaseId,
        reason: target.reason,
      });
    },
    onSuccess: (response, target) => {
      const label = target.leaseId ? `lease ${target.leaseId}` : `endpoint ${target.endpointId ?? ""}`;
      const eventTarget = target.leaseId ?? target.endpointId ?? "director";
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API REVOKE",
        target: eventTarget,
        detail: `POST /v1/admin/revoke ${target.leaseId ? "lease_id" : "endpoint_id"} → revoked=${response.revoked} · leases=${response.revoked_leases} · notified_cells=${response.notified_cells} · kicked_splices=${response.kicked_splices}`,
      });
      toast.success(
        `Revoke ${label} · leases=${response.revoked_leases} kicked=${response.kicked_splices}`,
      );
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, target) => {
      const message = errorText(error);
      const eventTarget = target.leaseId ?? target.endpointId ?? "director";
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API ERROR",
        target: eventTarget,
        detail: `revoke failed · ${message}`,
      });
      toast.error(`Revoke failed: ${message}`);
    },
  });

  const handleDrain = useCallback(
    async (cellId: string, deadlineMs?: number): Promise<DrainResponse> =>
      drainMutation.mutateAsync({ cellId, deadlineMs }),
    [drainMutation],
  );

  const handleRevoke = useCallback(
    async (target: {
      endpointId?: string;
      leaseId?: string;
      reason: string;
    }): Promise<RevokeResponse> => revokeMutation.mutateAsync(target),
    [revokeMutation],
  );

  const quickDrain = useCallback(
    (cellId: string) => {
      void drainMutation.mutateAsync({ cellId }).catch(() => undefined);
    },
    [drainMutation],
  );

  const quickRevokeLease = useCallback(
    (leaseId: string) => {
      void revokeMutation
        .mutateAsync({ leaseId, reason: "noc_console_inline" })
        .catch(() => undefined);
    },
    [revokeMutation],
  );

  const quickRevokeEndpoint = useCallback(
    (endpointId: string) => {
      void revokeMutation
        .mutateAsync({ endpointId, reason: "noc_console_inline" })
        .catch(() => undefined);
    },
    [revokeMutation],
  );

  const status = statusData ?? null;
  const fetchError = statusQuery.error ?? metricsQuery.error ?? healthQuery.error;

  const cells = useMemo(
    () =>
      (status?.cells ?? []).filter((cell) =>
        matchesFilter(
          `${cell.cell_id} ${cell.advertise_url} ${cell.internal_url} ${cell.endpoints.join(" ")} ${cell.healthy ? "healthy" : "unhealthy"} ${cell.draining ? "draining" : ""} epoch ${cell.epoch}`,
          filters.cells,
        ),
      ),
    [status, filters.cells],
  );
  const routes = useMemo(
    () =>
      (status?.routes ?? []).filter((route) =>
        matchesFilter(
          `${route.endpoint_id} ${route.cell_id} epoch ${route.epoch} route`,
          filters.routes,
        ),
      ),
    [status, filters.routes],
  );
  const leases = useMemo(
    () =>
      (status?.leases ?? []).filter((lease) =>
        matchesFilter(
          `${lease.lease_id} ${lease.endpoint_id} ${lease.subject} ${lease.cell_id} epoch ${lease.epoch}`,
          filters.leases,
        ),
      ),
    [status, filters.leases],
  );

  const paletteEntries = useMemo<PaletteEntry[]>(() => {
    const entries: PaletteEntry[] = [
      {
        id: "cmd-refresh",
        kind: "action",
        label: "refresh",
        meta: "Invalidate and refetch /v1/admin/status, /metrics, /healthz and Cell metrics",
        keywords: "reload snapshot telemetry",
        action: refreshNow,
      },
      {
        id: "cmd-pause",
        kind: "action",
        label: "toggle pause",
        meta:
          pollSeconds === 0
            ? "Resume live polling (2s cadence)"
            : `Pause live polling (currently ${pollSeconds}s cadence)`,
        keywords: "pause resume live stream polling cadence",
        action: togglePause,
      },
      {
        id: "cmd-environments",
        kind: "action",
        label: "switch director environment",
        meta: describeBaseUrl(baseUrl),
        keywords: "clusters connections saved environments director base url",
        action: () => setConnectionOpen(true),
      },
    ];
    if (!status) {
      return entries;
    }
    for (const cell of status.cells) {
      entries.push({
        id: `cell-${cell.cell_id}`,
        kind: "cell",
        label: `cell ${cell.cell_id}`,
        meta: `${cell.healthy ? "healthy" : "unhealthy"}${cell.draining ? " · draining" : ""} · ${cell.active_splices}/${cell.capacity} splices · epoch ${cell.epoch}`,
        keywords: `${cell.cell_id} ${cell.endpoints.join(" ")} inspect`,
        action: () => setSelected({ kind: "cell", id: cell.cell_id }),
      });
      entries.push({
        id: `drain-${cell.cell_id}`,
        kind: "action",
        label: `drain ${cell.cell_id}`,
        meta: `POST /v1/admin/cells/${cell.cell_id}/drain · route new resolves away`,
        keywords: `drain ${cell.cell_id} cell`,
        action: () => quickDrain(cell.cell_id),
      });
    }
    for (const route of status.routes) {
      entries.push({
        id: `endpoint-${route.endpoint_id}`,
        kind: "endpoint",
        label: `endpoint ${route.endpoint_id}`,
        meta: `route → ${route.cell_id} · epoch ${route.epoch}`,
        keywords: `inspect ${route.endpoint_id} route`,
        action: () => setSelected({ kind: "endpoint", id: route.endpoint_id }),
      });
      entries.push({
        id: `revoke-endpoint-${route.endpoint_id}`,
        kind: "action",
        label: `revoke ${route.endpoint_id}`,
        meta: `POST /v1/admin/revoke · endpoint_id=${route.endpoint_id}`,
        keywords: `revoke endpoint ${route.endpoint_id}`,
        action: () => quickRevokeEndpoint(route.endpoint_id),
      });
    }
    for (const lease of status.leases ?? []) {
      entries.push({
        id: `lease-${lease.lease_id}`,
        kind: "lease",
        label: `lease ${lease.lease_id}`,
        meta: `${lease.endpoint_id} → ${lease.cell_id} · ${lease.subject}`,
        keywords: `${lease.lease_id} ${lease.endpoint_id} ${lease.subject} inspect`,
        action: () => setSelected({ kind: "lease", id: lease.lease_id }),
      });
      entries.push({
        id: `revoke-lease-${lease.lease_id}`,
        kind: "action",
        label: `revoke ${lease.lease_id}`,
        meta: `POST /v1/admin/revoke · lease_id=${lease.lease_id}`,
        keywords: `revoke lease ${lease.lease_id} ${lease.endpoint_id}`,
        action: () => quickRevokeLease(lease.lease_id),
      });
    }
    return entries;
  }, [
    status,
    pollSeconds,
    refreshNow,
    togglePause,
    quickDrain,
    quickRevokeEndpoint,
    quickRevokeLease,
    baseUrl,
  ]);

  useEffect(() => {
    if (!auth) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      const target = event.target as HTMLElement | null;
      const typing =
        target !== null &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setPaletteOpen((open) => !open);
        return;
      }
      if (event.key === "Escape") {
        if (paletteOpen) {
          setPaletteOpen(false);
          return;
        }
        if (typing) {
          target.blur();
          return;
        }
        if (selected) {
          setSelected(null);
        }
        return;
      }
      if (paletteOpen || typing || event.metaKey || event.ctrlKey || event.altKey) {
        return;
      }
      if (event.key === "/") {
        event.preventDefault();
        document.getElementById(`filter-${activePanel}`)?.focus();
        return;
      }
      if (event.key === "j" || event.key === "k") {
        event.preventDefault();
        const items: Selection[] =
          activePanel === "cells"
            ? cells.map((cell) => ({ kind: "cell", id: cell.cell_id }))
            : activePanel === "routes"
              ? routes.map((route) => ({ kind: "endpoint", id: route.endpoint_id }))
              : leases.map((lease) => ({ kind: "lease", id: lease.lease_id }));
        if (items.length === 0) {
          return;
        }
        const currentIndex = items.findIndex(
          (item) => selected?.kind === item.kind && selected.id === item.id,
        );
        const direction = event.key === "j" ? 1 : -1;
        const nextIndex =
          currentIndex === -1
            ? direction > 0
              ? 0
              : items.length - 1
            : (currentIndex + direction + items.length) % items.length;
        const next = items[nextIndex];
        if (next) {
          setSelected(next);
        }
        return;
      }
      if (event.key === "d") {
        event.preventDefault();
        const cellId = selected?.kind === "cell" ? selected.id : cells[0]?.cell_id;
        if (cellId) {
          quickDrain(cellId);
        }
        return;
      }
      if (event.key === "r") {
        event.preventDefault();
        if (activePanel === "leases" || selected?.kind === "lease") {
          const leaseId = selected?.kind === "lease" ? selected.id : leases[0]?.lease_id;
          if (leaseId) {
            quickRevokeLease(leaseId);
          }
        } else if (activePanel === "routes" || selected?.kind === "endpoint") {
          const endpointId =
            selected?.kind === "endpoint" ? selected.id : routes[0]?.endpoint_id;
          if (endpointId) {
            quickRevokeEndpoint(endpointId);
          }
        }
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [
    auth,
    paletteOpen,
    selected,
    activePanel,
    cells,
    routes,
    leases,
    quickDrain,
    quickRevokeLease,
    quickRevokeEndpoint,
  ]);

  async function handleLogin(event: FormEvent): Promise<void> {
    event.preventDefault();
    const value = authInput.trim();
    if (!value) {
      setAuthError("Enter an admin secret or admin JWT before authenticating.");
      return;
    }
    let normalized: string;
    try {
      normalized = normalizeBaseUrl(baseUrl);
    } catch (error) {
      setAuthError(error instanceof Error ? error.message : String(error));
      return;
    }
    setAuthenticating(true);
    setAuthError(null);
    const credential: AuthCredential = { kind: authKind, value };
    const candidate = new DirectorClient(normalized, credential, (call) => {
      setApiCalls((current) => [call, ...current].slice(0, API_LOG_LIMIT));
    });
    try {
      await candidate.status();
      const upserted = upsertEnvironment(environments, normalized);
      setEnvironments(upserted.environments);
      saveEnvironments(upserted.environments);
      saveSelectedBaseUrl(normalized);
      queryClient.removeQueries({ queryKey: ["director"] });
      resetConsoleState();
      setBaseUrl(normalized);
      setAuth(credential);
      saveSession({ baseUrl: normalized, kind: authKind, value });
      setAuthInput("");
      toast.success(`Connected to ${describeBaseUrl(normalized)}`);
    } catch (error) {
      setAuthError(errorText(error));
    } finally {
      setAuthenticating(false);
    }
  }

  function handleLogout(): void {
    clearSession();
    queryClient.removeQueries({ queryKey: ["director"] });
    setAuth(null);
    resetConsoleState();
  }

  function handleSelectBaseUrl(nextBaseUrl: string): void {
    if (nextBaseUrl !== baseUrl) {
      setBaseUrl(nextBaseUrl);
      setAuthError(null);
      saveSelectedBaseUrl(nextBaseUrl);
    }
  }

  function handleConnectEnvironment(nextBaseUrl: string): void {
    if (nextBaseUrl === baseUrl && auth) {
      setConnectionOpen(false);
      return;
    }
    clearSession();
    queryClient.removeQueries({ queryKey: ["director"] });
    setBaseUrl(nextBaseUrl);
    saveSelectedBaseUrl(nextBaseUrl);
    setAuth(null);
    resetConsoleState();
    toast.info(`Switched to ${describeBaseUrl(nextBaseUrl)} · authenticate to continue`);
  }

  function handleSaveEnvironment(name: string, nextBaseUrl: string): void {
    const upserted = upsertEnvironment(environments, nextBaseUrl, name);
    setEnvironments(upserted.environments);
    saveEnvironments(upserted.environments);
    toast.success(`Saved environment ${upserted.saved.name}`);
  }

  function handleDeleteEnvironment(id: string): void {
    const next = environments.filter((entry) => entry.id !== id);
    setEnvironments(next);
    saveEnvironments(next);
  }

  if (!auth) {
    return (
      <div className="login-shell">
        {desktop && <div className="desktop-drag-strip" />}
        <div className="login-grid" />
        <div className="login-card">
          <div className="login-brand">
            <div className="brand-mark large">
              <svg viewBox="0 0 40 40" aria-hidden="true">
                <polygon points="20,2 36,11 36,29 20,38 4,29 4,11" fill="none" stroke="#38bdf8" strokeWidth="1.6" />
                <polygon points="20,9 30,15 30,25 20,31 10,25 10,15" fill="none" stroke="#34d399" strokeWidth="1.2" opacity="0.7" />
                <circle cx="20" cy="20" r="3" fill="#34d399" />
              </svg>
            </div>
            <div>
              <div className="brand-kicker">FAST RELAY · DIRECTOR CONSOLE</div>
              <h1 className="login-title">NOC TELEMETRY CONTROL ROOM</h1>
            </div>
          </div>
          <p className="login-copy">
            Connect this console to any fast-relay Director. Credentials stay in this session and
            are sent only to the selected Director admin API.
          </p>
          <form onSubmit={(event) => void handleLogin(event)} className="login-form">
            <div>
              <label className="field-label flex items-center gap-1.5" htmlFor="director-base-url">
                <Server className="h-3 w-3 text-[#38bdf8]" /> DIRECTOR BASE URL
              </label>
              <input
                id="director-base-url"
                className="text-input"
                type="text"
                autoComplete="off"
                spellCheck={false}
                placeholder="same-origin · or http://127.0.0.1:19480"
                value={baseUrl}
                onChange={(event) => setBaseUrl(event.target.value)}
                disabled={authenticating}
              />
              {environments.length > 0 && (
                <div className="mt-2 flex flex-wrap gap-1.5">
                  {environments.map((environment) => (
                    <button
                      key={environment.id}
                      type="button"
                      onClick={() => handleSelectBaseUrl(environment.baseUrl)}
                      className={`rounded-md border px-2 py-1 font-mono text-[8px] tracking-[0.06em] transition-colors ${
                        environment.baseUrl === baseUrl
                          ? "border-[#2c5d82] bg-[#10243a] text-[#7dd3fc]"
                          : "border-[#1e3148] bg-[#0a1320] text-[#7d8da6] hover:border-[#2a4664] hover:text-[#bfe0ff]"
                      }`}
                    >
                      {environment.name}
                    </button>
                  ))}
                </div>
              )}
            </div>
            <div className="auth-tabs">
              <button
                type="button"
                className={`auth-tab ${authKind === "secret" ? "active" : ""}`}
                onClick={() => setAuthKind("secret")}
              >
                ADMIN SECRET
              </button>
              <button
                type="button"
                className={`auth-tab ${authKind === "jwt" ? "active" : ""}`}
                onClick={() => setAuthKind("jwt")}
              >
                ADMIN JWT
              </button>
            </div>
            <label className="field-label" htmlFor="auth-input">
              {authKind === "secret" ? "x-fast-relay-admin-secret" : "Authorization: Bearer <jwt>"}
            </label>
            <input
              id="auth-input"
              className="text-input large"
              type="password"
              autoComplete="off"
              spellCheck={false}
              placeholder={authKind === "secret" ? "operator admin secret" : "eyJhbGciOiJFUzI1NiJ9…"}
              value={authInput}
              onChange={(event) => setAuthInput(event.target.value)}
              disabled={authenticating}
            />
            {authError && <div className="login-error">{authError}</div>}
            <button className="button cyan-solid login-submit" disabled={authenticating}>
              {authenticating ? "VERIFYING CREDENTIALS…" : "AUTHENTICATE"}
            </button>
          </form>
          <div className="login-footer">
            <span className="inline-flex items-center gap-1.5">
              <i className="status-dot healthy" /> ES256 capability plane
            </span>
            <span className="inline-flex items-center gap-1.5">
              {desktop ? (
                <>
                  <Layers className="h-3 w-3" /> DESKTOP v{desktop.appVersion} · {desktop.platform}
                </>
              ) : (
                <>
                  <ShieldCheck className="h-3 w-3" /> DIRECTOR CONSOLE · OPS ROOM
                </>
              )}
            </span>
          </div>
          <ConnectionDialog
            open={connectionOpen}
            onOpenChange={setConnectionOpen}
            currentBaseUrl={baseUrl}
            environments={environments}
            onConnect={handleConnectEnvironment}
            onSaveEnvironment={handleSaveEnvironment}
            onDeleteEnvironment={handleDeleteEnvironment}
          />
        </div>
      </div>
    );
  }

  const sample = history.length > 0 ? history[history.length - 1] : undefined;
  const healthyCells = status ? status.cells.filter((cell) => cell.healthy).length : 0;
  const totalCells = status ? status.cells.length : 0;
  const totalCapacity = status ? status.cells.reduce((sum, cell) => sum + cell.capacity, 0) : 0;
  const activeSplices = sample?.splices ?? 0;
  const throughput = sample?.throughputBps ?? 0;
  const nowUnixMs = status?.server_time_unix_ms ?? Date.now();

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <div className="brand-mark">
            <svg viewBox="0 0 40 40" aria-hidden="true">
              <polygon points="20,2 36,11 36,29 20,38 4,29 4,11" fill="none" stroke="#38bdf8" strokeWidth="1.7" />
              <polygon points="20,9 30,15 30,25 20,31 10,25 10,15" fill="none" stroke="#34d399" strokeWidth="1.2" opacity="0.7" />
              <circle cx="20" cy="20" r="3" fill="#34d399" className="status-core-pulse" />
            </svg>
          </div>
          <div>
            <div className="brand-kicker">FAST RELAY · DIRECTOR CONSOLE</div>
            <div className="brand-title">NOC TELEMETRY CONTROL ROOM</div>
          </div>
        </div>
        <div className="topbar-center">
          <span className="link-pill">
            <i className={`status-dot ${fetchError ? "unhealthy" : "healthy"}`} />
            DIRECTOR LINK
          </span>
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                className="connection-pill"
                onClick={() => setConnectionOpen(true)}
                aria-label="Director connection environments"
              >
                <Server className="h-3 w-3 shrink-0 text-[#38bdf8]" />
                <span className="max-w-[190px] truncate">{describeBaseUrl(baseUrl)}</span>
                <ChevronDown className="h-3 w-3 shrink-0 text-[#5f7692]" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              Switch clusters, save Director Base URLs, or connect to a remote control plane.
            </TooltipContent>
          </Tooltip>
          <span className="mono-meta">
            {health?.role ?? status?.role ?? "director"} · v{health?.version ?? status?.version ?? "—"}
          </span>
        </div>
        <div className="topbar-actions">
          <button
            className="palette-trigger"
            onClick={() => setPaletteOpen(true)}
            aria-label="Open command palette"
          >
            <Command className="h-3 w-3" />
            <kbd>⌘K</kbd>
            <span>COMMANDS</span>
          </button>
          <div className="cadence-group" role="group" aria-label="Polling cadence">
            {[2, 5].map((seconds) => (
              <button
                key={seconds}
                className={`cadence-button ${pollSeconds === seconds ? "active" : ""}`}
                onClick={() => setPollSeconds(seconds)}
              >
                {seconds}S
              </button>
            ))}
            <button
              className={`cadence-button ${pollSeconds === 0 ? "active" : ""}`}
              onClick={() => setPollSeconds(0)}
            >
              PAUSE
            </button>
          </div>
          <Tooltip>
            <TooltipTrigger asChild>
              <button className="refresh-button" onClick={refreshNow} aria-label="Refresh now">
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">Invalidate cached queries and refetch all telemetry now</TooltipContent>
          </Tooltip>
          <div className="operator-pill">
            <span className="operator-kind">
              {auth.kind === "secret" ? "ADMIN SECRET" : "ADMIN JWT"}
            </span>
            <span className="operator-role">
              <i className="status-dot healthy" /> OPERATOR
            </span>
          </div>
          <button className="logout-button" onClick={handleLogout}>
            <LogOut className="h-3 w-3" />
            EXIT
          </button>
        </div>
      </header>

      <div className="workspace">
        <main className="main-column">
          {fetchError && (
            <div className="error-banner">
              <span className="error-tag">TELEMETRY DEGRADED</span>
              <span>{errorText(fetchError)}</span>
            </div>
          )}

          <section className="kpi-grid" aria-label="Key metrics">
            <div className="kpi-card accent-emerald">
              <div className="kpi-top">
                <span className="micro-label">ACTIVE SPLICES</span>
                <ArrowDownUp className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(activeSplices)}</div>
              <div className="kpi-sub">
                <i className="status-dot healthy" /> relaying ciphertext
              </div>
            </div>
            <div className="kpi-card accent-cyan">
              <div className="kpi-top">
                <span className="micro-label">RELAY THROUGHPUT</span>
                <Gauge className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatBytesRate(throughput)}</div>
              <div className="kpi-sub">total {formatCompact(sample?.bytesTotal ?? 0)} B relayed</div>
            </div>
            <div className="kpi-card accent-indigo">
              <div className="kpi-top">
                <span className="micro-label">ACTIVE LEASES</span>
                <KeyRound className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(status?.active_leases ?? 0)}</div>
              <div className="kpi-sub">short-TTL ES256 grants</div>
            </div>
            <div className="kpi-card accent-emerald">
              <div className="kpi-top">
                <span className="micro-label">CELLS ONLINE</span>
                <Boxes className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">
                {healthyCells}
                <span className="kpi-denom">/{totalCells}</span>
              </div>
              <div className="kpi-sub">capacity {formatCount(totalCapacity)} splices</div>
            </div>
            <div className="kpi-card accent-sky">
              <div className="kpi-top">
                <span className="micro-label">ROUTES / CONTROLS</span>
                <Network className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(status?.routes.length ?? 0)}</div>
              <div className="kpi-sub">{formatCount(sample?.controls ?? 0)} host control links</div>
            </div>
            <div className="kpi-card accent-rose">
              <div className="kpi-top">
                <span className="micro-label">REVOCATIONS</span>
                <Ban className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(status?.revocations_total ?? 0)}</div>
              <div className="kpi-sub">
                kicked {formatCount(sample?.kickedTotal ?? 0)} splices total
              </div>
            </div>
          </section>

          <section className="panel topology-panel">
            <div className="panel-header compact">
              <div>
                <div className="micro-label accent-cyan">REAL-TIME FABRIC</div>
                <h2 className="panel-title">LIVE TOPOLOGY MATRIX</h2>
              </div>
              <div className="panel-header-stats">
                <span className="stat-chip">CELLS {healthyCells}/{totalCells}</span>
                <span className="stat-chip">ROUTES {formatCount(status?.routes.length ?? 0)}</span>
                <span className="stat-chip">SPLICES {formatCount(activeSplices)}</span>
                <span className="stat-chip">LEASES {formatCount(status?.active_leases ?? 0)}</span>
                <span className="sync-meta">
                  <i className={`status-dot ${pollSeconds === 0 ? "paused" : "healthy"}`} />
                  {pollSeconds === 0 ? "STREAM PAUSED" : `LIVE ${pollSeconds}S`}
                  {lastSync ? ` · ${formatClock(lastSync)}` : ""}
                </span>
              </div>
            </div>
            {status ? (
              <Topology status={status} selected={selected} onSelect={setSelected} />
            ) : (
              <div className="topology-empty">Loading director telemetry…</div>
            )}
          </section>

          <DetailTables
            cells={cells}
            routes={routes}
            leases={leases}
            totalCells={status?.cells.length ?? 0}
            totalRoutes={status?.routes.length ?? 0}
            totalLeases={status?.leases?.length ?? 0}
            nowUnixMs={nowUnixMs}
            selected={selected}
            activePanel={activePanel}
            filters={filters}
            onFilterChange={(panel, value) =>
              setFilters((current) => ({ ...current, [panel]: value }))
            }
            onActivatePanel={setActivePanel}
            onSelect={setSelected}
            onDrain={quickDrain}
            onRevokeLease={quickRevokeLease}
            onRevokeEndpoint={quickRevokeEndpoint}
          />

          <Workbench
            tab={lowerTab}
            onTabChange={setLowerTab}
            events={events}
            onClearEvents={() => setEvents([])}
            history={history}
            sample={sample}
            metricRows={metricRows}
            rawMetrics={rawMetrics}
            lastSync={lastSync}
            pollSeconds={pollSeconds}
            apiCalls={apiCalls}
            onClearApiCalls={() => setApiCalls([])}
          />
        </main>

        {selected && status && (
          <Sheet
            open={selected !== null}
            onOpenChange={(open) => {
              if (!open) {
                setSelected(null);
              }
            }}
          >
            <SheetContent side="right" title="Node Inspector" className="inspector-sheet-content">
              <Inspector
                status={status}
                selection={selected}
                onClose={() => setSelected(null)}
                onDrain={handleDrain}
                onRevoke={handleRevoke}
              />
            </SheetContent>
          </Sheet>
        )}
      </div>

      <footer className="shortcut-bar">
        <span className="shortcut-status">
          <i className={`status-dot ${pollSeconds === 0 ? "paused" : "healthy"}`} />
          {pollSeconds === 0 ? "STREAM PAUSED" : `LIVE ${pollSeconds}S`}
          {lastSync ? ` · ${formatClock(lastSync)}` : ""} · {events.length} events ·{" "}
          {apiCalls.length} API calls
        </span>
        <span className="shortcut-hints">
          <span><kbd>⌘K</kbd> palette</span>
          <span><kbd>j</kbd><kbd>k</kbd> select</span>
          <span><kbd>d</kbd> drain</span>
          <span><kbd>r</kbd> revoke</span>
          <span><kbd>/</kbd> filter</span>
          <span><kbd>esc</kbd> close</span>
        </span>
      </footer>

      {paletteOpen && (
        <CommandPalette
          open={paletteOpen}
          entries={paletteEntries}
          onClose={() => setPaletteOpen(false)}
        />
      )}

      <ConnectionDialog
        open={connectionOpen}
        onOpenChange={setConnectionOpen}
        currentBaseUrl={baseUrl}
        environments={environments}
        onConnect={handleConnectEnvironment}
        onSaveEnvironment={handleSaveEnvironment}
        onDeleteEnvironment={handleDeleteEnvironment}
      />
    </div>
  );
}
