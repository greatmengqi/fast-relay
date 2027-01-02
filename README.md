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
  short-TTL leases bound to one Cell and routing epoch, real-time revocation,
  drain/undrain, and quotas.
- **Active-active HA control plane**: stateless Directors sit behind one load
  balancer URL, share PostgreSQL state and an ES256 signing key, assign Hosts
  through `POST /v1/assign`, fence stale routes with `route_epoch` (`409
  epoch_stale`), rotate JWKS keys with bounded stale-if-error, persist drain
  state before pushing Cells, and expose `/readyz` on every role.
- **Operational Director console**: an embedded dark NOC console at `/` (redirecting
  to `/ui`) with a live interactive SVG topology (`Director → Cells → Endpoints →
  Active Splices`), KPI strip, dense Cells/Routes/Active Leases tables with `/`
  filters and inline `DRAIN`/`REVOKE`, a slide-out Node Inspector with two-step
  confirmation and live result cards, a diffed millisecond Live Event Feed,
  Prometheus trends plus parsed/raw metric views, an Admin API Playground, and a
  `⌘K` fuzzy command palette with keyboard shortcuts.
- **Typed protocol bindings**: `ts-rs` v11 exports Director/protocol DTOs to
  `web/src/generated/` via `fast-relay generate-ts --out web/src/generated`; the
  test suite includes a generated-binding drift check and embedded UI/proxy tests.
- **Hardened edge**: pre-auth `governor` global/per-IP rate limits, HTTP body
  size and request timeout limits, bounded WebSocket frame sizes, host Control
  idle timeout cleanup, and optional native TLS (HTTPS + WSS) via rustls.
- **Resilient clients and operations**: `backon` exponential backoff reconnects
  for the host Control channel and bounded mux splice rebuilds, `tokio-util`
  cancellation/task tracking for graceful shutdown, versioned SQLite/PostgreSQL
  migrations via `sqlx::migrate!`, and official `prometheus-client` metrics with
  labels and a resolve latency histogram.
- **Rust workspace**: 5 crates, edition 2024, Rust 1.96. SQLite is the default
  single-node store; PostgreSQL backs active-active multi-Director HA through the
  same object-safe `RelayStore` trait.
- **Batteries included**: `fast-relay` CLI (server, admin, token issuance, host
  agent, local dialer), SDK, Prometheus metrics, and real TCP/WebSocket end-to-end
  tests.

See [docs/architecture.md](docs/architecture.md) for diagrams, protocol details,
state machines and the threat model.

## Workspace layout

| Crate | Path | Responsibility |
| --- | --- | --- |
| `relay-proto` | `crates/relay-proto` | Wire types, capability claims, handshake frames, binary mux frames, ids, shared constants & validation. |
| `relay-store` | `crates/relay-store` | `RelayStore` trait + SQLite (`migrations/`) and PostgreSQL (`postgres.rs`, `migrations_postgres/`) implementations for Cells, endpoints, sticky routes, route epochs, leases, and revocations. |
| `relay-core` | `crates/relay-core` | Director control plane, Cell data plane, ES256 authority/JWKS verification, metrics, combined/director/cell startup. |
| `relay-sdk` | `crates/relay-sdk` | `HostAgent`, `ClientDialer`, `MuxSession`/`MuxStream`/`MuxTunnel`, Noise XX record layer (`snow`) with persistent host identity and pinning, reconnect/backoff, WebSocket TLS/custom-CA setup. |
| `relay-cli` | `crates/relay-cli` | `fast-relay` binary: `serve`, `status`, `revoke`, `cell drain`, `cell undrain`, `token issue`, `expose`, `dial`, `generate-ts`. |

The Director console source lives in `web/` (React 18 + Vite 5 + TypeScript), and
its built assets are checked in under `web/dist/` and embedded into the binary
with `include_bytes!`. Rust-only builds and tests therefore do not need Node.js;
run `npm --prefix web run build` (or `just ui-build`) after frontend changes.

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

### Director console UI

The binary embeds the Director console and serves it at `/ui` (`/` redirects to
`/ui`). Authenticate with the admin secret (`x-fast-relay-admin-secret`) or an
admin JWT; the credential is kept only in browser `sessionStorage` for that tab.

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

`⌘K` / `Ctrl+K` opens fuzzy search over Cells, Endpoints, Leases and operations
(`drain <cell>`, `revoke <lease|endpoint>`, `refresh`, `toggle pause`); `j`/`k`
moves selection, `d` drains, `r` revokes, `/` filters, and `Esc` closes. In
separated mode the console aggregates Director `/metrics` with each Cell's
metrics through the admin-only proxy `GET /v1/admin/cells/{cell_id}/metrics`.

Frontend source and generated bindings:

