English | [简体中文](./README.zh-CN.md)

# fast-relay

Zero-inbound, end-to-end encrypted blind relay control & data plane in Rust.

`fast-relay` lets a private service (the **host**) expose a local TCP target without
opening any listening port on the host network. The host dials out to a relay
**Cell**, clients ask the **Director** for a short-lived lease, and the Cell splices
the two WebSocket connections while only ever seeing ciphertext frames. Per-splice
E2EE keys are negotiated directly between host and client.

- **Zero inbound on the host**: hosts only make outbound WebSocket connections.
- **Blind relay**: after a small JSON handshake, Cells forward
  Noise XX (`Noise_XX_25519_ChaChaPoly_SHA256`) ciphertext records and never
  hold data-plane keys or plaintext.
- **Authenticated E2EE with pinning**: the host proves possession of a
  persistent X25519 static identity during the Noise XX handshake, and dialers
  can pin the expected host public key (`--host-pubkey`) to reject a
  man-in-the-middle Cell with `HostKeyMismatch`.
- **Single-splice multiplexing (`mux_v1`)**: one E2EE splice can carry many
  concurrent logical TCP streams with independent flow control, half-close,
  and per-stream reset. Legacy raw single-stream clients still negotiate `raw`
  automatically, and the Cell remains completely blind to streams and frames.
- **Capability security**: ES256 (P-256) JWTs bound to one scope and one endpoint,
  short-TTL leases bound to one Cell, real-time revocation, drain, and quotas.
- **Decoupled Director console (`console-web/`)**: the Rust binary has zero
  compile-time frontend dependency (no `include_bytes!` / checked-in `dist/`).
  The console is a standalone React 19 + TypeScript + Vite + Tailwind CSS v4 +
  shadcn/ui (Radix UI) + TanStack Query + cmdk + sonner SPA that can run from
  any origin against any Director Base URL (with saved environments), or be
  optionally mounted by the Director with `--ui-dir <dist>` at `/ui`. It keeps
  the obsidian NOC A+C fused experience: live interactive SVG topology
  (`Director → Cells → Endpoints → Active Splices`), KPI strip, dense
  Cells/Routes/Active Leases tables with `/` filters and inline
  `DRAIN`/`REVOKE`, a right-hand Radix Sheet Node Inspector, diffed millisecond
  Live Event Feed, Prometheus trends plus parsed/raw metric views, Admin API
  Playground, and a `cmdk` `⌘K` command palette with `j/k/d/r` shortcuts.
- **Electron desktop shell (`console-desktop/`)**: a thin TypeScript Electron
  wrapper reusing the same `console-web` bundle with native macOS
  `hiddenInset` title bar drag regions, native menus (`⌘K`, refresh, DevTools),
  `contextIsolation: true`, `nodeIntegration: false`, and `electron-builder`
  packaging for `.app`/`.dmg`.
- **Typed protocol bindings**: `ts-rs` v11 exports Director/protocol DTOs to
  `console-web/src/generated/` via
  `fast-relay generate-ts --out console-web/src/generated`; the test suite
  includes a generated-binding drift check plus `--cors-origin` / `--ui-dir`
  integration tests that pass in a pure Rust environment with no frontend build.
- **Hardened edge**: pre-auth `governor` global/per-IP rate limits, HTTP body
  size and request timeout limits, bounded WebSocket frame sizes, host Control
  idle timeout cleanup, and optional native TLS (HTTPS + WSS) via rustls.
- **Resilient clients and operations**: `backon` exponential backoff reconnects
  for the host Control channel and bounded mux splice rebuilds, `tokio-util`
  cancellation/task tracking for graceful shutdown, versioned SQLite migrations
  via `sqlx::migrate!`, and official `prometheus-client` metrics with labels and
  a resolve latency histogram.
- **Rust workspace**: 5 crates, edition 2024, Rust 1.96, SQLite persistence behind
  a store trait that is straightforward to back with PostgreSQL.
- **Batteries included**: `fast-relay` CLI (server, admin, token issuance, host
  agent, local dialer), SDK, Prometheus metrics, and real TCP/WebSocket end-to-end
  tests.

See [docs/architecture.md](docs/architecture.md) for diagrams, protocol details,
state machines and the threat model.

## Workspace layout

