import type { DrainRequest } from "./generated";
import type { MessageKey } from "./i18n";

export const DEFAULT_DRAIN_GRACE_MS = 5000;

/**
 * Confirmation copy fragments shared by the form and the contract tests.
 * The templates keep the exact wording that corresponds to each wire body:
 * - empty draft -> `{}` -> the Director's `drain_default_grace_ms`
 * - `0` -> `{"grace_ms":0}` -> immediate disconnect of existing Splices
 * - positive integer -> `{"grace_ms":N}` -> N milliseconds of grace
 */
export const DRAIN_CONFIRM_COPY = {
  en: {
    immediate: " (disconnect existing Splices immediately)?",
    serverDefault: " (use the Director default grace period)?",
    grace: " ({seconds}s grace, then disconnect existing Splices)?",
  },
  "zh-CN": {
    immediate: "（立即断开存量 Splice）？",
    serverDefault: "（使用服务端默认宽限期）？",
    grace: "（{seconds} 秒宽限后断开存量 Splice）？",
  },
} as const;

export type DrainCopyLocale = keyof typeof DRAIN_CONFIRM_COPY;
export type DrainGraceKind = "server-default" | "immediate" | "grace";

export interface DrainGraceParseOk {
  ok: true;
  kind: DrainGraceKind;
  graceMs: number | undefined;
  seconds: string | undefined;
  requestBody: DrainRequest;
}

export interface DrainGraceParseError {
  ok: false;
  messageKey: "inspector.graceError";
}

export type DrainGraceParseResult = DrainGraceParseOk | DrainGraceParseError;

export function formatGraceSeconds(graceMs: number): string {
  return (graceMs / 1000).toFixed(3).replace(/\.?0+$/, "");
}

export function parseDrainGraceDraft(draft: string): DrainGraceParseResult {
  const trimmed = draft.trim();
  if (trimmed.length === 0) {
    return {
      ok: true,
      kind: "server-default",
      graceMs: undefined,
      seconds: undefined,
      requestBody: {},
    };
  }
  if (!/^\d+$/.test(trimmed)) {
    return { ok: false, messageKey: "inspector.graceError" };
  }
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed)) {
    return { ok: false, messageKey: "inspector.graceError" };
  }
  if (parsed === 0) {
    return {
      ok: true,
      kind: "immediate",
      graceMs: 0,
      seconds: "0",
      requestBody: { grace_ms: 0 },
    };
  }
  return {
    ok: true,
    kind: "grace",
    graceMs: parsed,
    seconds: formatGraceSeconds(parsed),
    requestBody: { grace_ms: parsed },
  };
}

export function drainConfirmKey(kind: DrainGraceKind): MessageKey {
  switch (kind) {
    case "immediate":
      return "inspector.drainConfirmImmediate";
    case "server-default":
      return "inspector.drainConfirmServerDefault";
    case "grace":
      return "inspector.drainConfirmGrace";
  }
}

export function drainConfirmCopy(
  kind: DrainGraceKind,
  seconds?: string,
  locale: DrainCopyLocale = "zh-CN",
): string {
  const copy = DRAIN_CONFIRM_COPY[locale];
  switch (kind) {
    case "immediate":
      return copy.immediate;
    case "server-default":
      return copy.serverDefault;
    case "grace":
      return copy.grace.replace("{seconds}", seconds ?? "");
  }
}