```sh
# Regenerate ts-rs v11 TypeScript bindings (checked in under web/src/generated/).
fast-relay generate-ts --out web/src/generated   # or: just generate-ts

# Rebuild the checked-in embedded assets under web/dist/.
npm --prefix web ci
npm --prefix web run build                       # or: just ui-build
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

For single-node separated deployments SQLite in `--data-dir` is enough. For
active-active multi-Director HA, see
[High-availability deployment](#high-availability-deployment-stateless-directors--postgresql).

Unified server configuration is resolved with strict precedence
`CLI flags > FAST_RELAY_* environment variables > TOML file > defaults`. Every
operational value is validated before startup opens keys, storage, or sockets;
invalid values fail with a configuration error instead of being silently
clamped. The complete commented reference (including defaults and production HA
recommendations) lives in [`config.example.toml`](config.example.toml):

```sh
fast-relay config example                  # print the reference TOML template
fast-relay config validate --config ./config.toml  # same checks as startup
fast-relay serve --config ./config.toml
```

Useful server flags (every one has a TOML equivalent and a `FAST_RELAY_*`
environment override):

| Flag | Default | Meaning |
| --- | --- | --- |
| `--role combined\|director\|cell` | `combined` | Process role. |
| `--listen-addr <addr>` (alias `--listen`) | `127.0.0.1:9000` | HTTP/WebSocket listen address (`:0` picks an ephemeral port). |
| `--data-dir <dir>` | `.fast-relay` | Local SQLite database (when `--database-url` is unset), host identity, and optional dev signing key (`signing-key.pem`). |
| `--database-url <url>` | - | `postgres://`/`postgresql://` selects `PostgresStore`; `sqlite://<path>` or unset selects SQLite. PostgreSQL deployments require an explicit signing key before the store is opened. Env: `FAST_RELAY_DATABASE_URL`. |
| `--database-max-connections <n>` | `32` | PostgreSQL connection-pool size, validated `4..=256`. Env: `FAST_RELAY_DATABASE_MAX_CONNECTIONS`. |
| `--database-acquire-timeout-ms <ms>` | `10000` | PostgreSQL pool acquire timeout, validated `1..=600000`. Env: `FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`. |
| `--signing-key-path <pem>` | `<data-dir>/signing-key.pem` | Shared PKCS#8 PEM ES256 signing key. Env: `FAST_RELAY_SIGNING_KEY_PATH`. |
| `--signing-key-pem <pem>` | - | Inline PKCS#8 PEM signing key (prefer env). Env: `FAST_RELAY_SIGNING_KEY_PEM`. |
| `--verify-key-paths <pem>` (alias `--verify-key-path`) | - | Historical verification key PEM paths for rotation (repeatable); inline PEMs via `FAST_RELAY_VERIFY_KEYS_PEM`. |
| `--jwks-refresh-interval-ms <ms>` | `60000` | Periodic remote JWKS refresh interval; effective refresh threshold is `min(interval, max_stale / 2)`. Env: `FAST_RELAY_JWKS_REFRESH_INTERVAL_MS`. |
| `--jwks-fetch-retry-after-ms <ms>` | `30000` | Cooldown between failed remote JWKS refresh attempts; must not exceed `jwks_max_stale_ms`. Env: `FAST_RELAY_JWKS_FETCH_RETRY_AFTER_MS`. |
| `--jwks-max-stale-ms <ms>` | `1800000` | Bounded stale-if-error window for cached remote JWKS keys on Cells. Env: `FAST_RELAY_JWKS_MAX_STALE_MS`. |
| `--cell-id <id>` | `cell-local` | Cell identifier (cell and combined roles). |
| `--director-url <url>` | - | Required for the cell role; the Director/LB base URL that Cells heartbeat, fetch JWKS, and verify leases against. |
| `--advertise-url <ws-url>` | derived from bound address | Dialer-facing Cell WebSocket URL. |
| `--internal-url <http-url>` | derived from bound address | Director-to-Cell internal HTTP URL. |
| `--internal-secret <secret>` | random in combined; required for director/cell | Shared secret for internal Director <-> Cell calls. |
| `--admin-secret <secret>` | - | Optional header-based admin secret. |
| `--lease-ttl-secs <secs>` (alias `--lease-ttl`) | `30` | Lease token TTL, validated `1..=604800`. Env: `FAST_RELAY_LEASE_TTL_SECS`. |
| `--cell-timeout-ms <ms>` | `5000` | Director marks a Cell unhealthy after this heartbeat gap; must exceed `heartbeat_interval_ms`. |
| `--heartbeat-interval-ms <ms>` | `500` | Cell heartbeat cadence. |
| `--max-splices-per-endpoint <n>` | `4` | Concurrent inbound splice quota per endpoint per Cell; must not exceed `cell_capacity`. With `mux_v1`, one splice carries many logical streams, so a quota of `1` is often enough. |
| `--host-timeout-ms <ms>` | `5000` | How long the Cell waits for the host to join an `OpenSplice`. |
| `--cell-capacity <n>` | `1024` | Hard cap on concurrent splices per Cell (also advertised). |
| `--tls-cert-path <pem>` (alias `--tls-cert`) | - | PEM certificate chain path; enables native HTTPS + WSS when paired with `--tls-key-path`. |
| `--tls-key-path <pem>` (alias `--tls-key`) | - | PEM private key path; required together with `--tls-cert-path`. |
| `--control-idle-timeout-ms <ms>` | `75000` | Close idle host Control connections (Ping every half interval, close code `1000 control_idle_timeout`). |
| `--control-heartbeat-interval-ms <ms>` | `10000` | Heartbeat interval advertised to hosts in `HelloAck`. |
| `--cell-hello-timeout-ms <ms>` | `5000` | Timeout for the first Control WebSocket frame (`Hello`) after upgrade. |
| `--cell-close-drain-timeout-ms <ms>` | `200` | Bounded peer-frame drain timeout after sending a splice close frame. |
| `--readyz-cache-ttl-ms <ms>` | `500` | Shared `/readyz` store-probe cache TTL. Env: `FAST_RELAY_READYZ_CACHE_TTL_MS`. |
| `--readyz-warn-interval-ms <ms>` | `5000` | Minimum interval between repeated readiness failure warnings. |
| `--max-request-body-bytes <n>` | `1048576` | Maximum HTTP request body size; larger bodies are rejected with `413`. |
| `--request-timeout-ms <ms>` | `30000` | Per-request HTTP timeout. Env: `FAST_RELAY_REQUEST_TIMEOUT_MS`. |
| `--rate-limit-enabled [true\|false]` | `true` | Enable/disable pre-auth rate limiting. |
| `--rate-limit-global-per-sec <n>` (alias `--rate-limit-global-per-second`) | `10000` | Global pre-auth request rate across all clients. |
| `--rate-limit-global-burst <n>` | `20000` | Global token bucket burst capacity. |
| `--rate-limit-ip-per-sec <n>` (aliases `--rate-limit-per-ip-per-second`, `--rate-limit-per-ip-per-sec`) | `500` | Per-client-IP pre-auth request rate. |
| `--rate-limit-ip-burst <n>` (alias `--rate-limit-per-ip-burst`) | `1000` | Per-client-IP token bucket burst capacity. |
| `--trusted-proxies <ip\|cidr>` (alias `--trusted-proxy`) | - | Repeatable/comma-separated proxy hops trusted for `X-Forwarded-For` client-IP resolution (IPv4/IPv6/CIDR). Env: `FAST_RELAY_TRUSTED_PROXIES`; TOML: `trusted_proxies` (`trusted_proxy` alias). |
| `--drain-default-deadline-ms <ms>` | `30000` | Default grace period before a drain force-closes remaining splices when `deadline_ms` is omitted; `0` forces immediately and must not exceed `drain_max_deadline_ms`. |
| `--drain-max-deadline-ms <ms>` | `86400000` | Upper bound for requested drain deadlines (maximum 7 days). |
| `--host-assign-token-ttl-secs <secs>` | `3600` | TTL of `/v1/assign` host-control tokens. |
| `--revoked-lease-retention-ms <ms>` | `60000` | Retention window for revoked/expired lease rows during cleanup. |
| `--wal-truncate-interval-ms <ms>` | `30000` | Interval between WAL truncation checkpoints. |
| `--cell-push-max-attempts <n>` | `3` | Maximum attempts for Director-to-Cell revoke/drain pushes. |
| `--cell-push-retry-backoff-ms <ms>` | `50` | Base backoff between Director-to-Cell push attempts. |
| `--shutdown-grace-ms <ms>` | `5000` | Grace period for background tasks during graceful shutdown. |
| `--internal-http-timeout-ms <ms>` | `5000` | Timeout for internal HTTP clients (Director/Cell/JWKS). |
| `--internal-http-pool-idle-timeout-ms <ms>` | `15000` | Idle timeout for pooled internal HTTP connections. |
| `--internal-http-pool-max-idle-per-host <n>` | `32` | Maximum idle internal HTTP connections per host. |
| `--config <file.toml>` | - | Load TOML configuration; environment variables override the file and explicit CLI flags override both. |

