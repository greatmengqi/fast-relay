import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import type { AdminStatusResponse, DrainResponse, HealthResponse, RevokeResponse } from "./generated";
import type { ApiCall, AuthCredential, AuthKind } from "./api";
import { ApiError, DirectorClient } from "./api";
import { CommandPalette, type PaletteEntry } from "./components/CommandPalette";
import { DetailTables } from "./components/DetailTables";
import { Inspector } from "./components/Inspector";
import { Topology } from "./components/Topology";
import { Workbench } from "./components/Workbench";
import { createDiffState, diffStatus, type DiffState, type EventDraft, type LiveEvent } from "./events";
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

const STORAGE_KEY = "fast-relay.noc.auth.v1";
const API_LOG_LIMIT = 120;
const EVENT_LIMIT = 240;

interface ToastState {
  id: number;
  kind: "ok" | "err";
  text: string;
}

function loadStoredAuth(): AuthCredential | null {
  try {
    const raw = window.sessionStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return null;
    }
    const parsed = JSON.parse(raw) as Partial<AuthCredential>;
    if (
      (parsed.kind === "secret" || parsed.kind === "jwt") &&
      typeof parsed.value === "string" &&
      parsed.value
    ) {
      return { kind: parsed.kind, value: parsed.value };
    }
  } catch {
    // Ignore corrupt session storage.
  }
  return null;
}

function errorText(error: unknown): string {
  if (error instanceof ApiError) {
    return `${error.message} (HTTP ${error.status})`;
  }
  return error instanceof Error ? error.message : String(error);
}