| Crate | Path | Responsibility |
| --- | --- | --- |
| `relay-proto` | `crates/relay-proto` | Wire types, capability claims, handshake frames, binary mux frames, ids, shared constants & validation. |
| `relay-store` | `crates/relay-store` | `RelayStore` trait + SQLite implementation with migrations (Cells, Cell endpoints, sticky routes, leases, revocations). |
| `relay-core` | `crates/relay-core` | Director control plane, Cell data plane, ES256 authority/JWKS verification, metrics, combined/director/cell startup. |
| `relay-sdk` | `crates/relay-sdk` | `HostAgent`, `ClientDialer`, `MuxSession`/`MuxStream`/`MuxTunnel`, Noise XX record layer (`snow`) with persistent host identity and pinning, reconnect/backoff, WebSocket TLS/custom-CA setup. |
| `relay-cli` | `crates/relay-cli` | `fast-relay` binary: `serve`, `status`, `revoke`, `cell drain`, `token issue`, `expose`, `dial`, `generate-ts`. |
| `console-web` | `console-web/` | Standalone Director NOC console (React 19, TypeScript, Vite, Tailwind CSS v4, Radix UI/shadcn-style primitives, TanStack Query, cmdk, sonner). Protocol DTOs are not hand-written: they come from `console-web/src/generated/`. |
| `console-desktop` | `console-desktop/` | Thin Electron desktop shell (TypeScript, main/preload, secure defaults, native menu, electron-builder macOS packaging) that loads the same `console-web` UI. |

The Rust workspace and frontend are fully decoupled: `cargo build` / `cargo test`
never embed, require, or touch frontend build output. The Director can still
serve a locally built bundle when explicitly asked with `--ui-dir <path>`, and
can allow browser calls from an independently hosted console or Vite dev server
with `--cors-origin <origin>`. By default no CORS wildcard is enabled and no UI
routes are mounted.

Frontend stack overview:

- `console-web/`: React 19 + TypeScript + Vite 6, Tailwind CSS v4
  (`@tailwindcss/vite`), shadcn/ui-style primitives over Radix UI
  (`@radix-ui/react-dialog`, `@radix-ui/react-tabs`, `@radix-ui/react-tooltip`,
  `class-variance-authority`, `clsx`, `tailwind-merge`), `lucide-react` icons,
  `cmdk` command palette, `sonner` toasts, `@tanstack/react-query` polling and
  cache invalidation. Uses `npm` with the public registry lockfile
  (`console-web/package-lock.json`).
- `console-desktop/`: TypeScript + Electron (`titleBarStyle: 'hiddenInset'` on
  macOS, `contextIsolation: true`, `nodeIntegration: false`, custom
  `fast-relay-console://` protocol with CSP, `capturePage()` screenshot helper
  via `FAST_RELAY_CAPTURE_PATH` in development/verification), plus
  `electron-builder` macOS `.app`/`.dmg` configuration.

## Quick start (single-process combined mode)

Requirements: Rust 1.96.0 (pinned by `rust-toolchain.toml`), `cmake` and a C
compiler for `aws-lc-rs`. `jq` is optional (used below to extract tokens).

```sh
cargo build --release

# Terminal 1: start a combined Director + Cell on 127.0.0.1:9000.
# The ES256 signing key and SQLite database are created in .fast-relay/.
fast-relay --data-dir .fast-relay serve --role combined --listen 127.0.0.1:9000

# Terminal 2: mint capability tokens from the same data directory.
ADMIN_TOKEN=$(fast-relay --data-dir .fast-relay token issue \
  --scope admin --subject ops --ttl 3600 | jq -r .token)
HOST_TOKEN=$(fast-relay --data-dir .fast-relay token issue \
  --scope host --endpoint echo@dev --subject host-a --ttl 3600 | jq -r .token)
CLIENT_TOKEN=$(fast-relay --data-dir .fast-relay token issue \
  --scope client --endpoint echo@dev --subject client-a --ttl 3600 | jq -r .token)

# Expose a local TCP service (any echo/TCP server) as endpoint echo@dev.
# This process makes only outbound connections and accepts both mux and raw
# clients automatically (--max-streams caps concurrent logical streams).
# `expose` persists its host Noise identity in <data-dir>/host-identity.key and
# prints the 32-byte public key hex on stdout once the endpoint is registered.
fast-relay expose \
  --endpoint echo@dev \
  --target 127.0.0.1:8080 \
  --cell ws://127.0.0.1:9000 \
  --token "$HOST_TOKEN" \
  --max-streams 128

# In another terminal: listen locally on 127.0.0.1:7000 and forward all TCP
# connections over one shared mux_v1 E2EE splice (the default mode).
# Use --mode raw for a legacy raw splice per connection.
fast-relay --director http://127.0.0.1:9000 dial \
  --endpoint echo@dev \
  --listen 127.0.0.1:7000 \
  --token "$CLIENT_TOKEN" \
  --mode mux \
  --max-streams 128

# Local usage: everything written to 127.0.0.1:7000 is echoed by the target.
printf 'hello fast-relay\n' | nc 127.0.0.1 7000
```

To pin the host identity printed by `expose`, pass the 64-character hex public
key to `dial` with `--host-pubkey <hex>`; a mismatched host key fails the splice
with `HostKeyMismatch` before any application data is relayed.