Every server config field has a corresponding `FAST_RELAY_<UPPER_SNAKE_CASE>`
environment variable (for example `FAST_RELAY_DATABASE_URL`,
`FAST_RELAY_DATABASE_MAX_CONNECTIONS`, `FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`,
`FAST_RELAY_RATE_LIMIT_GLOBAL_PER_SEC`, `FAST_RELAY_RATE_LIMIT_IP_PER_SEC`,
`FAST_RELAY_RATE_LIMIT_IP_BURST`, `FAST_RELAY_TRUSTED_PROXIES`,
`FAST_RELAY_READYZ_CACHE_TTL_MS`, `FAST_RELAY_HEARTBEAT_INTERVAL_MS`,
`FAST_RELAY_CELL_TIMEOUT_MS`, `FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS`,
`FAST_RELAY_DRAIN_MAX_DEADLINE_MS`, `FAST_RELAY_SIGNING_KEY_PATH`,
`FAST_RELAY_SIGNING_KEY_PEM`, `FAST_RELAY_VERIFY_KEY_PATHS`,
`FAST_RELAY_VERIFY_KEYS_PEM`, `FAST_RELAY_JWKS_REFRESH_INTERVAL_MS`,
`FAST_RELAY_JWKS_FETCH_RETRY_AFTER_MS`, `FAST_RELAY_JWKS_MAX_STALE_MS`,
`FAST_RELAY_LEASE_TTL_SECS`, `FAST_RELAY_CELL_CAPACITY`,
`FAST_RELAY_MAX_SPLICES_PER_ENDPOINT`). CLI-only/tooling variables remain
`FAST_RELAY_DIRECTOR`, `FAST_RELAY_ADMIN_TOKEN`, `FAST_RELAY_DATA_DIR`,
`FAST_RELAY_LOG_FORMAT` (`text` or `json`), `FAST_RELAY_IDENTITY_KEY`,
`FAST_RELAY_CA_CERT`, `FAST_RELAY_HOST_PUBKEY`, `FAST_RELAY_HOST_TOKEN`,
`FAST_RELAY_CLIENT_TOKEN`, and `RUST_LOG`. See
[`config.example.toml`](config.example.toml) for the complete commented list.

