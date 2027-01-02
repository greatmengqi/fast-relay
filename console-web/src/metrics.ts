export interface RawMetrics {
  splices: number;
  controls: number;
  bytesTotal: number;
  resolveTotal: number;
  rateLimitedTotal: number;
  drainsTotal: number;
  revocationsTotal: number;
  kickedTotal: number;
  splicesCreatedTotal: number;
  hostTimeoutsTotal: number;
  heartbeatsTotal: number;
}

export interface PrometheusRow {
  name: string;
  labels: string;
  value: string;
  source: string;
}

export interface MetricSample extends RawMetrics {
  ts: number;
  throughputBps: number;
}

export const MAX_HISTORY = 36;

function emptyMetrics(): RawMetrics {
  return {
    splices: 0,
    controls: 0,
    bytesTotal: 0,
    resolveTotal: 0,
    rateLimitedTotal: 0,
    drainsTotal: 0,
    revocationsTotal: 0,
    kickedTotal: 0,
    splicesCreatedTotal: 0,
    hostTimeoutsTotal: 0,
    heartbeatsTotal: 0,
  };
}

function metricBaseName(token: string): string {
  const brace = token.indexOf("{");
  return brace === -1 ? token : token.slice(0, brace);
}

const COUNTER_KEYS: Record<string, keyof RawMetrics> = {
  fast_relay_splice_bytes_relayed_total: "bytesTotal",
  fast_relay_resolve_total: "resolveTotal",
  fast_relay_rate_limited_total: "rateLimitedTotal",
  fast_relay_drains_total: "drainsTotal",
  fast_relay_revocations_total: "revocationsTotal",
  fast_relay_kicked_splices_total: "kickedTotal",
  fast_relay_splices_created_total: "splicesCreatedTotal",
  fast_relay_host_timeouts_total: "hostTimeoutsTotal",
  fast_relay_heartbeats_total: "heartbeatsTotal",
};

export function parsePrometheus(text: string): RawMetrics {
  const metrics = emptyMetrics();
  for (const rawLine of text.split("\n")) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const space = line.indexOf(" ");
    if (space <= 0) {
      continue;
    }
    const token = line.slice(0, space);
    const rest = line.slice(space + 1).trim().split(/\s+/);
    const rawValue = rest[0];
    if (rawValue === undefined) {
      continue;
    }
    const value = Number(rawValue);
    if (!Number.isFinite(value)) {
      continue;
    }
    const name = metricBaseName(token);
    if (name === "fast_relay_splices") {
      metrics.splices = value;
      continue;
    }
    if (name === "fast_relay_controls") {
      metrics.controls = value;
      continue;
    }
    const key = COUNTER_KEYS[name];
    if (key !== undefined && key !== "splices") {
      const numericKey = key as Exclude<keyof RawMetrics, "splices" | "controls">;
      metrics[numericKey] += value;
    }
  }
  return metrics;
}

export function mergeDirectorWithCells(
  director: RawMetrics,
  cells: RawMetrics[],
): RawMetrics {
  if (cells.length === 0) {
    return director;
  }
  return {
    ...director,
    splices: cells.reduce((sum, cell) => sum + cell.splices, 0),
    controls: cells.reduce((sum, cell) => sum + cell.controls, 0),
    bytesTotal: cells.reduce((sum, cell) => sum + cell.bytesTotal, 0),
    splicesCreatedTotal: cells.reduce((sum, cell) => sum + cell.splicesCreatedTotal, 0),
    hostTimeoutsTotal: cells.reduce((sum, cell) => sum + cell.hostTimeoutsTotal, 0),
  };
}

export function appendMetricSample(
  history: MetricSample[],
  parsed: RawMetrics,
  ts: number,
): MetricSample[] {
  const previous = history.length > 0 ? history[history.length - 1] : undefined;
  let throughputBps = 0;
  if (previous) {
    const dtSeconds = Math.max((ts - previous.ts) / 1000, 0.001);
    throughputBps = Math.max(0, (parsed.bytesTotal - previous.bytesTotal) / dtSeconds);
  }
  const sample: MetricSample = { ...parsed, ts, throughputBps };
  const next = [...history, sample];
  return next.length > MAX_HISTORY ? next.slice(next.length - MAX_HISTORY) : next;
}


export function parsePrometheusRows(text: string, source: string): PrometheusRow[] {
  const rows: PrometheusRow[] = [];
  for (const rawLine of text.split("\n")) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) {
      continue;
    }
    const space = line.indexOf(" ");
    if (space <= 0) {
      continue;
    }
    const token = line.slice(0, space);
    const rest = line.slice(space + 1).trim().split(/\s+/);
    const value = rest[0];
    if (value === undefined || !Number.isFinite(Number(value))) {
      continue;
    }
    const brace = token.indexOf("{");
    const name = brace === -1 ? token : token.slice(0, brace);
    const labels = brace === -1 ? "—" : token.slice(brace + 1, token.lastIndexOf("}"));
    rows.push({ name, labels: labels || "—", value, source });
  }
  return rows;
}

export function buildRawScrape(
  directorRaw: string,
  cells: Array<{ cellId: string; text: string }>,
): string {
  const sections = [`# === Director /metrics ===\n${directorRaw.trimEnd()}`];
  for (const cell of cells) {
    sections.push(`# === Cell ${cell.cellId} /metrics (proxied) ===\n${cell.text.trimEnd()}`);
  }
  return sections.join("\n\n");
}