Native TLS can be enabled by giving the server a PEM certificate chain and key;
clients that do not trust a public CA can supply a custom root CA PEM:

```sh
# Server: HTTPS + WSS on the same listener (flags or FAST_RELAY_TLS_CERT/KEY).
fast-relay --data-dir .fast-relay serve --role combined --listen 127.0.0.1:9000 \
  --tls-cert cert.pem --tls-key key.pem

# Host and dialer: trust a private CA and pin the host public key.
fast-relay expose --endpoint echo@dev --target 127.0.0.1:8080 \
  --cell wss://127.0.0.1:9000 --token "$HOST_TOKEN" \
  --identity-key .fast-relay/host-identity.key --ca-cert ca.pem

fast-relay --director https://127.0.0.1:9000 dial --endpoint echo@dev \
  --listen 127.0.0.1:7000 --token "$CLIENT_TOKEN" \
  --host-pubkey "$HOST_PUBKEY" --ca-cert ca.pem
```

Administration while the server is running:

```sh
# Inspect cells, routes, active leases and revocation counters.
fast-relay --director http://127.0.0.1:9000 --admin-token "$ADMIN_TOKEN" status

# Revoke an endpoint (or a single --lease <lease-id>). In-flight splices are
# kicked immediately with close code 4001 and old leases are rejected on reconnect.
fast-relay --director http://127.0.0.1:9000 --admin-token "$ADMIN_TOKEN" \
  revoke --endpoint echo@dev --reason compromised

# Drain a Cell: stop routing new splices to it and optionally kick in-flight
# splices after a grace deadline (close code 4002).
fast-relay --director http://127.0.0.1:9000 --admin-token "$ADMIN_TOKEN" \
  cell drain cell-local --deadline-ms 5000
```

Admin endpoints also accept `x-fast-relay-admin-secret` when the server was
started with `--admin-secret` / `FAST_RELAY_ADMIN_SECRET`.

### Director console UI (`console-web/` + `console-desktop/`)

The console is a standalone SPA that connects to any Director Base URL. On the
login screen or the top connection bar you can enter a Director Base URL
(defaults to same-origin when served by the Director, or
`http://127.0.0.1:19480` for standalone/dev/Electron), save multiple named
environment profiles, and switch clusters. Authenticate with the admin secret
(`x-fast-relay-admin-secret`) or an admin JWT; the credential is kept only in
browser `sessionStorage` for that tab/session.

There are three supported ways to run it:

```sh
# 1. Independent console (Vite dev or static dist) against a separate Director.
npm --prefix console-web ci
npm --prefix console-web run dev                 # http://127.0.0.1:5173, default Director http://127.0.0.1:19480

# Director must allow the console origin when it is cross-origin:
fast-relay --data-dir .fast-relay serve --role director --listen 127.0.0.1:19480 \
  --internal-secret "$INTERNAL_SECRET" \
  --cors-origin http://127.0.0.1:5173

# Static build served by any web server (nginx, python -m http.server, ...):
npm --prefix console-web run build
npx --prefix console-web vite preview --base /ui/ --port 4173

# 2. Optional single-host mode: mount console-web/dist in the Director binary.
fast-relay --data-dir .fast-relay serve --role combined --listen 127.0.0.1:19480 \
  --ui-dir console-web/dist                     # serves /ui (and / redirects to /ui)

# 3. Electron desktop shell reusing the same console-web build.
npm --prefix console-web run build
npm --prefix console-desktop ci
npm --prefix console-desktop run start           # native window loading ../console-web/dist
npm --prefix console-desktop run dev             # Vite dev server + Electron
npm --prefix console-desktop run dist            # electron-builder macOS .app/.dmg
```

The console keeps an obsidian NOC interaction model: the KPI strip and interactive
topology sit above three dense tables (Cells, Routes, Active Leases) with
per-column `/` filters and inline `DRAIN` / `REVOKE` actions. Clicking any table
row synchronizes the matching topology node and opens the right-hand Node
Inspector; Drain and Revoke use two-step confirmation and show live API result
cards. The bottom workbench switches between:

1. **Live Event Feed** — diffs each `/v1/admin/status` snapshot and streams
   millisecond-timestamped transitions (`CELL ONLINE`, `HEARTBEAT`, `ROUTE ADD`,
   `LEASE ISSUED`, `LEASE REVOKED`, `API DRAIN`, `API REVOKE`, …), with filter and
   clear controls.
2. **Prometheus Trends** — six sliding trend charts plus parsed metric detail and
   raw `/metrics` text.
3. **Admin API Playground** — a live log of issued admin requests with JSON
   request/response bodies for troubleshooting and copying.