## High-availability deployment (stateless Directors + PostgreSQL)

Directors are fully stateless: all control-plane state (Cells, heartbeat state,
endpoint routes, monotonic `route_epochs`, leases, revocations) lives in
PostgreSQL, and all Directors share one ES256 signing key. Run two or more
Directors behind a single load balancer URL; no leader election, Director-to-
Director sync, or multi-Director list is needed by Cells, Hosts, or clients.

```mermaid
flowchart LR
    Host[HostAgent HA] -->|POST /v1/assign| LB[Load balancer URL]
    Client[Client / ClientDialer] -->|resolve, admin, JWKS| LB
    LB --> D1[Director 1<br/>stateless]
    LB --> D2[Director 2<br/>stateless]
    D1 --> PG[(PostgreSQL<br/>authoritative store)]
    D2 --> PG
    C1[Cell 1] -->|heartbeat + JWKS + lease verify| LB
    C2[Cell 2] -->|heartbeat + JWKS + lease verify| LB
    Host -->|WS Control assigned Cell| C1
    Host -.->|automatic migration| C2
    Client -->|WS splice| C1
    Client -.->|new resolve| C2
```

Key behaviors:

- **Store selection**: `--database-url` (or `FAST_RELAY_DATABASE_URL`) starting
  with `postgres://`/`postgresql://` opens `PostgresStore`; `sqlite://<path>` or
  unset keeps the local SQLite file. PostgreSQL deployments **must** provide an
  explicit signing key (`--signing-key-path`/`FAST_RELAY_SIGNING_KEY_PATH` or
  `--signing-key-pem`/`FAST_RELAY_SIGNING_KEY_PEM`) and fail startup with a
  configuration error before opening the store instead of generating a local
  per-node key; SQLite/combined keeps the dev auto-generation behavior.
  PostgreSQL migrations run at startup under `pg_advisory_lock`, so concurrent
  Director startup is safe. Tune the pool with
  `--database-max-connections`/`database_max_connections` (default `32`,
  `4..=256`) and
  `--database-acquire-timeout-ms`/`database_acquire_timeout_ms` (default
  `10000` ms; env names `FAST_RELAY_DATABASE_MAX_CONNECTIONS` /
  `FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`). Eligible sticky resolves/assigns
  use a lock-free read-only `routes JOIN cells` fast path; missing or stale
  routes enter a transaction with deterministic lock ordering (Cell row,
  endpoint advisory lock, route row) using `FOR UPDATE`/`FOR UPDATE SKIP
  LOCKED`. Lease creation is a single conditional `INSERT ... SELECT` that
  verifies the current route/cell/epoch and healthy/ready/non-draining state;
  concurrent route movement returns `StaleRoute`, is retried once, then reports
  `409 epoch_stale`. Candidate selection excludes full Cells and orders by
  `active_splices / capacity` ascending, then `active_splices` and `cell_id`.
