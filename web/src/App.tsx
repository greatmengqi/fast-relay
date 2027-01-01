import { useEffect, useState } from "react";
import type { FormEvent } from "react";
import type { AdminStatusResponse, HealthResponse } from "./generated";
import type { AuthCredential, AuthKind } from "./api";
import { fetchCellMetricsText, fetchHealth, fetchMetricsText, fetchStatus } from "./api";
import { Inspector } from "./components/Inspector";
import { Sparkline } from "./components/Sparkline";
import { Topology } from "./components/Topology";
import {
  appendMetricSample,
  mergeDirectorWithCells,
  parsePrometheus,
  type MetricSample,
} from "./metrics";
import { formatAge, formatBytesRate, formatClock, formatCompact, formatCount } from "./format";
import type { Selection } from "./types";

const STORAGE_KEY = "fast-relay.noc.auth.v1";

function loadStoredAuth(): AuthCredential | null {
  try {
    const raw = window.sessionStorage.getItem(STORAGE_KEY);
    if (!raw) {
      return null;
    }
    const parsed = JSON.parse(raw) as Partial<AuthCredential>;
    if ((parsed.kind === "secret" || parsed.kind === "jwt") && typeof parsed.value === "string" && parsed.value) {
      return { kind: parsed.kind, value: parsed.value };
    }
  } catch {
    // Ignore corrupt session storage.
  }
  return null;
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

  useEffect(() => {
    if (!auth) {
      return;
    }
    let cancelled = false;
    let timer: number | undefined;
    const tick = async () => {
      try {
        const [nextStatus, metricsText, nextHealth] = await Promise.all([
          fetchStatus(auth),
          fetchMetricsText(),
          fetchHealth(),
        ]);
        if (cancelled) {
          return;
        }
        const now = Date.now();
        const directorMetrics = parsePrometheus(metricsText);
        let parsed = directorMetrics;
        if (nextStatus.role !== "combined" && nextStatus.cells.length > 0) {
          const cellTexts = await Promise.all(
            nextStatus.cells.map(async (cell) => {
              try {
                return await fetchCellMetricsText(auth, cell.cell_id);
              } catch {
                return "";
              }
            }),
          );
          if (cancelled) {
            return;
          }
          const cellMetrics = cellTexts
            .filter((text) => text.length > 0)
            .map(parsePrometheus);
          parsed = mergeDirectorWithCells(directorMetrics, cellMetrics);
        }
        setStatus(nextStatus);
        setHealth(nextHealth);
        setHistory((previous) => appendMetricSample(previous, parsed, now));
        setLastSync(now);
        setFetchError(null);
      } catch (error) {
        if (!cancelled) {
          setFetchError(error instanceof Error ? error.message : String(error));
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
  }, [auth, pollSeconds, refreshNonce]);

  async function handleLogin(event: FormEvent): Promise<void> {
    event.preventDefault();
    const value = authInput.trim();
    if (!value) {
      setAuthError("Enter an admin secret or admin JWT before authenticating.");
      return;
    }
    setAuthenticating(true);
    setAuthError(null);
    const candidate: AuthCredential = { kind: authKind, value };
    try {
      await fetchStatus(candidate);
      const nextAuth: AuthCredential = candidate;
      setAuth(nextAuth);
      window.sessionStorage.setItem(STORAGE_KEY, JSON.stringify(nextAuth));
      setAuthInput("");
    } catch (error) {
      setAuthError(error instanceof Error ? error.message : String(error));
    } finally {
      setAuthenticating(false);
    }
  }

  function handleLogout(): void {
    window.sessionStorage.removeItem(STORAGE_KEY);
    setAuth(null);
    setStatus(null);
    setHealth(null);
    setHistory([]);
    setSelected(null);
    setLastSync(null);
    setFetchError(null);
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
              <div className="brand-kicker">FAST RELAY // NOC</div>
              <h1 className="login-title">TELEMETRY CONTROL ROOM</h1>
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
            <span>VARIANT A · OPS ROOM</span>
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
  const series = (selector: (item: MetricSample) => number): number[] =>
    history.map(selector);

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
            <div className="brand-kicker">FAST RELAY</div>
            <div className="brand-title">NOC TELEMETRY CONTROL ROOM</div>
          </div>
          <span className="variant-badge">VARIANT A</span>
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
            onClick={() => setRefreshNonce((value) => value + 1)}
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
            <div className="panel-header">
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

          <section className="panel metrics-panel">
            <div className="panel-header compact">
              <div>
                <div className="micro-label accent-emerald">PROMETHEUS SCRAPE · /metrics</div>
                <h2 className="panel-title">TELEMETRY TRENDS</h2>
              </div>
              <div className="panel-header-stats">
                <span className="stat-chip">WINDOW {history.length} SAMPLES</span>
                <span className="stat-chip">SCRAPE OK</span>
                <span className="sync-meta">
                  {lastSync ? `SYNC ${formatAge(lastSync)}` : "AWAITING SAMPLE"}
                </span>
              </div>
            </div>
            <div className="chart-grid">
              <Sparkline
                id="splices"
                label="ACTIVE SPLICES"
                value={formatCount(activeSplices)}
                sub="GAUGE"
                accent="#34d399"
                data={series((item) => item.splices)}
              />
              <Sparkline
                id="throughput"
                label="FORWARD THROUGHPUT"
                value={formatBytesRate(throughput)}
                sub="B/s · Δ COUNTER"
                accent="#38bdf8"
                data={series((item) => item.throughputBps)}
              />
              <Sparkline
                id="resolve"
                label="RESOLVE REQUESTS"
                value={formatCompact(sample?.resolveTotal ?? 0)}
                sub="COUNTER"
                accent="#818cf8"
                data={series((item) => item.resolveTotal)}
              />
              <Sparkline
                id="ratelimit"
                label="RATE-LIMIT BLOCKS"
                value={formatCount(sample?.rateLimitedTotal ?? 0)}
                sub="COUNTER"
                accent="#fbbf24"
                data={series((item) => item.rateLimitedTotal)}
              />
              <Sparkline
                id="drains"
                label="DRAIN OPERATIONS"
                value={formatCount(sample?.drainsTotal ?? 0)}
                sub="COUNTER"
                accent="#fb923c"
                data={series((item) => item.drainsTotal)}
              />
              <Sparkline
                id="revocations"
                label="REVOCATIONS / KICKED"
                value={formatCount(sample?.revocationsTotal ?? 0)}
                sub={`kicked ${formatCount(sample?.kickedTotal ?? 0)}`}
                accent="#fb7185"
                data={series((item) => item.revocationsTotal)}
              />
            </div>
          </section>
        </main>

        {selected && status && (
          <Inspector
            auth={auth}
            status={status}
            selection={selected}
            onClose={() => setSelected(null)}
            onActionComplete={() => setRefreshNonce((value) => value + 1)}
          />
        )}
      </div>
    </div>
  );
}