`⌘K` / `Ctrl+K` opens the `cmdk` fuzzy command palette over Cells, Endpoints,
Leases and operations (`drain <cell>`, `revoke <lease|endpoint>`, `refresh`,
`toggle pause`, `switch director environment`); `j`/`k` moves selection, `d`
drains, `r` revokes, `/` filters, `Esc` closes. Drain/Revoke and error feedback
use `sonner` toasts, polling/caching/pause and post-action invalidation use
`@tanstack/react-query`, and the right-hand Node Inspector is a Radix Sheet. In
separated mode the console aggregates Director `/metrics` with each Cell's
metrics through the admin-only proxy `GET /v1/admin/cells/{cell_id}/metrics`.
In Electron on macOS, the preload bridge exposes minimal desktop metadata so the
top bar automatically reserves traffic-light space and applies
`-webkit-app-region: drag` / `no-drag` regions.

Frontend source, generated bindings and CI commands:

```sh
# Regenerate ts-rs v11 TypeScript bindings (checked in under console-web/src/generated/).
fast-relay generate-ts --out console-web/src/generated   # or: just generate-ts

# Build/serve the standalone console (no checked-in dist/).
npm --prefix console-web ci --registry=https://registry.npmjs.org/
npm --prefix console-web run build                        # or: just console-web-build

# Compile the Electron main/preload TypeScript (CI skips the Electron binary download).
ELECTRON_SKIP_BINARY_DOWNLOAD=1 npm --prefix console-desktop ci --registry=https://registry.npmjs.org/
npm --prefix console-desktop run build                    # or: just console-desktop-build
```

## Separated Director + Cell deployment

```sh
export INTERNAL_SECRET="$(openssl rand -hex 32)"

# Director (control plane, signing key, SQLite state).
fast-relay --data-dir director-data serve --role director --listen 127.0.0.1:9000 \
  --internal-secret "$INTERNAL_SECRET"

# Two Cells (data plane). They register via HTTP heartbeats to the Director.
fast-relay --data-dir cell1-data serve --role cell --cell-id cell-1 \
  --listen 127.0.0.1:9101 --director-url http://127.0.0.1:9000 \
  --internal-secret "$INTERNAL_SECRET"

fast-relay --data-dir cell2-data serve --role cell --cell-id cell-2 \
  --listen 127.0.0.1:9102 --director-url http://127.0.0.1:9000 \
  --internal-secret "$INTERNAL_SECRET"
```

Issue tokens from the **Director's** data directory (`director-data`); Cells
fetch `/v1/jwks.json` from the Director to verify them. Hosts register on a Cell
with `ws://127.0.0.1:9101` (or `:9102`); clients resolve through the Director at
`http://127.0.0.1:9000`. Routes are sticky while the primary Cell is healthy and
not draining; draining a Cell re-routes new leases to another healthy Cell that
advertises the endpoint.

Useful server flags (all have TOML-file equivalents):

| Flag | Default | Meaning |
| --- | --- | --- |
| `--role combined\|director\|cell` | `combined` | Process role. |
| `--listen <addr>` | `127.0.0.1:9000` | HTTP/WebSocket listen address (`:0` picks an ephemeral port). |
| `--data-dir <dir>` | `.fast-relay` | SQLite database + ES256 signing key (`signing-key.pem`). |
| `--cell-id <id>` | `cell-local` | Cell identifier (cell and combined roles). |
| `--director-url <url>` | - | Required for the cell role. |
| `--advertise-url <ws-url>` | derived from bound address | Dialer-facing Cell WebSocket URL. |
| `--internal-url <http-url>` | derived from bound address | Director-to-Cell internal HTTP URL. |
| `--internal-secret <secret>` | random in combined; required for director/cell | Shared secret for internal Director <-> Cell calls. |
| `--admin-secret <secret>` | - | Optional header-based admin secret. |
| `--lease-ttl <secs>` | `30` | Lease token TTL. |
| `--cell-timeout-ms <ms>` | `5000` | Director marks a Cell unhealthy after this heartbeat gap. |
| `--heartbeat-interval-ms <ms>` | `500` | Cell heartbeat cadence. |
| `--max-splices-per-endpoint <n>` | `4` | Concurrent inbound splice quota per endpoint per Cell. With `mux_v1`, one splice carries many logical streams, so a quota of `1` is often enough. |
| `--host-timeout-ms <ms>` | `5000` | How long the Cell waits for the host to join an `OpenSplice`. |
| `--cell-capacity <n>` | `1024` | Hard cap on concurrent splices per Cell (also advertised). |
| `--tls-cert <pem>` | - | PEM certificate chain path; enables native HTTPS + WSS when paired with `--tls-key`. |
| `--tls-key <pem>` | - | PEM private key path; required together with `--tls-cert`. |
| `--control-idle-timeout-ms <ms>` | `75000` | Close idle host Control connections (Ping every half interval, close code `1000 control_idle_timeout`). |
| `--max-request-body-bytes <n>` | `1048576` | Maximum HTTP request body size; larger bodies are rejected with `413`. |
| `--rate-limit-global-per-second <n>` | `10000` | Global pre-auth request rate across all clients. |
| `--rate-limit-global-burst <n>` | `20000` | Global token bucket burst capacity. |
| `--rate-limit-per-ip-per-second <n>` | `500` | Per-client-IP pre-auth request rate. |
| `--rate-limit-per-ip-burst <n>` | `1000` | Per-client-IP token bucket burst capacity. |
| `--cors-origin <origin>` | - | Explicit CORS origin allowed to call the Director API from a browser (repeatable/comma-separated; wildcard `*` rejected; env `FAST_RELAY_CORS_ORIGIN`). |
| `--ui-dir <path>` | - | Optional prebuilt `console-web/dist` directory served at `/ui` with `/` redirecting to `/ui`; when unset no UI routes are mounted (env `FAST_RELAY_UI_DIR`). |
| `--config <file.toml>` | - | Load defaults from TOML; explicit CLI flags override file values. |

