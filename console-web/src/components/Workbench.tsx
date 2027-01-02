import { useMemo, useState } from "react";
import { Activity, ChevronDown, ChevronUp, LineChart, TerminalSquare } from "lucide-react";
import type { ApiCall } from "../api";
import type { LiveEvent } from "../events";
import { formatAge, formatBytesRate, formatCompact, formatCount, formatEventTime } from "../format";
import { matchesFilter } from "../fuzzy";
import {
  eventCodeLabel,
  eventDetailText,
  eventKindLabel,
  useI18n,
  type MessageKey,
} from "../i18n";
import { Sparkline } from "./Sparkline";
import type { MetricSample, PrometheusRow } from "../metrics";
import type { LowerTab, MetricsView } from "../types";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "./ui/tabs";
import { cn } from "../lib/utils";

interface WorkbenchProps {
  collapsed: boolean;
  onToggleCollapsed: () => void;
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

const METRIC_VIEWS: Array<[MetricsView, MessageKey]> = [
  ["trends", "workbench.trends"],
  ["parsed", "workbench.parsedMetrics"],
  ["raw", "workbench.rawMetrics"],
];

export function Workbench({
  collapsed,
  onToggleCollapsed,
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
  const { locale, t } = useI18n();
  const [eventFilter, setEventFilter] = useState("");
  const [metricsView, setMetricsView] = useState<MetricsView>("trends");
  const [selectedCallId, setSelectedCallId] = useState<number | null>(null);
  const [copied, setCopied] = useState(false);

  const filteredEvents = useMemo(
    () =>
      events.filter((event) => {
        const haystack = [
          eventCodeLabel(event.code, "en"),
          eventCodeLabel(event.code, "zh-CN"),
          eventDetailText(event, "en"),
          eventDetailText(event, "zh-CN"),
          event.target,
          event.kind,
          eventKindLabel(event.kind, "en"),
          eventKindLabel(event.kind, "zh-CN"),
        ].join(" ");
        return matchesFilter(haystack, eventFilter);
      }),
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
    <Tabs
      value={tab}
      onValueChange={(value) => onTabChange(value as LowerTab)}
      className={cn("panel workbench-panel", collapsed && "is-collapsed")}
    >
      <div className="workbench-tabs">
        <TabsList className="tab-buttons">
          <TabsTrigger
            value="events"
            className={cn("wb-tab", tab === "events" && "active")}
          >
            <Activity className="h-3 w-3" />
            <i className={`status-dot ${pollSeconds === 0 ? "paused" : "healthy"}`} />{" "}
            {t("workbench.tabEvents")}
            <span className="tab-count">{events.length}</span>
          </TabsTrigger>
          <TabsTrigger
            value="metrics"
            className={cn("wb-tab", tab === "metrics" && "active")}
          >
            <LineChart className="h-3 w-3" />
            {t("workbench.tabMetrics")}
            <span className="tab-count">{history.length}</span>
          </TabsTrigger>
          <TabsTrigger value="api" className={cn("wb-tab", tab === "api" && "active")}>
            <TerminalSquare className="h-3 w-3" />
            {t("workbench.tabApi")}
            <span className="tab-count">{apiCalls.length}</span>
          </TabsTrigger>
        </TabsList>
        <div className="workbench-tools">
          {tab === "events" && (
            <>
              <label className="dense-filter-wrap">
                <span>/</span>
                <input
                  id="event-filter"
                  className="table-filter"
                  value={eventFilter}
                  placeholder={t("workbench.filterEvents")}
                  aria-label={t("workbench.filterEventsAria")}
                  onChange={(event) => setEventFilter(event.target.value)}
                />
              </label>
              <button className="mini-btn" onClick={onClearEvents}>
                {t("workbench.clearFeed")}
              </button>
            </>
          )}
          {tab === "metrics" && (
            <>
              <div className="subview-group" role="group" aria-label={t("workbench.metricsViewAria")}>
                {METRIC_VIEWS.map(([value, labelKey]) => (
                  <button
                    key={value}
                    className={`subview-btn ${metricsView === value ? "active" : ""}`}
                    onClick={() => setMetricsView(value)}
                  >
                    {t(labelKey)}
                  </button>
                ))}
              </div>
              <span className="stat-chip">
                {t("workbench.window", { count: history.length })}
              </span>
              <span className="stat-chip">
                {pollSeconds === 0
                  ? t("workbench.paused")
                  : t("workbench.live", { seconds: pollSeconds })}
              </span>
              <span className="sync-meta">
                {lastSync
                  ? t("workbench.sync", { age: formatAge(lastSync, locale) })
                  : t("workbench.awaitingSample")}
              </span>
            </>
          )}
          {tab === "api" && (
            <>
              <span className="stat-chip">
                {t("workbench.recorded", { count: apiCalls.length })}
              </span>
              <button className="mini-btn" onClick={onClearApiCalls}>
                {t("workbench.clearLog")}
              </button>
            </>
          )}
        </div>
        <button
          type="button"
          className="collapse-button"
          aria-expanded={!collapsed}
          aria-label={t(collapsed ? "panel.expandAria" : "panel.collapseAria", {
            name: t("workbench.tabEvents"),
          })}
          title={t(collapsed ? "panel.expand" : "panel.collapse")}
          onClick={onToggleCollapsed}
        >
          {collapsed ? (
            <ChevronDown className="h-3.5 w-3.5" />
          ) : (
            <ChevronUp className="h-3.5 w-3.5" />
          )}
        </button>
      </div>

      {!collapsed && (
        <>
      <TabsContent value="events" className="workbench-body">
        <div className="event-feed" aria-label={t("workbench.eventFeedAria")}>
          {filteredEvents.length === 0 && (
            <div className="dense-empty">
              {events.length === 0
                ? t("workbench.feedCleared")
                : t("workbench.noEventsMatch")}
            </div>
          )}
          {filteredEvents.map((event) => (
            <div key={event.id} className={`event-row level-${event.level}`}>
              <span className="event-time">{formatEventTime(event.at)}</span>
              <span className={`event-code kind-${event.kind}`}>
                {eventCodeLabel(event.code, locale)}
              </span>
              <span className="event-target" title={event.target}>
                {event.target}
              </span>
              <span className="event-detail">{eventDetailText(event, locale)}</span>
            </div>
          ))}
        </div>
      </TabsContent>

      <TabsContent value="metrics" className="workbench-body">
        {metricsView === "trends" && (
          <div className="chart-grid workbench-chart-grid">
            <Sparkline
              id="splices"
              label={t("workbench.chartActiveSplices")}
              value={formatCount(activeSplices)}
              sub={t("workbench.chartGauge")}
              accent="#34d399"
              data={series((item) => item.splices)}
            />
            <Sparkline
              id="throughput"
              label={t("workbench.chartThroughput")}
              value={formatBytesRate(throughput)}
              sub={t("workbench.chartThroughputSub")}
              accent="#38bdf8"
              data={series((item) => item.throughputBps)}
            />
            <Sparkline
              id="resolve"
              label={t("workbench.chartResolve")}
              value={formatCompact(sample?.resolveTotal ?? 0)}
              sub={t("workbench.chartCounter")}
              accent="#818cf8"
              data={series((item) => item.resolveTotal)}
            />
            <Sparkline
              id="ratelimit"
              label={t("workbench.chartRateLimit")}
              value={formatCount(sample?.rateLimitedTotal ?? 0)}
              sub={t("workbench.chartCounter")}
              accent="#fbbf24"
              data={series((item) => item.rateLimitedTotal)}
            />
            <Sparkline
              id="drains"
              label={t("workbench.chartDrains")}
              value={formatCount(sample?.drainsTotal ?? 0)}
              sub={t("workbench.chartCounter")}
              accent="#fb923c"
              data={series((item) => item.drainsTotal)}
            />
            <Sparkline
              id="revocations"
              label={t("workbench.chartRevocations")}
              value={formatCount(sample?.revocationsTotal ?? 0)}
              sub={t("workbench.chartKicked", {
                count: formatCount(sample?.kickedTotal ?? 0),
              })}
              accent="#fb7185"
              data={series((item) => item.revocationsTotal)}
            />
          </div>
        )}

        {metricsView === "parsed" && (
          <div className="metrics-table-wrap">
            <table className="metrics-table">
              <thead>
                <tr>
                  <th>{t("workbench.colMetric")}</th>
                  <th>{t("workbench.colLabels")}</th>
                  <th>{t("workbench.colValue")}</th>
                  <th>{t("workbench.colSource")}</th>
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
              <div className="dense-empty">{t("workbench.metricsEmpty")}</div>
            )}
          </div>
        )}

        {metricsView === "raw" && (
          <pre className="raw-metrics" id="raw-metrics">
            {rawMetrics || t("workbench.rawEmpty")}
          </pre>
        )}
      </TabsContent>

      <TabsContent value="api" className="workbench-body">
        <div className="api-playground">
          <div className="api-list">
            {apiCalls.length === 0 && (
              <div className="dense-empty">{t("workbench.noApiCalls")}</div>
            )}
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
                    {copied ? t("workbench.copied") : t("workbench.copyJson")}
                  </button>
                </div>
                <div className="api-payloads">
                  <div className="api-payload">
                    <div className="detail-label">{t("workbench.requestBody")}</div>
                    <pre>
                      {selectedCall.request_body === null
                        ? "—"
                        : JSON.stringify(selectedCall.request_body, null, 2)}
                    </pre>
                  </div>
                  <div className="api-payload">
                    <div className="detail-label">
                      {t("workbench.responseLabel", {
                        kind:
                          selectedCall.response_body === null
                            ? t("workbench.responseTextKind")
                            : t("workbench.responseJsonKind"),
                      })}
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
              <div className="dense-empty">{t("workbench.selectRequest")}</div>
            )}
          </div>
        </div>
      </TabsContent>
        </>
      )}
    </Tabs>
  );
}
