import assert from "node:assert/strict";
import test from "node:test";
import {
  DRAIN_CONFIRM_COPY,
  DEFAULT_DRAIN_DEADLINE_MS,
  drainConfirmCopy,
  drainConfirmKey,
  formatGraceSeconds,
  parseDrainDeadlineDraft,
} from "../src/drainForm.ts";

test("default drain prefill is 5000ms grace and maps to a 5 second confirmation", () => {
  assert.equal(DEFAULT_DRAIN_DEADLINE_MS, 5000);
  const parsed = parseDrainDeadlineDraft(String(DEFAULT_DRAIN_DEADLINE_MS));
  assert.equal(parsed.ok, true);
  assert.equal(parsed.kind, "grace");
  assert.equal(parsed.deadlineMs, 5000);
  assert.equal(parsed.seconds, "5");
  assert.equal(JSON.stringify(parsed.requestBody), '{"deadline_ms":5000}');
  assert.equal(
    drainConfirmCopy(parsed.kind, parsed.seconds),
    "（5 秒宽限后断开存量 Splice）？",
  );
  assert.equal(drainConfirmKey(parsed.kind), "inspector.drainConfirmGrace");
});

test("empty deadline sends {} and clearly confirms server default grace, never immediate", () => {
  for (const draft of ["", "   "]) {
    const parsed = parseDrainDeadlineDraft(draft);
    assert.equal(parsed.ok, true);
    assert.equal(parsed.kind, "server-default");
    assert.equal(parsed.deadlineMs, undefined);
    assert.equal(JSON.stringify(parsed.requestBody), "{}");
    const copy = drainConfirmCopy(parsed.kind);
    assert.equal(copy, "（使用服务端默认宽限期）？");
    assert.match(copy, /服务端默认宽限期/);
    assert.doesNotMatch(copy, /立即/);
    assert.equal(drainConfirmKey(parsed.kind), "inspector.drainConfirmServerDefault");
  }
});

test("zero deadline sends deadline_ms=0 and confirms immediate disconnect of existing Splices", () => {
  const parsed = parseDrainDeadlineDraft(" 0 ");
  assert.equal(parsed.ok, true);
  assert.equal(parsed.kind, "immediate");
  assert.equal(parsed.deadlineMs, 0);
  assert.equal(JSON.stringify(parsed.requestBody), '{"deadline_ms":0}');
  const copy = drainConfirmCopy(parsed.kind);
  assert.equal(copy, "（立即断开存量 Splice）？");
  assert.match(copy, /立即断开存量 Splice/);
  assert.equal(drainConfirmKey(parsed.kind), "inspector.drainConfirmImmediate");
});

test("positive deadline sends deadline_ms=N and confirms N seconds grace", () => {
  const cases: Array<[string, number, string]> = [
    ["1000", 1000, "1"],
    ["1500", 1500, "1.5"],
    ["500", 500, "0.5"],
    ["5000", 5000, "5"],
    ["12345", 12345, "12.345"],
  ];
  for (const [draft, deadlineMs, seconds] of cases) {
    assert.equal(formatGraceSeconds(deadlineMs), seconds);
    const parsed = parseDrainDeadlineDraft(draft);
    assert.equal(parsed.ok, true);
    assert.equal(parsed.kind, "grace");
    assert.equal(parsed.deadlineMs, deadlineMs);
    assert.equal(parsed.seconds, seconds);
    assert.equal(
      JSON.stringify(parsed.requestBody),
      JSON.stringify({ deadline_ms: deadlineMs }),
    );
    assert.equal(
      drainConfirmCopy(parsed.kind, parsed.seconds),
      `（${seconds} 秒宽限后断开存量 Splice）？`,
    );
    assert.equal(drainConfirmKey(parsed.kind), "inspector.drainConfirmGrace");
  }
});

test("invalid drafts are rejected without producing a request body", () => {
  for (const draft of ["-1", "1.5", "1e3", "abc", "+1", "0x10"]) {
    const parsed = parseDrainDeadlineDraft(draft);
    assert.equal(parsed.ok, false);
    assert.equal(parsed.messageKey, "inspector.deadlineError");
  }
});

test("English confirmation copy matches the same three wire variants", () => {
  assert.equal(
    drainConfirmCopy("server-default", undefined, "en"),
    " (use the Director default grace period)?",
  );
  assert.equal(
    drainConfirmCopy("immediate", undefined, "en"),
    " (disconnect existing Splices immediately)?",
  );
  assert.equal(
    drainConfirmCopy("grace", "5", "en"),
    " (5s grace, then disconnect existing Splices)?",
  );
  assert.equal(DRAIN_CONFIRM_COPY.en.grace, " ({seconds}s grace, then disconnect existing Splices)?");
  for (const locale of ["en", "zh-CN"] as const) {
    for (const value of Object.values(DRAIN_CONFIRM_COPY[locale])) {
      assert.doesNotMatch(value, /存量连接/);
    }
  }
});