Example TOML config:

```toml
role = "combined"
listen = "127.0.0.1:9000"
data_dir = ".fast-relay"
cell_id = "cell-local"
lease_ttl_secs = 30
cell_timeout_ms = 5000
heartbeat_interval_ms = 500
max_splices_per_endpoint = 4
cell_capacity = 1024
host_timeout_ms = 5000
rate_limit_enabled = true
rate_limit_global_per_second = 10000
rate_limit_global_burst = 20000
rate_limit_per_ip_per_second = 500
rate_limit_per_ip_burst = 1000
max_request_body_bytes = 1048576
request_timeout_ms = 30000
control_idle_timeout_ms = 75000
# tls_cert_path = "cert.pem"
# tls_key_path = "key.pem"
cors_origin = "http://127.0.0.1:5173"
ui_dir = "console-web/dist"
```

Environment variables: `FAST_RELAY_DIRECTOR`, `FAST_RELAY_ADMIN_TOKEN`,
`FAST_RELAY_DATA_DIR`, `FAST_RELAY_LOG_FORMAT` (`text` or `json`),
`FAST_RELAY_INTERNAL_SECRET`, `FAST_RELAY_ADMIN_SECRET`,
`FAST_RELAY_TLS_CERT`, `FAST_RELAY_TLS_KEY`, `FAST_RELAY_IDENTITY_KEY`,
`FAST_RELAY_CORS_ORIGIN`, `FAST_RELAY_UI_DIR`,
`FAST_RELAY_CA_CERT`, `FAST_RELAY_HOST_PUBKEY`,
`FAST_RELAY_HOST_TOKEN`, `FAST_RELAY_CLIENT_TOKEN`, `RUST_LOG`.

## CLI reference

| Command | Description |
| --- | --- |
| `fast-relay serve [--config file.toml]` | Start a `combined`, `director` or `cell` server; Ctrl-C shuts down gracefully. |
| `fast-relay status` | `GET /v1/admin/status`; prints JSON (cells, routes, active leases, revocation counters). |
| `fast-relay revoke (--endpoint <id> \| --lease <id>) [--reason <text>]` | Revoke leases and kick in-flight splices in real time. |
| `fast-relay cell drain <cell-id> [--deadline-ms <ms>]` | Mark a Cell draining; optional deadline closes remaining splices. |
| `fast-relay token issue --scope client\|host\|admin [--endpoint <id>] [--subject <s>] [--ttl <secs>]` | Mint an ES256 capability token from `<data-dir>/signing-key.pem`. |
| `fast-relay expose --endpoint <id> --target <host:port> --cell <ws-url> --token <host-token> [--max-streams <n>] [--identity-key <path>] [--ca-cert <pem>]` | Run a `HostAgent`: Control connection + E2EE splice host; serves both `mux_v1` and `raw` clients. Persists the host Noise identity (default `<data-dir>/host-identity.key`) and prints its 64-character hex public key on stdout. |
| `fast-relay --director <http-url> dial --endpoint <id> --listen <host:port> --token <client-token> [--mode mux\|raw] [--max-streams <n>] [--host-pubkey <hex>] [--ca-cert <pem>]` | Local TCP listener; default `mux` shares one lazily connected splice across local connections, `raw` resolves and dials one splice per connection. `--host-pubkey` pins the host Noise identity; `--ca-cert` trusts a private root CA for HTTPS/WSS. |
| `fast-relay generate-ts --out <dir>` | Export all Director/protocol TypeScript types with `ts-rs` v11 into `<dir>` (including generated headers and `index.ts`). |

All JSON-producing commands print pretty-printed JSON to stdout and fail with a
non-zero exit code and diagnostic on API errors.