export default function App() {
  const [auth, setAuth] = useState<AuthCredential | null>(() => loadStoredAuth());
  const [authKind, setAuthKind] = useState<AuthKind>("secret");
  const [authInput, setAuthInput] = useState("");
  const [authError, setAuthError] = useState<string | null>(null);
  const [authenticating, setAuthenticating] = useState(false);

  const [status, setStatus] = useState<AdminStatusResponse | null>(null);
  const [health, setHealth] = useState<HealthResponse | null>(null);
  const [history, setHistory] = useState<MetricSample[]>([]);
  const [lastSync, setLastSync] = useState<number | null>(null);
  const [fetchError, setFetchError] = useState<string | null>(null);
  const [pollSeconds, setPollSeconds] = useState<number>(2);
  const [selected, setSelected] = useState<Selection | null>(null);
  const [refreshNonce, setRefreshNonce] = useState(0);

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
  const [toast, setToast] = useState<ToastState | null>(null);

  const clientRef = useRef<DirectorClient | null>(null);
  const prevStatusRef = useRef<AdminStatusResponse | null>(null);
  const diffStateRef = useRef<DiffState>(createDiffState());
  const eventIdRef = useRef(1);

  useEffect(() => {
    if (!toast) {
      return;
    }
    const timer = window.setTimeout(() => setToast(null), 4200);
    return () => window.clearTimeout(timer);
  }, [toast]);

  const pushEvent = useCallback((draft: EventDraft) => {
    const event: LiveEvent = { id: eventIdRef.current++, ...draft };
    setEvents((current) => [event, ...current].slice(0, EVENT_LIMIT));
  }, []);

  const fallbackAuth = auth;
  useEffect(() => {
    if (!fallbackAuth) {
      return;
    }
    if (!clientRef.current) {
      clientRef.current = new DirectorClient(fallbackAuth, (call) => {
        setApiCalls((current) => [call, ...current].slice(0, API_LOG_LIMIT));
      });
    }
    const client = clientRef.current;
    let cancelled = false;
    let timer: number | undefined;

    const tick = async () => {
      try {
        const [nextStatus, directorRaw, nextHealth] = await Promise.all([
          client.status(true),
          client.metrics(),
          client.health(),
        ]);
        if (cancelled) {
          return;
        }
        const now = Date.now();
        const directorMetrics = parsePrometheus(directorRaw);
        const cellScrapes: Array<{ cellId: string; text: string }> = [];
        if (nextStatus.role !== "combined" && nextStatus.cells.length > 0) {
          const results = await Promise.all(
            nextStatus.cells.map(async (cell) => {
              try {
                const text = await client.cellMetricsText(cell.cell_id);
                return { cellId: cell.cell_id, text };
              } catch {
                return { cellId: cell.cell_id, text: "" };
              }
            }),
          );
          if (cancelled) {
            return;
          }
          for (const result of results) {
            if (result.text.length > 0) {
              cellScrapes.push(result);
            }
          }
        }
        const parsed =
          cellScrapes.length > 0
            ? mergeDirectorWithCells(
                directorMetrics,
                cellScrapes.map((scrape) => parsePrometheus(scrape.text)),
              )
            : directorMetrics;

        const drafts = diffStatus(
          prevStatusRef.current,
          nextStatus,
          now,
          diffStateRef.current,
        );
        if (drafts.length > 0) {
          const stamped = drafts.map((draft) => ({
            id: eventIdRef.current++,
            ...draft,
          }));
          setEvents((current) => [...stamped.reverse(), ...current].slice(0, EVENT_LIMIT));
        }
        prevStatusRef.current = nextStatus;
        setStatus(nextStatus);
        setHealth(nextHealth);
        setHistory((previous) => appendMetricSample(previous, parsed, now));
        setLastSync(now);
        setFetchError(null);
        setRawMetrics(buildRawScrape(directorRaw, cellScrapes));
        setMetricRows([
          ...parsePrometheusRows(directorRaw, "director"),
          ...cellScrapes.flatMap((scrape) =>
            parsePrometheusRows(scrape.text, scrape.cellId),
          ),
        ]);
      } catch (error) {
        if (!cancelled) {
          setFetchError(errorText(error));
        }
      }
      if (!cancelled && pollSeconds > 0) {
        timer = window.setTimeout(() => void tick(), pollSeconds * 1000);
      }
    };
    void tick();
    return () => {
      cancelled = true;
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
    };
  }, [fallbackAuth, pollSeconds, refreshNonce]);

  const refreshNow = useCallback(() => {
    setRefreshNonce((value) => value + 1);
  }, []);

  const togglePause = useCallback(() => {
    const next = pollSeconds === 0 ? 2 : 0;
    setPollSeconds(next);
    setToast({
      id: Date.now(),
      kind: "ok",
      text: next === 0 ? "live polling paused" : "live polling resumed · 2s",
    });
  }, [pollSeconds]);

  const handleDrain = useCallback(
    async (cellId: string, deadlineMs?: number): Promise<DrainResponse> => {
      const client = clientRef.current;
      if (!client) {
        throw new Error("Director client is not connected");
      }
      try {
        const response = await client.drain(
          cellId,
          deadlineMs === undefined ? {} : { deadline_ms: deadlineMs },
        );
        pushEvent({
          at: Date.now(),
          kind: "action",
          level: "warn",
          code: "API DRAIN",
          target: cellId,
          detail: `POST /v1/admin/cells/${cellId}/drain → draining=${response.draining} · notified_cell=${response.notified_cell}${deadlineMs === undefined ? "" : ` · deadline_ms=${deadlineMs}`}`,
        });
        setToast({
          id: Date.now(),
          kind: "ok",
          text: `drain ${cellId} · notified=${response.notified_cell}`,
        });
        refreshNow();
        return response;
      } catch (error) {
        const message = errorText(error);
        pushEvent({
          at: Date.now(),
          kind: "action",
          level: "danger",
          code: "API ERROR",
          target: cellId,
          detail: `drain failed · ${message}`,
        });
        setToast({ id: Date.now(), kind: "err", text: `drain failed: ${message}` });
        throw error;
      }
    },
    [pushEvent, refreshNow],
  );

  const handleRevoke = useCallback(
    async (target: {
      endpointId?: string;
      leaseId?: string;
      reason: string;
    }): Promise<RevokeResponse> => {
      const client = clientRef.current;
      if (!client) {
        throw new Error("Director client is not connected");
      }
      const label = target.leaseId
        ? `lease ${target.leaseId}`
        : `endpoint ${target.endpointId ?? ""}`;
      const eventTarget = target.leaseId ?? target.endpointId ?? "director";
      try {
        const response = await client.revoke({
          endpoint_id: target.endpointId,
          lease_id: target.leaseId,
          reason: target.reason,
        });
        pushEvent({
          at: Date.now(),
          kind: "action",
          level: "danger",
          code: "API REVOKE",
          target: eventTarget,
          detail: `POST /v1/admin/revoke ${target.leaseId ? "lease_id" : "endpoint_id"} → revoked=${response.revoked} · leases=${response.revoked_leases} · notified_cells=${response.notified_cells} · kicked_splices=${response.kicked_splices}`,
        });
        setToast({
          id: Date.now(),
          kind: "ok",
          text: `revoke ${label} · leases=${response.revoked_leases} kicked=${response.kicked_splices}`,
        });
        refreshNow();
        return response;
      } catch (error) {
        const message = errorText(error);
        pushEvent({
          at: Date.now(),
          kind: "action",
          level: "danger",
          code: "API ERROR",
          target: eventTarget,
          detail: `revoke failed · ${message}`,
        });
        setToast({ id: Date.now(), kind: "err", text: `revoke failed: ${message}` });
        throw error;
      }
    },
    [pushEvent, refreshNow],
  );

  const quickDrain = useCallback(
    (cellId: string) => {
      void handleDrain(cellId).catch(() => undefined);
    },
    [handleDrain],
  );

  const quickRevokeLease = useCallback(
    (leaseId: string) => {
      void handleRevoke({ leaseId, reason: "noc_console_inline" }).catch(() => undefined);
    },
    [handleRevoke],
  );

  const quickRevokeEndpoint = useCallback(
    (endpointId: string) => {
      void handleRevoke({ endpointId, reason: "noc_console_inline" }).catch(() => undefined);
    },
    [handleRevoke],
  );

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
        meta: "Fetch /v1/admin/status, /metrics and Cell metrics now",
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
    setAuthenticating(true);
    setAuthError(null);
    setApiCalls([]);
    const candidate: AuthCredential = { kind: authKind, value };
    const client = new DirectorClient(candidate, (call) => {
      setApiCalls((current) => [call, ...current].slice(0, API_LOG_LIMIT));
    });
    try {
      await client.status(true);
      prevStatusRef.current = null;
      diffStateRef.current = createDiffState();
      eventIdRef.current = 1;
      clientRef.current = client;
      setEvents([]);
      setStatus(null);
      setHealth(null);
      setHistory([]);
      setSelected(null);
      setLastSync(null);
      setFetchError(null);
      setMetricRows([]);
      setRawMetrics("");
      setFilters({ cells: "", routes: "", leases: "" });
      setActivePanel("cells");
      setLowerTab("events");
      setPollSeconds(2);
      setPaletteOpen(false);
      setAuth(candidate);
      window.sessionStorage.setItem(STORAGE_KEY, JSON.stringify(candidate));
      setAuthInput("");
    } catch (error) {
      setAuthError(errorText(error));
    } finally {
      setAuthenticating(false);
    }
  }

  function handleLogout(): void {
    window.sessionStorage.removeItem(STORAGE_KEY);
    clientRef.current = null;
    prevStatusRef.current = null;
    diffStateRef.current = createDiffState();
    setAuth(null);
    setStatus(null);
    setHealth(null);
    setHistory([]);
    setEvents([]);
    setApiCalls([]);
    setMetricRows([]);
    setRawMetrics("");
    setSelected(null);
    setLastSync(null);
    setFetchError(null);
    setPaletteOpen(false);
    setToast(null);
  }

  if (!auth) {
    return (
      <div className="login-shell">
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
            Director operator authentication. Credentials stay in this browser session and are
            sent only to the Director admin API.
          </p>
          <form onSubmit={(event) => void handleLogin(event)} className="login-form">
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
            <span><i className="status-dot healthy" /> ES256 capability plane</span>
            <span>DIRECTOR CONSOLE · OPS ROOM</span>
          </div>
        </div>
      </div>
    );
  }

  const sample = history.length > 0 ? history[history.length - 1] : undefined;
  const healthyCells = status ? status.cells.filter((cell) => cell.healthy).length : 0;
  const totalCells = status ? status.cells.length : 0;
  const totalCapacity = status
    ? status.cells.reduce((sum, cell) => sum + cell.capacity, 0)
    : 0;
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
            <i className="status-dot healthy" />
            DIRECTOR LINK
          </span>
          <span className="mono-meta">
            {health?.role ?? status?.role ?? "director"} · v{health?.version ?? status?.version ?? "—"} · {window.location.host}
          </span>
        </div>
        <div className="topbar-actions">
          <button
            className="palette-trigger"
            onClick={() => setPaletteOpen(true)}
            aria-label="Open command palette"
          >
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
          <button
            className="refresh-button"
            onClick={refreshNow}
            aria-label="Refresh now"
          >
            ⟳
          </button>
          <div className="operator-pill">
            <span className="operator-kind">{auth.kind === "secret" ? "ADMIN SECRET" : "ADMIN JWT"}</span>
            <span className="operator-role"><i className="status-dot healthy" /> OPERATOR</span>
          </div>
          <button className="logout-button" onClick={handleLogout}>
            EXIT
          </button>
        </div>
      </header>

      <div className={`workspace ${selected ? "inspector-open" : ""}`}>
        <main className="main-column">
          {fetchError && (
            <div className="error-banner">
              <span className="error-tag">TELEMETRY DEGRADED</span>
              <span>{fetchError}</span>
            </div>
          )}

          <section className="kpi-grid" aria-label="Key metrics">
            <div className="kpi-card accent-emerald">
              <div className="kpi-top">
                <span className="micro-label">ACTIVE SPLICES</span>
                <span className="kpi-glyph">⇄</span>
              </div>
              <div className="kpi-value">{formatCount(activeSplices)}</div>
              <div className="kpi-sub">
                <i className="status-dot healthy" /> relaying ciphertext
              </div>
            </div>
            <div className="kpi-card accent-cyan">
              <div className="kpi-top">
                <span className="micro-label">RELAY THROUGHPUT</span>
                <span className="kpi-glyph">↯</span>
              </div>
              <div className="kpi-value">{formatBytesRate(throughput)}</div>
              <div className="kpi-sub">total {formatCompact(sample?.bytesTotal ?? 0)} B relayed</div>
            </div>
            <div className="kpi-card accent-indigo">
              <div className="kpi-top">
                <span className="micro-label">ACTIVE LEASES</span>
                <span className="kpi-glyph">◇</span>
              </div>
              <div className="kpi-value">{formatCount(status?.active_leases ?? 0)}</div>
              <div className="kpi-sub">short-TTL ES256 grants</div>
            </div>
            <div className="kpi-card accent-emerald">
              <div className="kpi-top">
                <span className="micro-label">CELLS ONLINE</span>
                <span className="kpi-glyph">▣</span>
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
                <span className="kpi-glyph">◎</span>
              </div>
              <div className="kpi-value">{formatCount(status?.routes.length ?? 0)}</div>
              <div className="kpi-sub">{formatCount(sample?.controls ?? 0)} host control links</div>
            </div>
            <div className="kpi-card accent-rose">
              <div className="kpi-top">
                <span className="micro-label">REVOCATIONS</span>
                <span className="kpi-glyph">⊘</span>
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
          <Inspector
            status={status}
            selection={selected}
            onClose={() => setSelected(null)}
            onDrain={handleDrain}
            onRevoke={handleRevoke}
          />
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

      {toast && (
        <div className={`toast ${toast.kind}`} role="status">
          <span className="toast-dot" />
          <span>{toast.text}</span>
        </div>
      )}
    </div>
  );
}
