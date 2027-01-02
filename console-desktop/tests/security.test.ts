import assert from "node:assert/strict";
import test from "node:test";
import {
  allowedNavigationFor,
  isAllowedNavigationTarget,
  resolveConsoleDevUrl,
} from "../src/security.ts";

test("resolveConsoleDevUrl accepts loopback HTTP and HTTPS dev URLs", () => {
  assert.equal(resolveConsoleDevUrl(undefined), null);
  assert.equal(resolveConsoleDevUrl("   "), null);
  assert.equal(
    resolveConsoleDevUrl(" http://127.0.0.1:5173/ui/index.html "),
    "http://127.0.0.1:5173/ui/index.html",
  );
  assert.equal(
    resolveConsoleDevUrl("http://localhost:5173"),
    "http://localhost:5173/",
  );
  assert.equal(
    resolveConsoleDevUrl("https://console.example.test/app"),
    "https://console.example.test/app",
  );
});

test("resolveConsoleDevUrl rejects illegal schemes and non-loopback HTTP", () => {
  for (const bad of [
    "http://example.com:5173",
    "http://localhost.evil.test:5173",
    "http://127.0.0.1.evil.test:5173",
    "file:///etc/passwd",
    "javascript:alert(1)",
    "data:text/html,<script>alert(1)</script>",
    "ws://127.0.0.1:5173",
    "not a url",
  ]) {
    assert.throws(() => resolveConsoleDevUrl(bad), /FAST_RELAY_CONSOLE_URL/);
  }
  assert.throws(
    () => resolveConsoleDevUrl("file:///tmp/index.html"),
    /unsupported scheme "file:"/,
  );
});

test("production navigation allowlist is limited to fast-relay-console://app", () => {
  const allowed = allowedNavigationFor(null);
  assert.equal(
    isAllowedNavigationTarget("fast-relay-console://app/ui/index.html", allowed),
    true,
  );
  assert.equal(
    isAllowedNavigationTarget("fast-relay-console://app/other?x=1#hash", allowed),
    true,
  );
  for (const bad of [
    "fast-relay-console://evil/ui/index.html",
    "http://127.0.0.1:5173/",
    "https://example.com/",
    "file:///etc/passwd",
    "javascript:alert(1)",
  ]) {
    assert.equal(isAllowedNavigationTarget(bad, allowed), false, bad);
  }
});

test("dev navigation allowlist is limited to the configured dev origin", () => {
  const devUrl = resolveConsoleDevUrl("http://127.0.0.1:5173");
  const allowed = allowedNavigationFor(devUrl);
  assert.equal(
    isAllowedNavigationTarget("http://127.0.0.1:5173/ui/index.html", allowed),
    true,
  );
  assert.equal(
    isAllowedNavigationTarget("http://127.0.0.1:5173/?view=clients", allowed),
    true,
  );
  for (const bad of [
    "http://127.0.0.1:5174/",
    "https://127.0.0.1:5173/",
    "https://example.com/",
    "fast-relay-console://app/ui/index.html",
    "javascript:alert(1)",
  ]) {
    assert.equal(isAllowedNavigationTarget(bad, allowed), false, bad);
  }
});