## Testing and quality gates

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check advisories bans licenses sources
# or: just check-everything  (fmt-check + check + test-no-run + clippy)
# or: just ci               (check-everything + test)
```

Before opening a PR, run `just pre-pr-check` on a clean tree after committing;
it checks merge conflicts against `origin/main` and runs fmt, clippy, tests and
cargo-deny. See [AGENTS.md](AGENTS.md) for the full code and test conventions.

The integration suite runs real loopback TCP and WebSocket servers with no mocks:

1. `combined_e2ee_blind_relay`: combined mode, host exposes a real TCP echo
   server, client resolves a short-TTL lease, E2EE round-trip succeeds (including
   >32 KiB chunking), and the Cell's traffic observer proves relayed frames never
   contain the plaintext marker.
2. `in_flight_revoke_kicks_splice_and_rejects_old_lease`: an established splice is
   kicked within the deadline with close code 4001 after `revoke`, and reconnecting
   with the revoked lease ticket is rejected (HTTP 401). Fresh leases still work.
3. `separated_director_cells_drain_reroute`: Director + two Cells verify HTTP
   heartbeat registration, sticky routing to Cell-1, drain with deadline kicks the
   in-flight splice (4002), new resolves route to Cell-2, the draining Cell rejects
   new splices (503), and traffic succeeds through Cell-2.
4. `unidirectional_permissions_and_quota`: host tokens cannot resolve, client
   tokens cannot register as host, endpoint-bound tokens reject other endpoints,
   expired capability/lease tokens are rejected (401), the per-endpoint quota
   rejects a second concurrent splice (429) without affecting the first, and
   closing the splice releases the slot.
5. `mux_quota_blind_relay` (`crates/relay-core/tests/mux_quota_blind_relay.rs`):
   with `max_splices_per_endpoint = 1`, 20 concurrent logical streams exchange
   distinct payloads over one mux splice; the Cell gauge
   `fast_relay_splices == 1`, and `TrafficObserver` sees no plaintext markers
   and no decodable mux frames.
6. `mux_stream_isolation` (`mux_stream_isolation.rs`): one stream half-closes
   (`shutdown` -> `Fin`) and still reads the complete echoed response, another
   is actively `Reset`, and unrelated streams continue round-tripping.
7. `mux_large_transfer` (`mux_large_transfer.rs`): four concurrent 768 KiB
   transfers stay byte-identical while a 3 MiB slow-consumer stream is stalled
   by flow-control backpressure, then drains completely with no deadlock or
   truncation.
8. `mux_revoke_cascade` (`mux_revoke_cascade.rs`): in-flight `revoke` closes the
   mux splice with 4001 and propagates explicit 4001/revoked errors to all
   active streams promptly; the old lease is rejected (401) and a fresh mux
   lease still works.
9. `mux_stream_limit` (`mux_stream_limit.rs`): exceeding a configured stream
   limit is rejected cleanly (host `Reset(StreamLimitExceeded)` or client
   `SdkError::StreamLimitExceeded`) without affecting the session or active
   streams, and freeing a slot allows a replacement stream.
10. `mux_tunnel_and_raw_compat` (`mux_tunnel_and_raw_compat.rs`): raw
    `ClientDialer::connect` still works alongside mux; `MuxTunnel` lazily shares
    one splice, rebuilds on the next stream after host disconnection (4404
    cascade), and propagates auth failures normally.
11. `cli_expose_dial_mux` (`crates/relay-cli/tests/cli_expose_dial_mux.rs`):
    compiled `expose` + default-mux `dial` under
    `max_splices_per_endpoint = 1` carry 16 concurrent ~50 KiB local TCP
    connections over a single splice (`fast_relay_splices 1`).
12. `noise_anti_mitm` (`noise_anti_mitm.rs`): pinned host public key succeeds,
    a wrong pin fails with `HostKeyMismatch`, the Cell traffic observer sees
    zero plaintext, and a persisted host identity reloads to the same key.
13. `http_limits` (`http_limits.rs`): low per-IP and global rate-limit
    thresholds return `429` JSON `rate_limited` with matching
    `fast_relay_rate_limited_total{scope=...}` counters; oversized request
    bodies return `413` while small bodies still succeed.
14. `host_reconnect` (`host_reconnect.rs`): `HostAgent` automatically reconnects
    to Control after an unexpected disconnect/restart using backoff and
    re-registration, and a new dial succeeds afterward.
15. `control_idle_timeout` (`control_idle_timeout.rs`): a silent Control
    WebSocket is closed after a short configured idle timeout, its endpoint and
    routes are removed, and active splices are cancelled.
16. `tls_https_wss` (`tls_https_wss.rs`): native tokio-rustls HTTPS/WSS with an
    ephemeral CA/leaf chain; a client with the custom CA does an `https://`
    resolve, a `wss://` mux splice round-trip, and an admin HTTPS revoke.
