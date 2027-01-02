import type { Locale } from "./i18n";

export function formatCount(value: number): string {
  return new Intl.NumberFormat("en-US", { maximumFractionDigits: 0 }).format(value);
}

export function formatCompact(value: number): string {
  if (!Number.isFinite(value)) {
    return "0";
  }
  if (Math.abs(value) >= 1_000_000_000) {
    return `${(value / 1_000_000_000).toFixed(2)}G`;
  }
  if (Math.abs(value) >= 1_000_000) {
    return `${(value / 1_000_000).toFixed(2)}M`;
  }
  if (Math.abs(value) >= 10_000) {
    return `${(value / 1_000).toFixed(1)}K`;
  }
  return formatCount(value);
}

export function formatBytesRate(value: number): string {
  if (!Number.isFinite(value) || value <= 0) {
    return "0 B/s";
  }
  const units = ["B/s", "KB/s", "MB/s", "GB/s"];
  let scaled = value;
  let index = 0;
  while (scaled >= 1024 && index < units.length - 1) {
    scaled /= 1024;
    index += 1;
  }
  const unit = units[index] ?? "B/s";
  const digits = scaled >= 100 ? 0 : scaled >= 10 ? 1 : 2;
  return `${scaled.toFixed(digits)} ${unit}`;
}

export function formatAge(ms: number, locale: Locale = "en"): string {
  const delta = Math.max(0, Date.now() - ms);
  if (locale === "zh-CN") {
    if (delta < 1000) {
      return `${delta} 毫秒前`;
    }
    if (delta < 60_000) {
      return `${(delta / 1000).toFixed(1)} 秒前`;
    }
    return `${Math.floor(delta / 60_000)} 分钟前`;
  }
  if (delta < 1000) {
    return `${delta}ms ago`;
  }
  if (delta < 60_000) {
    return `${(delta / 1000).toFixed(1)}s ago`;
  }
  return `${Math.floor(delta / 60_000)}m ago`;
}

export function formatClock(unixMs: number): string {
  return new Date(unixMs).toLocaleTimeString("en-GB", {
    hour12: false,
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function formatTtl(
  expiresAtUnixMs: number,
  nowUnixMs: number,
  locale: Locale = "en",
): string {
  const remaining = Math.max(0, expiresAtUnixMs - nowUnixMs);
  const totalSeconds = Math.floor(remaining / 1000);
  if (locale === "zh-CN") {
    if (totalSeconds < 1) {
      return "0 秒";
    }
    if (totalSeconds < 60) {
      return `${totalSeconds} 秒`;
    }
    const minutes = Math.floor(totalSeconds / 60);
    const seconds = totalSeconds % 60;
    return `${minutes} 分 ${String(seconds).padStart(2, "0")} 秒`;
  }
  if (remaining < 1000) {
    return "0s";
  }
  if (totalSeconds < 60) {
    return `${totalSeconds}s`;
  }
  const minutes = Math.floor(totalSeconds / 60);
  const seconds = totalSeconds % 60;
  return `${minutes}m ${String(seconds).padStart(2, "0")}s`;
}

export function formatEventTime(unixMs: number): string {
  const date = new Date(unixMs);
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  const seconds = String(date.getSeconds()).padStart(2, "0");
  const millis = String(date.getMilliseconds()).padStart(3, "0");
  return `${hours}:${minutes}:${seconds}.${millis}`;
}

export function shortId(id: string, length = 10): string {
  if (id.length <= length) {
    return id;
  }
  return `${id.slice(0, length)}…`;
}

export function tailId(id: string, length = 8): string {
  if (id.length <= length) {
    return id;
  }
  return `…${id.slice(id.length - length)}`;
}
