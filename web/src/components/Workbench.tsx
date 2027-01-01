import { useMemo, useState } from "react";
import type { ApiCall } from "../api";
import type { LiveEvent } from "../events";
import { formatAge, formatBytesRate, formatCompact, formatCount, formatEventTime } from "../format";
import { matchesFilter } from "../fuzzy";
import { Sparkline } from "./Sparkline";
import type { MetricSample, PrometheusRow } from "../metrics";
import type { LowerTab, MetricsView } from "../types";

interface WorkbenchProps {
  tab: LowerTab;
  onTabChange: (tab: LowerTab) => void;
  events: LiveEvent[];
  onClearEvents: () => void;
  history: MetricSample[];
  sample: MetricSample | undefined;
  metricRows: PrometheusRow[];
  rawMetrics: string;
  lastSync: number | null;
  pollSeconds: number;
  apiCalls: ApiCall[];
  onClearApiCalls: () => void;
}

export function Workbench({
  tab,
  onTabChange,
  events,
  onClearEvents,
  history,
  sample,
  metricRows,
  rawMetrics,
  lastSync,
  pollSeconds,
  apiCalls,
  onClearApiCalls,
}: WorkbenchProps) {
  const [eventFilter, setEventFilter] = useState("");
  const [metricsView, setMetricsView] = useState<MetricsView>("trends");
  const [selectedCallId, setSelectedCallId] = useState<number | null>(null);
  const [copied, setCopied] = useState(false);

  const filteredEvents = useMemo(
    () =>
      events.filter((event) =>
        matchesFilter(`${event.code} ${event.target} ${event.detail} ${event.kind}`, eventFilter),
      ),
    [events, eventFilter],
  );

  const selectedCall =
    apiCalls.find((call) => call.id === selectedCallId) ?? apiCalls[0] ?? undefined;

  const activeSplices = sample?.splices ?? 0;
  const throughput = sample?.throughputBps ?? 0;
  const series = (selector: (item: MetricSample) => number): number[] =>
    history.map(selector);

  const copySelectedCall = (): void => {
    if (!selectedCall) {
      return;
    }
    const payload = {
      method: selectedCall.method,
      path: selectedCall.path,
      status: selectedCall.status,
      request_body: selectedCall.request_body,
      response_body: selectedCall.response_body ?? selectedCall.response_text,
    };
    if (navigator.clipboard?.writeText) {
      void navigator.clipboard
        .writeText(JSON.stringify(payload, null, 2))
        .then(() => {
          setCopied(true);
          window.setTimeout(() => setCopied(false), 1400);
        })
        .catch(() => undefined);
    }
  };

  return (
    <section className="panel workbench-panel" aria-label="Live detail workbench">
      <div className="workbench-tabs" role="tablist">
        <div className="tab-buttons">
          <button
            role="tab"
            aria-selected={tab === "events"}
            className={`wb-tab ${tab === "events" ? "active" : ""}`}
            onClick={() => onTabChange("events")}
          >
            <i className={`status-dot ${pollSeconds === 0 ? "paused" : "healthy"}`} /> LIVE EVENT FEED
            <span className="tab-count">{events.length}</span>
          </button>
          <button
            role="tab"
            aria-selected={tab === "metrics"}
            className={`wb-tab ${tab === "metrics" ? "active" : ""}`}
            onClick={() => onTabChange("metrics")}
          >
            PROMETHEUS TRENDS
            <span className="tab-count">{history.length}</span>
          </button>
          <button
            role="tab"
            aria-selected={tab === "api"}
            className={`wb-tab ${tab === "api" ? "active" : ""}`}
            onClick={() => onTabChange("api")}
          >
            ADMIN API PLAYGROUND
            <span className="tab-count">{apiCalls.length}</span>
          </button>
        </div>
        <div className="workbench-tools">
          {tab === "events" && (
            <>
              <label className="dense-filter-wrap">
                <span>/</span>
                <input
                  id="event-filter"
                  className="table-filter"
                  value={eventFilter}
                  placeholder="filter events"
                  aria-label="Filter events"
                  onChange={(event) => setEventFilter(event.target.value)}
                />
              </label>
              <button className="mini-btn" onClick={onClearEvents}>
                CLEAR FEED
              </button>
            </>
          )}
          {tab === "metrics" && (
            <>
              <div className="subview-group" role="group" aria-label="Metrics view">
                {(
                  [
                    ["trends", "TRENDS"],
                    ["parsed", "PARSED METRICS"],
                    ["raw", "RAW /METRICS"],
                  ] as Array<[MetricsView, string]>
                ).map(([value, label]) => (
                  <button
                    key={value}
                    className={`subview-btn ${metricsView === value ? "active" : ""}`}
                    onClick={() => setMetricsView(value)}
                  >
                    {label}
                  </button>
                ))}
              </div>
              <span className="stat-chip">WINDOW {history.length}</span>
              <span className="stat-chip">
                {pollSeconds === 0 ? "PAUSED" : `LIVE ${pollSeconds}S`}
              </span>
              <span className="sync-meta">
                {lastSync ? `SYNC ${formatAge(lastSync)}` : "AWAITING SAMPLE"}
              </span>
            </>
          )}
          {tab === "api" && (
            <>
              <span className="stat-chip">RECORDED {apiCalls.length}</span>
              <button className="mini-btn" onClick={onClearApiCalls}>
                CLEAR LOG
              </button>
            </>
          )}
        </div>
      </div>

      <div className="workbench-body">
        {tab === "events" && (
          <div className="event-feed" aria-label="Live event feed">
            {filteredEvents.length === 0 && (
              <div className="dense-empty">
                {events.length === 0 ? "FEED CLEARED — WAITING FOR CHANGES" : "NO EVENTS MATCH FILTER"}
              </div>
            )}
            {filteredEvents.map((event) => (
              <div key={event.id} className={`event-row level-${event.level}`}>
                <span className="event-time">{formatEventTime(event.at)}</span>
                <span className={`event-code kind-${event.kind}`}>{event.code}</span>
                <span className="event-target" title={event.target}>
                  {event.target}
                </span>
                <span className="event-detail">{event.detail}</span>
              </div>
            ))}
          </div>
        )}

        {tab === "metrics" && metricsView === "trends" && (
          <div className="chart-grid workbench-chart-grid">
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
        )}

        {tab === "metrics" && metricsView === "parsed" && (
          <div className="metrics-table-wrap">
            <table className="metrics-table">
              <thead>
                <tr>
                  <th>METRIC</th>
                  <th>LABELS</th>
                  <th>VALUE</th>
                  <th>SOURCE</th>
                </tr>
              </thead>
              <tbody>
                {metricRows.map((row, index) => (
                  <tr key={`${row.source}-${row.name}-${row.labels}-${index}`}>
                    <td className="metric-name">{row.name}</td>
                    <td className="metric-labels">{row.labels}</td>
                    <td className="metric-value">{row.value}</td>
                    <td className="metric-source">{row.source}</td>
                  </tr>
                ))}
              </tbody>
            </table>
            {metricRows.length === 0 && (
              <div className="dense-empty">WAITING FOR /metrics AND CELL SCRAPES</div>
            )}
          </div>
        )}

        {tab === "metrics" && metricsView === "raw" && (
          <pre className="raw-metrics" id="raw-metrics">
            {rawMetrics || "Awaiting /metrics scrape…"}
          </pre>
        )}

        {tab === "api" && (
          <div className="api-playground">
            <div className="api-list">
              {apiCalls.length === 0 && <div className="dense-empty">NO API CALLS RECORDED</div>}
              {apiCalls.map((call) => (
                <button
                  key={call.id}
                  className={`api-call ${selectedCall?.id === call.id ? "selected" : ""}`}
                  onClick={() => setSelectedCallId(call.id)}
                >
                  <span className={`api-method ${call.method.toLowerCase()}`}>{call.method}</span>
                  <span className="api-path" title={call.path}>
                    {call.path}
                  </span>
                  <span className={`api-status ${call.ok ? "ok" : "err"}`}>{call.status}</span>
                  <span className="api-duration">{call.duration_ms.toFixed(1)}ms</span>
                  <span className="api-time">{formatEventTime(call.at)}</span>
                </button>
              ))}
            </div>
            <div className="api-detail">
              {selectedCall ? (
                <>
                  <div className="api-detail-head">
                    <div className="api-detail-line">
                      <span className={`api-method ${selectedCall.method.toLowerCase()}`}>
                        {selectedCall.method}
                      </span>
                      <span className="api-detail-path">{selectedCall.path}</span>
                      <span className={`api-status ${selectedCall.ok ? "ok" : "err"}`}>
                        {selectedCall.status}
                      </span>
                      <span className="api-duration">
                        {selectedCall.duration_ms.toFixed(1)}ms
                      </span>
                    </div>
                    <button className="mini-btn" onClick={copySelectedCall}>
                      {copied ? "COPIED" : "COPY JSON"}
                    </button>
                  </div>
                  <div className="api-payloads">
                    <div className="api-payload">
                      <div className="detail-label">REQUEST BODY</div>
                      <pre>
                        {selectedCall.request_body === null
                          ? "—"
                          : JSON.stringify(selectedCall.request_body, null, 2)}
                      </pre>
                    </div>
                    <div className="api-payload">
                      <div className="detail-label">
                        RESPONSE {selectedCall.response_body === null ? "TEXT" : "JSON"}
                      </div>
                      <pre>
                        {selectedCall.response_body !== null
                          ? JSON.stringify(selectedCall.response_body, null, 2)
                          : selectedCall.response_text ?? "—"}
                      </pre>
                    </div>
                  </div>
                </>
              ) : (
                <div className="dense-empty">SELECT A RECORDED REQUEST</div>
              )}
            </div>
          </div>
        )}
      </div>
    </section>
  );
}