17. `metrics_shutdown` (`metrics_shutdown.rs`): combined mode counts revoke,
    kicked splices and drain exactly once with `role="combined"` labels,
    renders valid Prometheus text with histogram buckets/sum/count, and
    `RunningServer::shutdown` cancels active control/splice tasks promptly
    without hanging.
18. `director_ui` (`crates/relay-core/tests/director_ui.rs`): `--ui-dir` static
    serving at `/ui` (with `/` redirect, SPA fallback, asset content types,
    traversal/missing-asset `404`), no UI routes when unset, configurable CORS
    headers/preflight and wildcard rejection, startup validation of invalid UI
    dirs, plus the admin-only cross-Cell metrics proxy (`401` unauthenticated,
    `404` unknown Cell).
19. `cli_cors_ui` (`crates/relay-cli/tests/cli_cors_ui.rs`): compiled
    `fast-relay serve` with `--cors-origin` / `--ui-dir` flags, TOML `ui_dir`,
    and `FAST_RELAY_CORS_ORIGIN` env configuration.

`crates/relay-cli/tests/cli_admin_smoke.rs` and `cli_expose_dial_smoke.rs`
additionally execute the compiled `fast-relay` binary for `serve`,
`token issue`, `status`, `revoke`, `cell drain`, `expose`, and `dial`.

`crates/relay-proto/tests/generated_ts_drift.rs` verifies that checked-in
`console-web/src/generated/` files match `export_typescript`. CI runs pure Rust
(`cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace`, `cargo deny check`) without Node, and a separate
`console` job runs `npm ci` + `npm run build` for `console-web` and TypeScript
compilation for `console-desktop` with `ELECTRON_SKIP_BINARY_DOWNLOAD=1`.

## Protocol and API surface

- HTTP (Director): `POST /v1/cells/heartbeat`, `POST /v1/resolve`,
  `GET /v1/admin/status`, `POST /v1/admin/revoke`,
  `POST /v1/admin/cells/{cell_id}/drain`,
  `GET /v1/admin/cells/{cell_id}/metrics` (admin-only Cell metrics proxy),
  `GET /v1/jwks.json`, `GET /healthz`, `GET /metrics`,
  `POST /v1/internal/leases/verify` (internal secret).
- Optional mounted Director console (`--ui-dir`): `GET /` redirects to `/ui`;
  `GET /ui` and `GET /ui/*` serve the local `console-web/dist` bundle with SPA
  fallback. Without `--ui-dir` these routes are not mounted. CORS responses are
  emitted only for explicit `--cors-origin` entries.
- WebSocket (Cell): `GET /v1/control?endpoint=...` (host control),
  `GET /v1/splice?splice_id=...` (dialer), `GET /v1/splice/host?splice_id=...&endpoint=...`
  (host join), `POST /v1/internal/revoke`, `POST /v1/internal/drain`.
- Capability scopes: `client_connect` (resolve only), `host_control` (control and
  host splice registration only), `lease_splice` (single Cell splice, short TTL),
  `admin` (status/revoke/drain). Tokens are scope- and endpoint-bound; leases are
  additionally cell-bound.
- Close codes: `4001` revoked, `4002` draining, `4003` quota (legacy constant),
  `4009` superseded, `4401` unauthorized, `4403` forbidden, `4404` endpoint
  offline/host gone, `4408` host timeout, `4400` protocol error.
- E2EE handshake and record layer: Noise XX
  (`Noise_XX_25519_ChaChaPoly_SHA256` via `snow`) with three JSON handshake
  frames (`ClientHello`, `ServerHello`, `ClientFinish`). The protocol version,
  framing mode, and `splice_id` are bound into both the Noise prologue and every
  handshake payload. The host authenticates with its persistent X25519 static
  identity (`HostIdentity`); the dialer optionally verifies it against a pinned
  public key (`HostIdentityPin`, returning `HostKeyMismatch` on mismatch).
  Transport records use `snow::TransportState`; each WebSocket binary frame is
  one Noise message, and plaintext is chunked to at most 32 KiB.
- Framing mode negotiation: `ClientHello`/`ServerHello`/`ClientFinish` carry
  `mode` (`raw` or `mux_v1`; a missing field decodes as `raw` for legacy peers).
  The host echoes the requested mode and the dialer rejects a mismatch instead
  of silently downgrading; the mode tag is bound into the Noise prologue and
  authenticated handshake payloads.
- Mux layer (`mux_v1`): a 13-byte binary header (kind, stream id, arg, payload
  length) with `Open`, `Data`, `Fin`, `Reset`, `WindowUpdate`, and `GoAway`
  frames, all encrypted inside E2EE records; every encoded frame is at most
  32 KiB and automatically sliced. Client stream ids increase monotonically by
  2. Each stream has an independent 256 KiB initial receive/send window; a
  receiver sends `WindowUpdate` after consuming at least half, bounding memory
  and preventing head-of-line blocking. Default `max_concurrent_streams` is
  128.

