import type { DrainRequest } from "./generated";
import type { MessageKey } from "./i18n";

export const DEFAULT_DRAIN_DEADLINE_MS = 5000;

/**
 * Confirmation copy fragments shared by the form and the contract tests.
 * The templates keep the exact wording that corresponds to each wire body:
 * - empty draft -> `{}` -> Director default grace period
 * - `0` -> `{"deadline_ms":0}` -> immediate disconnect of existing Splices
 * - positive integer -> `{"deadline_ms":N}` -> N seconds of grace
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
export type DrainDeadlineKind = "server-default" | "immediate" | "grace";

export interface DrainDeadlineParseOk {
  ok: true;
  kind: DrainDeadlineKind;
  deadlineMs: number | undefined;
  seconds: string | undefined;
  requestBody: DrainRequest;
}

export interface DrainDeadlineParseError {
  ok: false;
  messageKey: "inspector.deadlineError";
}

export type DrainDeadlineParseResult = DrainDeadlineParseOk | DrainDeadlineParseError;

export function formatGraceSeconds(deadlineMs: number): string {
  return (deadlineMs / 1000).toFixed(3).replace(/\.?0+$/, "");
}

export function parseDrainDeadlineDraft(draft: string): DrainDeadlineParseResult {
  const trimmed = draft.trim();
  if (trimmed.length === 0) {
    return {
      ok: true,
      kind: "server-default",
      deadlineMs: undefined,
      seconds: undefined,
      requestBody: {},
    };
  }
  if (!/^\d+$/.test(trimmed)) {
    return { ok: false, messageKey: "inspector.deadlineError" };
  }
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed)) {
    return { ok: false, messageKey: "inspector.deadlineError" };
  }
  if (parsed === 0) {
    return {
      ok: true,
      kind: "immediate",
      deadlineMs: 0,
      seconds: "0",
      requestBody: { deadline_ms: 0 },
    };
  }
  return {
    ok: true,
    kind: "grace",
    deadlineMs: parsed,
    seconds: formatGraceSeconds(parsed),
    requestBody: { deadline_ms: parsed },
  };
}

export function drainConfirmKey(kind: DrainDeadlineKind): MessageKey {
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
  kind: DrainDeadlineKind,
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