- **Shared signing key**: every Director gets the same PKCS#8 key via
  `--signing-key-path`/`FAST_RELAY_SIGNING_KEY_PATH` or
  `FAST_RELAY_SIGNING_KEY_PEM`. All Directors therefore publish identical
  `/v1/jwks.json` documents with the same active `kid`. Rotate in two steps:
  1) deploy the new active key to every Director while keeping the previous
  active key in the verification set via repeatable `--verify-key-path` or
  `FAST_RELAY_VERIFY_KEYS_PEM`; 2) wait until Cells have refreshed JWKS and all
  tokens/leases signed by the old key have expired, then remove the old verify
  key. Cells cache the full multi-key map and refresh in the background on
  every heartbeat (`warm_up`) even when currently ready; the refresh threshold
  is `min(jwks_refresh_interval_ms, jwks_max_stale_ms / 2)`. Successful fetches
  without a requested `kid` fail closed immediately for that token (and
  unknown-`kid` refresh storms are throttled by
  `--jwks-fetch-retry-after-ms`); empty or invalid JWKS payloads are treated as
  failed refreshes, never as an empty successful key set. Only fetch failures
  (network/5xx/invalid payload) fall back to cached keys inside
  `--jwks-max-stale-ms` (default 30 minutes); beyond that the verifier is not
  ready (`503 jwks_unavailable`). Refresh-failure warnings are throttled to at
  most one WARN per `--jwks-fetch-retry-after-ms` window (others log at DEBUG)
  and counted in `fast_relay_jwks_refresh_failures`.
- **Dynamic Host assignment**: `POST /v1/assign` (host-authenticated) picks the
  healthy, ready, non-draining, non-full Cell with the lowest load ratio
  (`active_splices / capacity`), transactionally updates the sticky route, bumps
  `route_epoch` when the Cell changes, and returns `{cell_id, cell_ws_url,
  route_epoch, expires_at_unix_ms, token}` where `token` is a short-lived
  `HostControl` ticket bound to Cell, endpoint, and epoch. `fast-relay expose
  --director-url <lb-url>` (or global `--director`) enables HA mode:
  `HostAgent` calls `/v1/assign` on startup and reconnects, and automatically
  migrates when its Cell drains or fails. `expose --cell <ws-url>` remains
  available as the direct compatibility mode.
- **Strict epoch fencing**: `HostControl` and `LeaseSplice` claims carry
  `route_epoch`. Cells validate host assignments and leases against the Director,
  and `POST /v1/internal/leases/verify` requires the presented epoch to equal
  both the current route epoch and the lease epoch. Behind or ahead epochs return
  `409` with `error: "epoch_stale"` and increment
  `fast_relay_epoch_fencing_rejections_total{role=...}`.
- **Persist-first drain/undrain**: `drain` persists the draining flag and an
  absolute `drain_deadline_ms` in PostgreSQL first, then pushes the Cell with
  retries; a failed push never loses the authoritative state. When
  `deadline_ms` is omitted, `--drain-default-deadline-ms`/
  `drain_default_deadline_ms` (default `30000`, env
  `FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS`) applies and requested deadlines are
  capped at configurable `drain_max_deadline_ms` (default 24 hours, maximum 7
  days); `0` forces an immediate close. Heartbeats report `cell_incarnation`,
  `ready`, load, and `active_lease_ids`; the ack returns the authoritative
  `draining` and `drain_deadline_ms`, which Cells apply idempotently and use to
  self-heal a persisted deadline after restart or missed push (administrator
  status and drain responses expose the active-splice view).
  Drain timers carry a generation/cancellation token, so `undrain` immediately
  cancels the old timer and a later drain replaces the previous deadline
  (only the latest deadline fires). `POST /v1/admin/cells/{cell_id}/undrain`
  (CLI `fast-relay cell undrain <cell-id>`) returns a drained Cell to service.
  Active status now includes `CellView.drain_deadline_ms`,
  `CellView.active_lease_ids`, `LeaseView.active_splices`, and
  `DrainResponse.active_splices`/`active_leases`/`stale_leases` (with
  `active_lease_ids` in heartbeat requests).
- **Readiness**: `GET /readyz` is public like `/healthz`. Director/Combined
  probes `store.ping()` through a shared TTL cache (`readyz_cache_ttl_ms`,
  default 500 ms) with
  singleflight so positive and negative results are shared and hostile probes
  cannot amplify DB pool usage; failures return `503 dependency_unavailable`.
  Probe-failure warnings are throttled. Cell returns `503 cell_draining` while
  draining and `503 jwks_unavailable` until a usable JWKS cache exists.
- **Client IPs, limiter exemptions, and proxies**: global and per-IP rate
  limiting exempts `/healthz`, `/readyz`, `/metrics`, `/v1/cells/heartbeat`,
  `/v1/internal/*`, `/v1/jwks.json`, `/ui`, `/ui/*`, and `/`. Per-IP buckets use
  the real TCP peer by default and ignore `X-Forwarded-For` from untrusted
  peers. Configure repeatable/comma-separated `--trusted-proxy` (IP or CIDR;
  `FAST_RELAY_TRUSTED_PROXIES`, TOML `trusted_proxies` with `trusted_proxy`
  alias) to trust proxy hops: XFF is walked right-to-left skipping trusted
  proxies, taking the first valid non-trusted address; malformed XFF falls back
  to the peer address.