## Security boundary (V1 MVP)

Read this before exposing anything sensitive.

- **Zero inbound & blind relay** are enforced by construction: a host only opens
  outbound WebSockets and the Cell only forwards opaque binary frames. Handshake
  frames are plaintext JSON metadata carrying the Noise XX handshake messages;
  application payloads are encrypted before they reach the Cell, and the Cell's
  traffic observer in tests confirms plaintext markers never appear in relayed
  frames.
- **Noise XX authenticates the host identity.** Each host has a persistent
  X25519 static key (`HostIdentity`, stored at `<data_dir>/host-identity.key` by
  default, owner-only permissions on Unix) and proves possession during Noise XX.
  Dialers can pin the expected host public key (`--host-pubkey` /
  `HostIdentityPin::Pinned`); a mismatch or tampered handshake fails with
  `HostKeyMismatch`, preventing a malicious or compromised Cell from acting as a
  man-in-the-middle. Unpinned dialers accept whichever host key the handshake
  presents (trust-on-first-use), and host static keys are not tied to a
  certificate authority or client identity.
- **Transport encryption is deployment-dependent.** Both raw `ws://`/`http://`
  and native TLS `wss://`/`https://` are supported. Set `--tls-cert` and
  `--tls-key` (or `FAST_RELAY_TLS_CERT`/`FAST_RELAY_TLS_KEY`) to enable HTTPS +
  WSS with rustls on the same listener; SDK/CLI clients can trust a private CA
  with `--ca-cert`. In production, always use `wss`/`https` (or a trusted TLS
  terminator); otherwise bearer tokens and the internal secret travel in
  plaintext.
- **Secrets**: the ES256 signing key is stored at `<data_dir>/signing-key.pem`
  with owner-only permissions on Unix and should be protected like a root
  credential. The host Noise identity key is stored at
  `<data_dir>/host-identity.key` (override with `--identity-key`) with the same
  protection. `internal_secret` is required in separated roles to authenticate
  Director <-> Cell calls; `admin_secret` is optional alternative to admin JWTs.
  Never reuse production secrets in examples or commit them.
- **Revocation and drain semantics**: revocation updates durable lease state and
  pushes an in-memory cancellation to affected Cells synchronously; reachable
  Cells kick matching active splices immediately (close codes 4001/4002). If a
  Cell is unreachable, its in-flight splices cannot be kicked remotely, but any
  new splice on that Cell fails the Director lease check for revoked leases once
  connectivity returns. Drain stops new splices immediately and closes remaining
  splices after the optional deadline.
- **Leases** are short-lived capabilities, not strictly single-use tokens: a valid
  lease can be used for more than one splice on its bound Cell until expiry or
  revocation, subject to quota/capacity. Use `/v1/admin/revoke --lease <id>` or
  `--endpoint <id>` to invalidate them.
- **Quotas**: per-endpoint concurrent inbound splice quota and Cell-wide capacity
  are enforced in-memory on each Cell and reset on restart; capacity is also
  advertised in heartbeats. A single `mux_v1` splice can carry many logical
  streams, so the effective number of TCP connections per splice is bounded by
  the negotiated `max_concurrent_streams`, not by the splice quota; configure
  both `max_splices_per_endpoint` and `--max-streams` for your workload.
  Pre-auth request rate limiting is enforced before authentication/body parsing
  by `governor` with configurable global and per-IP token buckets (defaults:
  global 10000/s burst 20000, per-IP 500/s burst 1000) and returns HTTP `429`
  JSON with `error: "rate_limited"`; rejected requests are counted in
  `fast_relay_rate_limited_total{scope="ip|global"}`. HTTP bodies are capped at
  1 MiB by default (`--max-request-body-bytes`, `413` on overflow), requests
  time out after 30 s by default, Control WebSocket frames are limited to 64 KiB
  and splice frames to 32768+16 bytes, and idle host Control connections are
  closed after 75 s by default (`--control-idle-timeout-ms`) so lost hosts are
  cleaned up automatically. There is no distributed rate limiter or per-token
  rate limiting yet.
- **Observability**: `/healthz`, `/metrics` and `/v1/jwks.json` are unauthenticated.
  `/metrics` is rendered by `prometheus-client` with role labels (`role`) on
  counters, `scope` labels on rate-limit rejections, and a
  `fast_relay_resolve_duration_seconds` histogram; it contains counts/latencies
  only, no payloads or tokens. Restrict network access accordingly.
- **Storage**: SQLite stores Cell records, routes, lease metadata (ids, endpoint,
  Cell, subject, timestamps, revocation timestamps) and revocation reasons; it
  does not store payloads or private application data. The `RelayStore` trait is
  intentionally object-safe so a PostgreSQL backing store can be substituted.

## License

Apache-2.0. See [LICENSE](LICENSE).