Minimal HA topology (using an external TCP/HTTP load balancer in front of both
Directors on the same logical URL `RELAY_URL`, for example `http://relay-lb:9000`):

```sh
export DATABASE_URL="postgres://relay:change-me@postgres:5432/fast_relay"
export INTERNAL_SECRET="$(openssl rand -hex 32)"
export SHARED_KEY=/etc/fast-relay/signing-key.pem

# Two stateless Directors sharing PostgreSQL and the signing key.
fast-relay --data-dir director1 serve --role director --listen 0.0.0.0:9001 \
  --database-url "$DATABASE_URL" --signing-key-path "$SHARED_KEY" \
  --internal-secret "$INTERNAL_SECRET"
fast-relay --data-dir director2 serve --role director --listen 0.0.0.0:9002 \
  --database-url "$DATABASE_URL" --signing-key-path "$SHARED_KEY" \
  --internal-secret "$INTERNAL_SECRET"

# Cells point at the single Director load-balancer URL.
fast-relay --data-dir cell1 serve --role cell --cell-id cell-1 \
  --listen 0.0.0.0:9101 --director-url "$RELAY_URL" \
  --internal-secret "$INTERNAL_SECRET"
fast-relay --data-dir cell2 serve --role cell --cell-id cell-2 \
  --listen 0.0.0.0:9102 --director-url "$RELAY_URL" \
  --internal-secret "$INTERNAL_SECRET"

# Hosts in HA mode automatically obtain and migrate Cell assignments.
fast-relay expose --endpoint echo@dev --target 127.0.0.1:8080 \
  --director-url "$RELAY_URL" --token "$HOST_TOKEN"
```

## CLI reference

| Command | Description |
| --- | --- |
| `fast-relay serve [--config file.toml]` | Start a `combined`, `director` or `cell` server using CLI > env > TOML > default config precedence; Ctrl-C shuts down gracefully. |
| `fast-relay config validate --config <file.toml>` | Load a TOML config (with `FAST_RELAY_*` env overlays) and run the same startup validation without binding sockets. |
| `fast-relay config example` | Print the complete reference configuration template (`config.example.toml`). |
| `fast-relay status` | `GET /v1/admin/status`; prints JSON (cells, routes, active leases, revocation counters). |
| `fast-relay revoke (--endpoint <id> \| --lease <id>) [--reason <text>]` | Revoke leases and kick in-flight splices in real time. |
| `fast-relay cell drain <cell-id> [--deadline-ms <ms>]` | Mark a Cell draining (persisted first, then best-effort Cell push); the deadline (or configured default grace, `0` for immediate) closes remaining splices. |
| `fast-relay cell undrain <cell-id>` | Return a draining Cell to service (persisted first, then best-effort Cell push). |
| `fast-relay token issue --scope client\|host\|admin [--endpoint <id>] [--subject <s>] [--ttl <secs>] [--signing-key-path <pem>] [--verify-key-path <pem>...]` | Mint an ES256 capability token from the shared signing key (or `<data-dir>/signing-key.pem`), optionally publishing historical verify keys. |
| `fast-relay expose --endpoint <id> --target <host:port> (--director-url <http-url> \| --cell <ws-url>) --token <host-token> [--max-streams <n>] [--identity-key <path>] [--ca-cert <pem>]` | Run a `HostAgent`: Control connection + E2EE splice host; serves both `mux_v1` and `raw` clients. `--director-url` enables HA assignment via `POST /v1/assign` with automatic Cell migration; `--cell` uses a direct Cell WebSocket URL. Persists the host Noise identity (default `<data-dir>/host-identity.key`) and prints its 64-character hex public key on stdout. |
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

PostgreSQL HA integration tests are gated by `FAST_RELAY_TEST_POSTGRES_URL` and
skip gracefully when unset; CI runs them in the `postgres-ha` job against a real
PostgreSQL 16 service. Example:

```sh
FAST_RELAY_TEST_POSTGRES_URL=postgres://postgres:postgres@localhost:5432/fast_relay_test \
  cargo test -p relay-core --test postgres_ha -- --nocapture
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
18. `director_ui` (`crates/relay-core/tests/director_ui.rs`): embedded `/ui`
    console assets are served with `/` redirecting to `/ui`, the formal fused
    console title/features are present, and the admin-only cross-Cell metrics
    proxy forwards Prometheus text (`401` unauthenticated, `404` unknown Cell).
19. `host_assign_failover` (`host_assign_failover.rs`): HA `HostAgent` obtains a
    Cell through `/v1/assign`, migrates when the active Cell drains, and
    migrates again when the next Cell goes down; routes carry bumped epochs and
    traffic succeeds on each new Cell.
20. `epoch_fencing` (`epoch_fencing.rs`): after a route moves from epoch 1 on
    Cell-1 to epoch 2 on Cell-2, the old lease presented on Cell-1 returns
    `409 epoch_stale` (Cell and Director metrics recorded) while the epoch-2
    lease works; behind/ahead epochs on internal verify also return 409.
21. `jwks_rotation_stale` (`jwks_rotation_stale.rs`): multi-key JWKS rotation with
    a real local JWKS server; unknown `kid` fails closed, 5xx within
    `max_stale` uses cached keys, beyond `max_stale` fails with
    `JwksUnavailable`/`is_ready=false`, and recovery removes old kids; a
    silent Cell calling only `warm_up()` stays ready beyond `max_stale`, and
    refresh failures emit bounded O(1) WARNs while incrementing
    `fast_relay_jwks_refresh_failures`.
22. `undrain_readyz` (`undrain_readyz.rs`): `/readyz` lifecycle for Director and
    Cell, drain persists and returns `503 cell_draining`, undrain restores
    readiness and real traffic idempotently.
23. `postgres_ha` (`postgres_ha.rs`, `FAST_RELAY_TEST_POSTGRES_URL`): real
    PostgreSQL 16 test with two stateless Directors sharing one key and DB,
    concurrent migrations (`pg_advisory_lock`), reaper mutex
    (`pg_try_advisory_xact_lock`), concurrent resolve/assign/heartbeat burst,
    invalid pool-size rejection, single-hotspot concurrent `resolve_route` +
    conditional `insert_lease` stress without lock timeout, LB failover after
    killing Director-1 with in-flight traffic and continued heartbeats,
    HostAgent migration after Cell loss, and revoke through the LB.
24. `rate_limit_control_plane` (`rate_limit_control_plane.rs`): exhausted global
    and per-IP buckets keep exempt control-plane/health/JWKS/UI paths available
    while `/v1/resolve` returns `429`; spoofed `X-Forwarded-For` from an
    untrusted peer is ignored; configured trusted-proxy XFF limits clients
    independently.
25. `drain_deadline` (`drain_deadline.rs`): persisted absolute deadline and
    active-state enrichment (`CellView.active_lease_ids`,
    `LeaseView.active_splices`, `DrainResponse` active/stale counts); undrain
    after ~100 ms cancels a 1000 ms timer so new splices survive past the old
    deadline; repeated drain fires only the latest deadline; configured default
    deadline applies when omitted.
26. `relay-core` unit tests: `/readyz` shared cache/singleflight for positive
    and negative ping results, trusted-proxy parsing and exemptions, drain
    deadline default/zero/clamp helpers, and PostgreSQL/HA startup rejecting a
    missing signing key with a configuration error before opening the store or
    creating `data_dir`.

`crates/relay-cli/tests/cli_admin_smoke.rs` and `cli_expose_dial_smoke.rs`
additionally execute the compiled `fast-relay` binary for `serve`,
`token issue`, `status`, `revoke`, `cell drain`, `expose`, and `dial`.

`crates/relay-proto/tests/generated_ts_drift.rs` verifies that checked-in
`web/src/generated/` files match `export_typescript`. Frontend changes should
pass `npm --prefix web run build`, and CI's `web` job rebuilds the console and
checks that checked-in `web/dist/` matches the source build.

## Protocol and API surface

- HTTP (Director): `POST /v1/cells/heartbeat`, `POST /v1/resolve`,
  `POST /v1/assign` (host-authenticated Cell assignment with `route_epoch`),
  `GET /v1/admin/status`, `POST /v1/admin/revoke`,
  `POST /v1/admin/cells/{cell_id}/drain`,
  `POST /v1/admin/cells/{cell_id}/undrain`,
  `GET /v1/admin/cells/{cell_id}/metrics` (admin-only Cell metrics proxy),
  `GET /v1/jwks.json`, `GET /healthz`, `GET /readyz`, `GET /metrics`,
  `POST /v1/internal/leases/verify` (internal secret; strict epoch check returns
  `409 epoch_stale`).
- Embedded Director console: `GET /` redirects to `/ui`; `GET /ui`,
  `GET /ui/assets/app.js`, and `GET /ui/assets/app.css` serve the built console.
- WebSocket (Cell): `GET /v1/control?endpoint=...` (host control),
  `GET /v1/splice?splice_id=...` (dialer), `GET /v1/splice/host?splice_id=...&endpoint=...`
  (host join), `POST /v1/internal/revoke`, `POST /v1/internal/drain`,
  `POST /v1/internal/undrain`, `GET /readyz`.
- Capability scopes: `client_connect` (resolve only), `host_control` (control,
  `/v1/assign`, and host splice registration only), `lease_splice` (single Cell
  splice, short TTL), `admin` (status/revoke/drain/undrain). Tokens are scope-
  and endpoint-bound; leases are additionally cell- and route-epoch-bound. Cells
  reject stale epochs with HTTP `409 epoch_stale`.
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
  (or an explicit shared `--signing-key-path`/`FAST_RELAY_SIGNING_KEY_PEM`)
  with owner-only permissions on Unix and should be protected like a root
  credential. PostgreSQL/HA deployments must provide an explicit shared signing
  key; startup fails with a configuration error before opening the store (and
  without creating `data_dir` for PG-only mode) rather than auto-generating a
  per-node key. SQLite/combined keeps dev auto-generation. The host Noise
  identity key is stored at `<data_dir>/host-identity.key` (override with
  `--identity-key`) with the same protection. `internal_secret` is required in
  separated roles to authenticate Director <-> Cell calls; `admin_secret` is
  an optional alternative to admin JWTs. Never reuse production secrets in
  examples or commit them.
- **Revocation and drain semantics**: revocation updates durable lease state and
  pushes an in-memory cancellation to affected Cells synchronously; reachable
  Cells kick matching active splices immediately (close codes 4001/4002). If a
  Cell is unreachable, its in-flight splices cannot be kicked remotely, but any
  new splice on that Cell fails the Director lease check for revoked leases once
  connectivity returns. Drain stops new splices immediately; remaining splices
  are closed after the effective deadline (`deadline_ms`, or the configured
  `--drain-default-deadline-ms`, default 30 s, capped at `drain_max_deadline_ms`,
  default 24 h and maximum 7 days, `0` immediate).
  The absolute deadline is persisted in the store and re-applied from
  heartbeat acks; `undrain` cancels the pending Cell timer so later splices
  survive, and a repeated drain replaces the old timer so only the latest
  deadline fires.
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
  `fast_relay_rate_limited_total{scope="ip|global"}`. `/healthz`, `/readyz`,
  `/metrics`, `/v1/cells/heartbeat`, `/v1/internal/*`, `/v1/jwks.json`, `/ui`,
  `/ui/*`, and `/` are exempt so health probes and control-plane traffic are
  never throttled. Per-IP buckets use the TCP peer address and ignore
  `X-Forwarded-For` unless the peer matches `--trusted-proxy`/`trusted_proxies`;
  with trusted proxies configured, XFF is walked right-to-left skipping trusted
  hops, taking the first valid non-trusted IP, with malformed XFF falling back to
  the peer. HTTP bodies are capped at 1 MiB by default
  (`--max-request-body-bytes`, `413` on overflow), requests time out after 30 s
  by default, Control WebSocket frames are limited to 64 KiB and splice frames
  to 32768+16 bytes, and idle host Control connections are closed after 75 s by
  default (`--control-idle-timeout-ms`) so lost hosts are cleaned up
  automatically. There is no distributed rate limiter or per-token rate
  limiting yet.
- **Observability**: `/healthz`, `/metrics` and `/v1/jwks.json` are unauthenticated.
  `/readyz` reuses a short shared TTL cache with singleflight around
  `store.ping()` (including negative results), so LB/hostile probe storms cannot
  exhaust PostgreSQL connections; probe-failure and JWKS refresh-failure WARN
  logs are throttled (`fast_relay_jwks_refresh_failures` counts every refresh
  failure). Expected readiness/health `503` responses are logged at DEBUG by the
  trace layer, while unexpected 5xx responses log ERROR. `/metrics` is rendered
  by `prometheus-client` with role labels (`role`) on counters, `scope` labels
  on rate-limit rejections, and a `fast_relay_resolve_duration_seconds`
  histogram; it contains counts/latencies only, no payloads or tokens. Restrict
  network access accordingly.
- **Storage**: SQLite (single-node/dev) or PostgreSQL (authoritative HA store)
  stores Cell records (including persisted `drain_deadline_ms` and
  `active_lease_ids`), heartbeat state, endpoints, sticky routes and monotonic
  route epochs, lease metadata (ids, endpoint, Cell, subject, timestamps,
  revocation timestamps) and revocation reasons; it does not store payloads or
  private application data. SQLite migration `0004` and PostgreSQL migration
  `0002` add drain deadline and active lease state. In multi-Director
  deployments, share `--signing-key-path`/`FAST_RELAY_SIGNING_KEY_PEM` securely
  across Directors and rotate in two steps (new active key plus old verify key,
  then remove old verify key after Cell refresh and token expiry) using
  `--verify-key-path`/`FAST_RELAY_VERIFY_KEYS_PEM`.

## License

Apache-2.0. See [LICENSE](LICENSE).
