English | [简体中文](./architecture.zh-CN.md)

# fast-relay architecture

This document describes the V1 MVP design: components, wire flows, data model,
state machines, and the security boundary. Code is the source of truth; file
references point at the implementation.

## 1. Roles and topology

`fast-relay` has two logical roles:

- **Director** (control plane): stateless active-active service behind one
  load-balancer URL in HA deployments; signs capability/lease tokens with the
  shared ES256 key, tracks Cells via heartbeats, computes sticky endpoint ->
  Cell routes, assigns Hosts (`POST /v1/assign`), exposes admin APIs (`status`,
  `revoke`, `drain`, `undrain`) and JWKS, and pushes revoke/drain/undrain
  notifications to Cells. All authoritative state lives in the store.
- **Cell** (data plane): terminates host Control WebSockets, receives dialer
  WebSocket splices, asks the Director to verify leases, enforces quotas, and
  blindly forwards encrypted frames between dialer and host. It also applies
  revoke/drain cancellations in real time.

A single process can run both roles (`--role combined`), or they can be deployed
separately (`--role director`, `--role cell`). In separated mode Cells
authenticate to the Director with a shared `internal_secret` and verify capability
tokens using the Director's JWKS. SQLite in `--data-dir` is the single-node/dev
store; multi-Director HA shares PostgreSQL via `--database-url` /
`FAST_RELAY_DATABASE_URL` (`postgres://`/`postgresql://`).

### Combined mode

```mermaid
flowchart LR
    subgraph Host network (zero inbound)
        Host[HostAgent] -->|outbound TCP target| Target[(Local TCP service)]
    end
    Client[Clients / ClientDialer] -->|HTTP resolve| Director
    Client -->|WS splice + E2EE records| Cell
    Host -->|outbound WS Control| Cell
    subgraph fast-relay combined process
        Director[Director API<br/>jwks, resolve, admin]
        Cell[Cell<br/>control, splice relay, quota]
        Store[(SQLite<br/>cells, routes, leases, revocations)]
        Director <--> Store
        Director -->|internal HTTP push<br/>revoke / drain| Cell
        Cell -->|internal lease verify| Director
    end
```

### Separated mode

```mermaid
flowchart LR
    Host[HostAgent] -->|WS Control + host splice| C1[Cell 1]
    Host -.->|also registered on| C2[Cell 2]
    Client[ClientDialer] -->|POST /v1/resolve| D[Director]
    Client -->|WS splice| C2
    D -->|internal HTTP revoke/drain| C1
    D -->|internal HTTP revoke/drain| C2
    C1 -->|HTTP heartbeat| D
    C2 -->|HTTP heartbeat| D
    C1 -->|POST /v1/internal/leases/verify| D
    C2 -->|POST /v1/internal/leases/verify| D
    D --- Store[(SQLite)]
```
### Active-active HA topology (stateless Directors + PostgreSQL)

```mermaid
flowchart LR
    Host[HostAgent HA] -->|POST /v1/assign| LB[Load balancer URL]
    Host -->|WS Control assigned Cell| C1[Cell 1]
    Host -.->|automatic migration| C2[Cell 2]
    Client[ClientDialer] -->|resolve / admin / JWKS| LB
    Client -->|WS splice| C1
    Client -.->|new resolve| C2
    LB --> D1[Director 1<br/>stateless]
    LB --> D2[Director 2<br/>stateless]
    D1 <--> PG[(PostgreSQL<br/>authoritative store)]
    D2 <--> PG
    C1 -->|heartbeat / JWKS / lease verify| LB
    C2 -->|heartbeat / JWKS / lease verify| LB
```

No leader election or Director-to-Director sync exists. Cells, Hosts, and clients
are configured with a single load-balanced Director URL; any healthy Director
can serve any request because Cells, heartbeat health/load, endpoints, routes,
monotonic `route_epochs`, leases, and revocations all live in PostgreSQL. Every
Director uses the same shared signing key (`--signing-key-path` /
`FAST_RELAY_SIGNING_KEY_PATH` or `FAST_RELAY_SIGNING_KEY_PEM`), so
`/v1/jwks.json` is identical regardless of which Director answers. Rotate keys in
two steps: deploy the new active key on every Director while keeping the
previous key in the verification set via repeatable `--verify-key-path` /
`FAST_RELAY_VERIFY_KEYS_PEM`, then remove the old verification key only after
Cells refresh JWKS and all tokens/leases signed by the old key expire.
PostgreSQL/HA roles require an explicit shared signing key and fail startup
before connecting to the store if it is missing.

HA-specific behavior:

- **PostgreSQL store**: binary/TOML/CLI select `PostgresStore` for
  `postgres://`/`postgresql://`, otherwise `SqliteStore` (`sqlite://` or local
  `--data-dir`). PostgreSQL migrations are embedded from
  `crates/relay-store/migrations_postgres/` and run at startup under
  `pg_advisory_lock`, serializing concurrent Director starts. Pool size and
  acquire timeout are configurable via `--database-max-connections` /
  `database_max_connections` (default 32, range 4..=256) and
  `--database-acquire-timeout-ms` / `database_acquire_timeout_ms` (default
  10000 ms), with env equivalents. Eligible sticky resolve/assign reads use a
  lock-free read-only `routes JOIN cells` fast path; missing or stale routes
  enter a transaction with deterministic lock ordering (Cell row, endpoint
  advisory lock, route row) using `FOR UPDATE`/`FOR UPDATE SKIP LOCKED`. Lease
  creation is a single conditional `INSERT ... SELECT FROM routes JOIN cells`
  checking route/cell/epoch and healthy/ready/non-draining; `rows_affected == 0`
  returns `StaleRoute`, which Director resolve/assign retries once and then
  surfaces as `409 epoch_stale`. Candidate selection excludes full Cells and
  orders by `active_splices / capacity`, then `active_splices` and `cell_id`.
- **Dynamic Host assignment**: `POST /v1/assign` (host-authenticated) chooses the
  healthy, ready, non-draining, non-full Cell with lowest load ratio
  (`active_splices / capacity`), transactionally writes the sticky route, bumps
  `route_epoch` when the Cell changes, and returns `{cell_id, cell_ws_url,
  route_epoch, expires_at_unix_ms, token}` where the token is a short-lived
  `host_control` ticket bound to `cell_id`, `endpoint_id`, and `route_epoch`. A
  `HostAgent` started with `--director-url` (or global `--director`) calls
  `/v1/assign` on startup/reconnect and migrates automatically when its Cell
  drains or fails; `expose --cell <ws-url>` keeps the legacy direct Cell mode.
- **Epoch fencing**: `host_control` assignment tickets, `lease_splice` tokens,
  and `POST /v1/internal/leases/verify` carry `route_epoch`. Director verify
  requires equality with the current route epoch and the lease epoch; stale or
  ahead epochs return HTTP `409` with `error: "epoch_stale"` and increment
  `fast_relay_epoch_fencing_rejections_total{role=...}`. Cells also validate the
  epoch of incoming assignments and leases before accepting them.
- **Persist-first control plane**: drain/undrain/revoke persist authoritative
  state in PostgreSQL first and then push Cells with retries. Heartbeats report
  `cell_incarnation`, `ready`, load, and `active_lease_ids`; the ack returns the
  persisted `draining` and absolute `drain_deadline_ms` for idempotent Cell sync
  (admin status and drain responses expose active splice/lease enrichment), so
  a failed push or Director failure never loses drain/revoke state. Drain timers carry generation/cancellation state so
  undrain cancels pending timers and a repeated drain only fires the latest
  deadline; persisted deadlines self-heal after Cell restart.
- **Readiness**: `GET /readyz` returns `503 dependency_unavailable` when
  Director/Combined `store.ping()` fails; a Cell returns `503 cell_draining`
  while draining and `503 jwks_unavailable` until its JWKS cache is usable.
  `store.ping()` sits behind a short shared TTL cache (~500 ms) with
  singleflight for both positive and negative results, and probe-failure logs
  are throttled, so LB or hostile probe storms cannot amplify DB pool usage.
- **Rate-limit exemptions and trusted proxies**: `/healthz`, `/readyz`,
  `/metrics`, `/v1/cells/heartbeat`, `/v1/internal/*`, `/v1/jwks.json`, `/ui`,
  `/ui/*`, and `/` are exempt from global/per-IP limits. Per-IP buckets use the
  real TCP peer and ignore `X-Forwarded-For` from untrusted peers; trusted
  `--trusted-proxy`/`trusted_proxies` hops enable right-to-left XFF parsing
  that skips trusted hops and takes the first valid non-trusted address
  (malformed XFF falls back to the peer).

## 2. Crate map

| Crate | Key modules | Notes |
| --- | --- | --- |
| `relay-proto` | `protocol.rs`, `claims.rs`, `e2ee.rs`, `mux.rs`, `ids.rs`, `hex.rs`, `ts_export.rs` | Pure data types, validation, constants, handshake mode and binary mux frame codec; `ts-rs` v11 TypeScript export with generated headers and `index.ts`; no async runtime or storage. |
| `relay-store` | `lib.rs` (`RelayStore` trait), `sqlite.rs`, `postgres.rs`, `models.rs`, `migrations/`, `migrations_postgres/` | Object-safe async trait using boxed futures; `SqliteStore` and `PostgresStore` via `sqlx`, both with embedded versioned migrations (`sqlx::migrate!`, including drain deadline/active-lease migrations). PostgreSQL adds advisory-locked migrations, configurable pool/acquire timeout, lock-free sticky route fast path, conditional lease `INSERT ... SELECT` with `StaleRoute`, row locks, `FOR UPDATE SKIP LOCKED`, and try-lock reapers; includes `get_route`, `assign_route`, `ping`, and monotonic `route_epochs`. |
| `relay-core` | `config.rs`, `auth.rs`, `director.rs`, `cell.rs`, `server.rs`, `metrics.rs`, `rate_limit.rs`, `tls.rs`, `error.rs`, `ui.rs` | `start_combined`/`start_director`/`start_cell` return a `RunningServer` with bound address, state handles, traffic snapshot and graceful cancellation/task-tracked shutdown; rate limit with exemptions/trusted-proxy XFF, HTTP limits/trace classification, metrics, native TLS, embedded Director console routes (`ui.rs`), `/v1/assign`, cached/singleflight `/readyz`, persist-first drain/undrain pushes with persisted deadlines and cancellable Cell timers, multi-key JWKS warming/rotation/stale-if-error cache, epoch fencing, and the admin cross-Cell metrics proxy live here. |
| `relay-sdk` | `e2ee.rs`, `transport.rs`, `mux.rs`, `mux_tunnel.rs`, `host.rs`, `client.rs` | Host agent (including HA `/v1/assign` assignment/migration and direct `cell_ws_url` compatibility), client dialer, mux session/streams/tunnel, Noise XX (`snow`) E2EE session/record layer with persistent host identity/pinning, `backon` reconnect/retry, WebSocket TLS/custom-CA setup. Does not depend on `relay-core`. |
| `relay-cli` | `src/main.rs` | `clap` CLI, TOML config loading, admin HTTP helper, HA `--director-url`/key/database-pool/trusted-proxy/drain-deadline/JWKS flags, `cell undrain`, `expose`/`dial` processes, and `generate-ts` TypeScript export. |

Dependency direction: `relay-proto` <- `relay-store` <- `relay-core` <- `relay-cli`;
`relay-sdk` depends on `relay-proto` only, and `relay-core` uses `relay-sdk` in
tests (dev-dependency), keeping the core server independent from SDK clients.

## 3. Capability and permission model

Tokens are ES256 JWTs (`iss = "fast-relay"`) signed by the Director authority.
Claims include `sub`, `iat`, `exp` (seconds), `jti`, `scope`, optional `endpoint`,
optional `cell_id`, and optional `route_epoch` (present on `host_control`
assignment tickets and `lease_splice` tokens).

| Scope | Issued to | Accepted by | Constraints |
| --- | --- | --- | --- |
| `client_connect` | Client / dialer | `POST /v1/resolve` | Must be bound to the requested endpoint. |
| `host_control` | Host agent / Director `/v1/assign` ticket | Control WS, `/v1/assign`, `/v1/splice/host` | Must be bound to the Control/splice endpoint. HA assignment tickets are short-lived and additionally bound to `cell_id` + `route_epoch`; legacy direct host tokens remain accepted for compatibility. |
| `lease_splice` | Director `/v1/resolve` only | Cell `/v1/splice` | Short TTL (default 30 s), `jti = lease_id`, endpoint-bound, cell-bound, route-epoch-bound. Not accepted by resolve/control/admin. |
| `admin` | Operator | `/v1/admin/status`, `/v1/admin/revoke`, `/v1/admin/cells/{id}/drain`, `/v1/admin/cells/{id}/undrain` | Or `x-fast-relay-admin-secret` header when configured. |

Every token is checked for algorithm (ES256), issuer, expiry and signature. Cells
in combined mode verify locally with the in-process authority; standalone Cells
fetch and cache `/v1/jwks.json` from the Director (`JwksVerifier`). The verifier
caches the full multi-key map (`HashMap<kid, DecodingKey>`) and refreshes
singleflight under `fetch_lock`; Cell heartbeats call `warm_up()` regardless of
current readiness, and the refresh threshold is
`min(jwks_refresh_interval_ms, jwks_max_stale_ms / 2)`. A successful JWKS fetch
that omits the requested `kid` fails closed immediately (unknown-`kid` refresh
storms are throttled by `jwks_fetch_retry_after_ms`); empty or invalid JWKS
payloads are treated as failed refreshes, never as a successful empty key set.
Only fetch failures (network/5xx/invalid payload) may fall back to cached public
keys inside a bounded `jwks_max_stale_ms` window (default 30 minutes) subject to
a `jwks_fetch_retry_after_ms` cooldown (default 30 seconds). Beyond `max_stale`
the verifier is not ready and rejects tokens until a refresh succeeds. Refresh
failures emit at most one WARN per `jwks_fetch_retry_after_ms` window (others
log at DEBUG) and increment `fast_relay_jwks_refresh_failures`; the same metric
tracks stale fallbacks. Key rotation is two-step: deploy the new active key
while retaining the old active key in `--verify-key-path` /
`FAST_RELAY_VERIFY_KEYS_PEM`, then remove the old verification key after Cells
refresh and old tokens/leases expire. Wrong scope returns `403`,
expired/invalid signatures `401`, endpoint/cell mismatch `403`, and Cell
validates assignment/lease epochs against the Director, returning `409
epoch_stale` for stale epochs and recording the fencing metric.

Leases are persisted in the `leases` table (`lease_id`, endpoint, cell, subject,
routing epoch, issue/expiry timestamps, optional revocation timestamp). Before
creating a splice the Cell calls `POST /v1/internal/leases/verify` on the
Director, which rejects revoked, expired, endpoint-mismatched, cell-mismatched
or epoch-mismatched leases. The verify request carries `route_epoch`; the
Director requires it to equal both the lease epoch and the current route epoch
and returns HTTP `409` `{"error":"epoch_stale"}` for behind/ahead epochs while
recording `fast_relay_epoch_fencing_rejections_total{role=...}`. This makes
revocation and routing fences durable even after a Cell or Director restart,
while synchronous pushes handle real-time kicking of in-flight splices.

## 4. Control plane flows

### 4.1 Host registration (Control WebSocket)

```mermaid
sequenceDiagram
    participant H as HostAgent
    participant C as Cell
    H->>C: GET /v1/control?endpoint=echo@dev (Bearer host_control token)
    C->>C: verify token, scope, endpoint; reject if draining
    H->>C: Text JSON ControlMessage::Hello{protocol_version, endpoint_id}
    C->>C: register endpoint (new connection supersedes old one)
    C-->>H: Text JSON ControlMessage::HelloAck{cell_id, endpoint_id, heartbeat_interval_ms}
    loop keepalive
        H->>C: WebSocket Ping / Pong
        C->>C: idle timeout closes silent Control session (1000 control_idle_timeout)
    end
    C-->>H: Text JSON ControlMessage::OpenSplice{splice_id, endpoint_id, lease_id, expires_at_unix_ms}
    C-->>H: Text JSON ControlMessage::Revoke{...} (on admin revoke)
```

The Cell enforces `control_idle_timeout_ms` (default 75 s): it pings every half
interval and closes a silent Control WebSocket with code `1000` and reason
`control_idle_timeout`. Closing unregisters the endpoint, syncs routes, and
cancels matching active splices with `HostGone` (`4404`). Control frames use
`MAX_CONTROL_FRAME_BYTES` (64 KiB) as the WebSocket message/frame limit.
`HostAgent` sends keepalive pings and, on an unexpected disconnect, reconnects
with `backon` exponential backoff and jitter (default 100 ms to 2 s), then
repeats `Hello`/`HelloAck` so the endpoint is registered again before serving
new splices. Cancellation and permanent authentication failures (HTTP `401`/
`403`, close `4401`/`4403`) stop reconnecting.

In combined mode endpoint registration synchronizes routes immediately through
`sync_routes_if_shared`; a `tokio::sync::Mutex` (`CellState::route_sync`)
serializes endpoint snapshots with route syncs so a stale heartbeat can never
remove a freshly registered route. In separated mode the Cell reports its
current endpoint list in periodic HTTP heartbeats, and the Director's
`upsert_cell_heartbeat` updates `cell_endpoints` and routes transactionally.

### 4.2 Heartbeats and unhealthy Cells

- Combined mode: an in-process loop calls `store.upsert_cell_heartbeat` with the
  local Cell's endpoints, active splice count, `cell_incarnation`, `ready`,
  draining flag, and `active_lease_ids`.
- Separated mode: each Cell `POST /v1/cells/heartbeat` with the internal secret
  and its `cell_incarnation`, endpoint list, active splices, capacity, `ready`
  state, and `active_lease_ids`. The Director stores health/load/active lease
  ids and returns `HeartbeatResponse{draining, drain_deadline_ms}` with the
  authoritative persisted drain state, so drain/undrain/deadline state survives
  a failed push and any Director instance serves the same answer. A Cell
  incarnation change resets stale health state; route sync uses the heartbeat's
  real `healthy_after` freshness cutoff so an old Cell cannot overwrite newer
  routes.
- A Director reaper loop calls `reap_unhealthy_cells` on an interval; Cells with
  `last_heartbeat_ms < now - cell_timeout_ms` are marked unhealthy and their
  routes are removed. `resolve` also checks `last_heartbeat_ms >= now - timeout`.
  On PostgreSQL, background reapers and lease cleanup guard themselves with
  `pg_try_advisory_xact_lock`, so only one Director reaps at a time without
  blocking request paths.
- Routing is sticky: `sync_cell_routes` keeps the existing primary while it is
  healthy, ready, and not draining, and switches when the primary is
  ineligible. Route epochs come from the monotonic `route_epochs` table and are
  incremented on every Cell switch even if route rows are later deleted.
  Eligible existing routes are served by a lock-free read-only
  `routes JOIN cells` fast path without a transaction or row lock; only
  missing/stale routes enter the locked fallback. Fallback selection excludes
  full Cells and picks the healthy, ready, non-draining Cell advertising the
  endpoint ordered by `active_splices / capacity` ascending, then
  `active_splices`, then `cell_id`; `assign_route` uses the same eligibility and
  ordering for dynamic Host assignment. Lease insert is conditional on the
  current route/cell/epoch and Cell state; `StaleRoute` triggers one retry and
  then `409 epoch_stale`.

### 4.3 Resolve and lease issuance

```mermaid
sequenceDiagram
    participant D as ClientDialer
    participant Dir as Director
    participant C as Cell
    participant H as HostAgent
    D->>Dir: POST /v1/resolve {endpoint_id} (Bearer client_connect)
    Dir->>Dir: verify token/scope/endpoint; choose route/cell; read route_epoch; insert lease
    Dir-->>D: ResolveResponse{cell_id, cell_url, lease_id, lease_token, expires_at, epoch}
    D->>C: WS /v1/splice?splice_id=<client-chosen> (Bearer lease_token)
    C->>Dir: POST /v1/internal/leases/verify {lease_id, endpoint_id, cell_id, route_epoch}
    Dir-->>C: {valid: true} or 409 epoch_stale
    C->>C: check epoch, draining, endpoint online, quota & capacity; create pending splice
    C-->>H: Control OpenSplice{splice_id, endpoint_id, lease_id, expires_at}
    H->>C: WS /v1/splice/host?splice_id=...&endpoint=... (Bearer host_control)
    C->>C: join pending splice -> active; proxy frames
```

The dialer chooses the `splice_id` (`splice_<random>`) and passes it as a query
parameter so both sides can bind the E2EE handshake to the same splice without
the Cell needing to inject anything into the encrypted stream. If a custom
client omits `splice_id`, the Cell generates one; the SDK always supplies it.
Duplicate active splice ids are rejected with `409 splice_exists`.

`/v1/resolve` returns `404 endpoint_offline` when no healthy, non-draining Cell
currently advertises the endpoint. The returned lease token and `ResolveResponse`
carry the current `route_epoch`; Cells validate it on accept and Director verify
rejects any request whose epoch differs from both the lease and current route
epoch with `409 epoch_stale`. The rejected request also increments
`fast_relay_epoch_fencing_rejections_total{role=...}`. Quota/capacity is enforced at splice creation
on the Cell: per-endpoint `max_splices_per_endpoint` and Cell-wide `capacity`
both return `429` (`quota_exceeded` / `capacity_exceeded`) before any host
`OpenSplice` is emitted. Pending splices count toward both.

### 4.4 Dynamic Host assignment and HA failover

```mermaid
sequenceDiagram
    participant H as HostAgent (HA mode)
    participant Dir as Director (any instance)
    participant PG as PostgreSQL
    participant C1 as Cell 1
    participant C2 as Cell 2
    H->>Dir: POST /v1/assign {endpoint_id} (Bearer host_control token)
    Dir->>PG: transaction: choose healthy/ready/non-draining/lowest-load Cell, upsert route, bump route_epoch if changed, insert ticket lease
    Dir-->>H: AssignResponse{cell_id, cell_ws_url, route_epoch, expires_at_unix_ms, token}
    H->>C1: WS /v1/control (assignment ticket bound to cell_id + route_epoch)
    C1->>Dir: verify assignment epoch/ticket as needed
    C1-->>H: HelloAck
    Note over C1: drain or failure -> Control closes / route becomes ineligible
    H->>Dir: POST /v1/assign {endpoint_id}
    Dir->>PG: route moves to Cell 2; route_epoch bumped to N+1
    Dir-->>H: AssignResponse{cell_id: cell-2, route_epoch: N+1, token}
    H->>C2: WS /v1/control (epoch N+1)
    Note over C1: old epoch N splice/lease presented to Cell 1
    C1->>Dir: POST /v1/internal/leases/verify {route_epoch: N}
    Dir-->>C1: 409 {"error":"epoch_stale"}
```

- `POST /v1/assign` is host-authenticated (`host_control` token bound to the
  endpoint) and stateless from the Director's perspective: the transaction
  reads/writes PostgreSQL only. It excludes unhealthy, not-ready, draining, and
  full Cells and picks the lowest load ratio (`active_splices / capacity`, ties
  broken deterministically). The returned `HostControl` ticket is a short-lived
  JWT carrying `cell_id`, `endpoint_id`, and `route_epoch`.
- `HostAgent` in HA mode (`director_url`, including CLI `expose --director-url`
  or global `--director`) calls `/v1/assign` on startup and on every reconnect.
  When the assigned Cell drains (Control closes with `4002`) or fails, the
  lifecycle asks for a fresh assignment and reconnects to the new Cell; the
  original host token remains the base credential. `HostHandle::current_cell_id()`
  reflects the active assigned Cell while `cell_id()` preserves the startup
  registration identity. Direct `cell_ws_url` mode remains supported and
  reconnects to the same Cell with backoff.
- Strict fencing: Cells validate `route_epoch` on assignment acceptance and on
  lease verification. An old epoch-1 lease sent to Cell-1 after the route moved
  to Cell-2 at epoch 2 receives `409 epoch_stale` from Director verify and Cell
  increments its fencing rejection metric; the new epoch-2 lease on Cell-2
  succeeds. Cells also report `cell_incarnation`, `ready`, and load in
  heartbeats so a restarted Cell cannot inherit stale draining/health state.
- Because Directors hold no local control state, an LB can route any request to
  any live Director; killing one Director only drops in-flight connections that
  the LB/client retries, while heartbeats, `/v1/assign`, `resolve`, `revoke`, and
  `drain` continue on the surviving instance using the same PostgreSQL rows and
  signing key.

## 5. Data plane and E2EE

### 5.1 Splice lifecycle

States on a Cell:

1. **Pending**: inserted into `pending` and `active` maps after lease
   verification, quota check and `OpenSplice` dispatch to the host Control
   channel.
2. **Active**: host joins `/v1/splice/host`; the Cell pairs the two WebSockets
   and starts two forwarding halves. The Cell records every forwarded binary
   frame in `TrafficObserver` and increments byte/splice metrics.
3. **Closed**: either side closes, a forwarding error occurs, the host join
   timeout expires (`4408 host_timeout`), the host never joins/endpoint goes
   offline (`4404`), or a cancellation is applied.

Cancellation signals use a per-splice `Arc<SpliceSignal>` (wrapping a
`CancellationToken` from `tokio-util` and the chosen `SpliceCancel` reason);
active proxy tasks are registered in a `TaskTracker`:

| Cancellation | Trigger | Close code sent to both peers |
| --- | --- | --- |
| `Revoked` | Admin revoke pushed to Cell via `/v1/internal/revoke` or matched in `cancel_matching` | `4001` |
| `Drained` | Drain deadline elapsed on Cell, or heartbeat-ack draining cancels on demand | `4002` |
| `HostGone` | Host Control connection unregisters endpoint | `4404` |

Forwarding halves select on the cancellation token, the peer stop token and
incoming frames. On exit each half sends a WebSocket Close frame with the chosen
code and closes its sink; the other half is signalled via `stop.cancel()` so both
directions terminate promptly. Cleanup removes the splice from `active` and
`pending`, releasing quota.

Only binary frames are relayed. Text frames on a splice WebSocket are a protocol
error (`4400`). The Cell never parses or decrypts binary splice frames.

### 5.2 E2EE handshake and record layer

Implemented in `crates/relay-proto/src/e2ee.rs`,
`crates/relay-sdk/src/e2ee.rs` and `transport.rs` using `snow` Noise XX
(`Noise_XX_25519_ChaChaPoly_SHA256`).

1. Both sides construct the same Noise prologue from the splice metadata:
   `handshake_prologue(splice_id, mode)` is
   `"fast-relay-noise-xx-v" || version(1 byte) || mode_tag(1 byte) ||
   u16_be(len(splice_id)) || splice_id`, where `mode_tag` is `0x00` for `raw`
   and `0x01` for `mux_v1`. Every handshake message authenticates an identical
   metadata payload (`"fast-relay-handshake-v" || version || mode_tag ||
   len+splice_id`).
2. The dialer starts a Noise XX initiator with an ephemeral X25519 key pair and
   sends message 1 in binary WS frame `HandshakeFrame::ClientHello{version: 1,
   splice_id, public_key: hex(noise_msg1), mode}`. The host validates the frame
   version, `splice_id`, and `mode`, runs Noise XX responder with its static
   host identity (`HostIdentity`, a persistent X25519 key pair; CLI default
   `<data_dir>/host-identity.key`, owner-only Unix permissions, overridable via
   `--identity-key`), and replies with `HandshakeFrame::ServerHello` carrying
   message 2. The dialer validates `ServerHello`, extracts the host static key
   learned by Noise XX, checks `HostIdentityPin` (`Pinned([u8; 32])` or
   `Unpinned`; `Pinned` mismatch returns `SdkError::HostKeyMismatch`), then sends
   message 3 in `HandshakeFrame::ClientFinish`. The host validates `ClientFinish`
   and both sides enter `snow::TransportState`.
3. `HandshakeFrame` JSON is carried in binary WebSocket frames before transport
   records begin. A missing `mode` field decodes as legacy `raw`; a mode or
   `splice_id` mismatch fails the handshake rather than silently downgrading.
   Because version, mode, and splice id are in both the prologue and the
   authenticated Noise payload, they cannot be swapped by a relay Cell.
4. `RecordSender::seal` / `RecordReceiver::open` wrap the shared
   `snow::TransportState` (protected by a mutex) and enforce one Noise message
   per splice binary frame. `SecureStream::send` splits plaintext into chunks of
   at most `MAX_PLAINTEXT_CHUNK_BYTES` (32 KiB), sealing one record per chunk;
   `recv` returns decrypted chunks until a clean close (`Ok(None)`) or an
   abnormal close (`Err(Closed{code, reason})`). Splice frames are capped at
   `MAX_SPLICE_FRAME_BYTES` (32768 + 16 bytes). `SecureStream::mode()` exposes
   the negotiated framing mode to the SDK.
5. `HostIdentity` zeroizes its static secret on drop (`zeroize`);
   `RecordSender`, `RecordReceiver`, and `E2eeSession` do not implement `Clone`.
   The session splits into independent send/receive halves so host bridging and
   CLI dial bridging can run two tasks. The Cell only sees opaque handshake
   metadata and ciphertext records; it never holds Noise keys or plaintext.

### 5.3 Host and dialer bridging

- `HostAgent::start` connects `/v1/control`, sends `Hello`, waits for
  `HelloAck` (so callers know the endpoint is registered), then spawns a
  task-tracked Control lifecycle that pings the Control socket and handles
  `OpenSplice` messages. If the Control connection drops unexpectedly, the
  lifecycle retries `Hello`/`HelloAck` re-registration with `backon`
  `ExponentialBuilder` backoff and jitter (`HostConfig` reconnect delays,
  default 100 ms to 2 s), unless the agent is shutting down or authentication
  failed permanently (HTTP 401/403, close 4401/4403). For each `OpenSplice` it
  spawns a tracked task: connect `/v1/splice/host`, perform server-side Noise XX
  handshake with the host identity, then dispatch on the negotiated mode:
  - `raw`: connect the local TCP target and run `bridge_secure_tcp`.
  - `mux_v1`: build a host `MuxSession` with `max_concurrent_streams` (default
    128), accept each client-opened logical stream, connect an independent local
    TCP target connection per stream, and run `bridge_mux_stream_tcp`. One
    physical Cell splice serves all logical streams.
- `HostHandle::shutdown` cancels the Control lifecycle first and bounds the wait
  for the Control socket close so the Cell can unregister the endpoint and
  cancel active splices with `4404`; it then cancels splice tasks, closes the
  `TaskTracker`, and waits up to 5 s for teardown.
- `ClientDialer` posts `/v1/resolve`, then connects `/v1/splice?splice_id=...`
  with the lease token, performs the client-side Noise XX handshake (validating
  the host pin if configured), and returns a `SecureStream`.
  `ClientDialer::connect`/`connect_resolved` keep the legacy `raw` behavior;
  `connect_mux`, `connect_mux_with_config`, and `connect_mux_resolved` negotiate
  `mux_v1` and return a `MuxSession`. Both HTTPS resolve and WSS splices use an
  optional custom root CA (`ca_cert_pem` / CLI `--ca-cert`) via rustls.
- `bridge_secure_tcp` splits both the stream and TCP socket into owned halves
  and runs two pumps concurrently (`tcp -> encrypt -> WS`, `WS -> decrypt -> tcp`);
  when either direction finishes, the other direction future is dropped
  (cancelled) and the TCP write half is shut down. `bridge_mux_stream_tcp` does
  the same for one `MuxStream` but preserves half-close: a clean EOF on one
  direction sends `Fin` and lets the opposite direction drain until its own EOF.

### 5.4 Single-splice multiplexing (`mux_v1`)

The mux layer lives entirely inside the E2EE `SecureStream` between
`ClientDialer` and `HostAgent`; the Cell still only relays opaque ciphertext
records and never sees stream counts, stream ids, control frames or plaintext.

- **Frames** (`relay-proto/src/mux.rs`): a fixed 13-byte header
  (`kind: u8`, `stream_id: u32`, `arg: u32`, `payload_len: u32`) followed by an
  optional payload. Kinds are `Open`, `Data`, `Fin`, `Reset`, `WindowUpdate`,
  and `GoAway`. Every encoded frame is at most `MAX_MUX_FRAME_BYTES` (32 KiB,
  equal to `MAX_PLAINTEXT_CHUNK_BYTES`) and `MuxStream` automatically slices
  writes to `MAX_MUX_DATA_PAYLOAD_BYTES` (32755) so one mux frame always fits
  in one E2EE record. Malformed frames (truncated, oversized, wrong length,
  zero stream id, zero window increment, unknown kind/reset code, unexpected
  payload) are rejected.
- **Streams** (`relay-sdk/src/mux.rs`): client-initiated stream ids are odd and
  monotonically increasing by 2; host accepts only strictly increasing odd ids
  from the client. Default `max_concurrent_streams` is 128 and configurable via
  `MuxConfig`/`HostConfig`. The host rejects excess opens with
  `Reset(StreamLimitExceeded)`; the client returns
  `SdkError::StreamLimitExceeded` before sending an open. Rejecting a stream
  never closes the session or affects existing streams.
- **Lifecycle**: `Open` registers a stream; `Data` carries payload; `Fin`
  half-closes the sender's write direction (the peer still reads until EOF);
  `Reset` aborts one stream with a `ResetCode` (`Cancelled`, `ProtocolError`,
  `FlowControlError`, `StreamLimitExceeded`, `SessionClosed`,
  `InternalError`) and propagates an explicit IO error to both local halves;
  `WindowUpdate` grants flow-control credit; `GoAway` marks the session
  draining and prevents new client streams.
- **Flow control**: each stream starts with an independent 256 KiB send and
  receive window. Writers block when their send window reaches zero; receivers
  cap buffered bytes to the window and emit `WindowUpdate` once they have
  consumed at least half of it (128 KiB). A slow consumer therefore stalls only
  its own stream with bounded memory and does not cause head-of-line blocking
  for other streams. Window overflow is a per-stream `FlowControlError`.
- **Session cascade**: when the underlying splice closes (for example revoke
  `4001`, drain `4002`, host gone `4404`, or network disconnect), the mux
  reader/writer tasks stop, the session records the close code, drains the
  stream registry, and wakes every active stream with an explicit error, so
  streams fail promptly and background tasks exit without leaking.
- **SDK ergonomics**: `MuxSession::client`/`host`, `open_stream`,
  `accept_stream`, `is_alive`, `closed_code`, and `close` (sends `GoAway` and
  closes the splice); `MuxStream` implements `tokio::io::AsyncRead +
  AsyncWrite`, supports `shutdown()` -> `Fin`, `reset(ResetCode)`, and
  `into_split()` (`MuxStreamReader`/`MuxStreamWriter`); `MuxTunnel` lazily
  resolves and shares one mux splice across local TCP connections, rebuilds on
  the next `open_stream` if the cached session died using `backon` bounded
  retries (2 attempts, 25-200 ms backoff with jitter), and fast-fails revoked,
  unauthorized/forbidden, host-pin-mismatch, and stream-limit errors without
  retrying.
- **CLI and quotas**: `fast-relay expose` serves both `raw` and `mux_v1` clients
  and accepts `--max-streams`; `fast-relay dial` defaults to `--mode mux`
  (shared lazy splice, `--max-streams`) and still supports `--mode raw`. With a
  single mux splice, `max_splices_per_endpoint = 1` can carry up to
  `max_concurrent_streams` concurrent TCP connections while the Cell splice
  gauge stays at 1.

## 6. Revocation, drain, and admin APIs

### 6.1 Revoke

`POST /v1/admin/revoke` accepts `{endpoint_id?, lease_id?, reason}` (at least one
of endpoint/lease required; admin JWT or admin secret). The Director:

1. Marks matching non-revoked leases as revoked in the store
   (`revoke_lease` or `revoke_endpoint_leases`) and records a revocation entry
   with reason.
2. Selects target Cells: for a lease-specific revoke, the lease's Cell (or all
   known Cells if the lease is unknown); for an endpoint revoke, every known
   Cell.
3. Persist-first: after the database transaction commits, best-effort pushes
   `CellRevokeRequest` to each target Cell's `/v1/internal/revoke` with the
   internal secret, retrying transient failures. Each Cell cancels matching
   active splices (`4001`), sends `ControlMessage::Revoke` to affected endpoint
   Control connections, increments revocation/kick metrics, and returns
   `kicked_splices`.
4. Aggregates `RevokeResponse{revoked, revoked_leases, notified_cells,
   kicked_splices}`. Push failures are logged and reflected in `notified_cells`;
   durable revocation is never lost because it was committed first and future
   splices are rejected via lease verification on any Director.

### 6.2 Drain

`POST /v1/admin/cells/{cell_id}/drain` with optional `{deadline_ms}`:

1. Resolves the effective deadline (`deadline_ms` if given, otherwise
   `drain_default_deadline_ms`, default 30000 ms; capped by
   `drain_max_deadline_ms`, default 24 h / maximum 7 days; `0` means immediate
   force kick) and persists the Cell as draining plus the absolute
   `drain_deadline_ms` first (`set_cell_drain_state`), so route resolution and
   `/v1/assign` exclude it immediately and any Director returns the
   authoritative `draining` and `drain_deadline_ms` in heartbeat acks.
2. Best-effort pushes `CellDrainRequest` to the Cell `/v1/internal/drain` with
   retries. The Cell sets its in-memory `draining` flag (rejecting new Control
   registrations and new splices with `503 cell_draining`) and schedules the
   absolute deadline timer. Each drain cancels the prior timer and increments a
   generation counter; the timer rechecks `is_draining()` and generation match
   before cancelling still-active splices with `Drained` (`4002`), so stale
   timers can never kick new splices. Repeated pushes/acks carrying the same
   deadline do not reschedule; a changed persisted deadline replaces the timer.
   The ack carries the authoritative deadline so a missed push or Cell restart
   self-heals. Close code `4002` lets an HA `HostAgent` request a new assignment.
3. Returns `DrainResponse{cell_id, draining, notified_cell, active_splices,
   active_leases, stale_leases}`, enriching active splices/leases from the
   Cell's reported `active_lease_ids`; `/v1/admin/status` exposes
   `CellView.drain_deadline_ms`, `CellView.active_lease_ids`, and
   `LeaseView.active_splices`.

`POST /v1/admin/cells/{cell_id}/undrain` (`fast-relay cell undrain <cell-id>`)
clears the persisted draining flag and deadline first and then best-effort
pushes `POST /v1/internal/undrain` to the Cell with retries. Undrain increments
the generation and cancels the pending timer immediately, so splices opened
after undrain survive past the old deadline. Cell heartbeat handling
idempotently applies `drain:true`/`drain_deadline_ms` and `undrain:false` from
the Director's authoritative response, so a missed push heals on the next
heartbeat. New resolves route to another healthy, non-draining Cell
advertising the endpoint; existing splices keep running until their side closes
or the effective deadline fires.

### 6.3 Observability

`GET /healthz` returns `{status, role, version}` liveness; `GET /readyz`
returns readiness for load balancers: Director/Combined call `store.ping()`
through a short shared TTL cache (~500 ms) with singleflight for both positive
and negative results and return `503 {"error":"dependency_unavailable"}` on
store failure; Cell returns `503 {"error":"cell_draining"}` while draining and
`503 {"error":"jwks_unavailable"}` when its JWKS verifier has no usable cache.
Probe-failure warnings are throttled, and the trace layer logs expected
`503` readiness/health responses at DEBUG while unexpected 5xx responses log
ERROR. Both probes are public like `/healthz` and exempt from rate limits.
`GET /metrics` renders text exposition from an official `prometheus-client`
`Registry`:

- Gauges: `fast_relay_controls`, `fast_relay_splices`.
- Counters (stored in `Family` values and rendered with `_total` and a `role`
  label such as `role="combined"`, `role="director"`, or `role="cell"`):
  `fast_relay_control_registrations_total`,
  `fast_relay_splices_created_total`, `fast_relay_revocations_total`,
  `fast_relay_kicked_splices_total`, `fast_relay_resolve_total`,
  `fast_relay_heartbeats_total`, `fast_relay_drains_total`,
  `fast_relay_host_timeouts_total`, and
  `fast_relay_epoch_fencing_rejections_total{role=...}`.
  `fast_relay_splice_bytes_relayed_total` is an unlabelled counter, and
  `fast_relay_jwks_refresh_failures` counts Cell JWKS refresh failures
  (including throttled WARN logs).
- Histogram: `fast_relay_resolve_duration_seconds` with exponential buckets,
  `_sum`, and `_count`, observed on every successful resolve.
- Rate-limit counter: `fast_relay_rate_limited_total{scope="ip"|"global"}`.

In combined mode the shared Director/Cell `Metrics` instance avoids double
counting shared operations: the Director records revocations/kicked splices and
drains under `role="combined"`, while the Cell skips duplicate increments for
that role; standalone roles record their own labelled metrics.

`fast_relay_splices` counts physical WebSocket splices, not logical mux streams,
so one mux splice serving many streams still reports `1`.

`TrafficObserver` keeps the last 64 relayed ciphertext frames plus a total byte
counter, exposed to tests through `RunningServer::traffic_snapshot()` and used to
prove the blind-relay property. It does not expose plaintext or keys.

In separated mode, the Director also exposes
`GET /v1/admin/cells/{cell_id}/metrics` (admin JWT or admin secret). It looks up
the registered Cell, forwards the request to the Cell's `/metrics` endpoint via
`cell.internal_url` with `internal_secret`, and returns the text exposition
(`401` unauthenticated, `404` unknown Cell, `503 cell_metrics_unavailable` when
the upstream fetch fails). The Director console uses this admin proxy together
with Director `/metrics` to aggregate cross-Cell Prometheus series.

### 6.4 Director console UI

`crates/relay-core/src/ui.rs` embeds `web/dist/index.html`,
`web/dist/assets/app.js`, and `web/dist/assets/app.css` at compile time with
`include_bytes!`. Combined and Director routers serve `GET /` as a `302` to
`/ui`, plus `GET /ui`, `GET /ui/assets/app.js`, and `GET /ui/assets/app.css`
with `Cache-Control: no-cache` and `X-Content-Type-Options: nosniff`.
`web/` is a React 18 + Vite 5 + TypeScript single-page console; built assets are
checked into `web/dist/`, so Rust-only builds and tests work without Node.js.

The console authenticates with an admin secret (`x-fast-relay-admin-secret`) or
admin JWT and keeps the credential only in tab-scoped `sessionStorage`. It polls
`/v1/admin/status`, `/metrics`, `/healthz`, and (in separated mode) the per-Cell
metrics proxy every 2 seconds (configurable to 5 s or paused). Data displayed in
the UI is real runtime state, not fixtures:

- The KPI strip, interactive SVG topology (`Director → Cells → Endpoints →
  Active Splices`), dense Cells/Routes/Active Leases tables, and Node Inspector
  are derived from the latest `AdminStatusResponse` (`cells`, `routes`,
  `leases`, counters, server time). Row selection and topology nodes share one
  selection state, and the Inspector issues real `POST /v1/admin/cells/{id}/drain`
  and `POST /v1/admin/revoke` requests behind two-step confirmation cards.
- The Live Event Feed is computed in the browser by diffing each
  `/v1/admin/status` snapshot into millisecond-timestamped events (`CELL ONLINE`,
  `HEARTBEAT`, `ROUTE ADD`, `LEASE ISSUED`, `LEASE REVOKED`, `API DRAIN`,
  `API REVOKE`, etc.), with client-side filter and clear.
- Prometheus Trends merges Director and per-Cell scrapes into six sliding charts,
  a parsed metric table, and raw `/metrics` text.
- The Admin API Playground logs the actual admin requests/responses issued by
  the console (method, path, status, duration, JSON bodies or text) for
  troubleshooting and copying.
- `⌘K` / `Ctrl+K` fuzzy-searches Cells, Endpoints, Leases and operations;
  `j`/`k`, `d`, `r`, `/`, and `Esc` provide keyboard navigation/actions.

Frontend DTOs are generated from Rust with `ts-rs` v11 by
`relay-proto/src/ts_export.rs` (`fast-relay generate-ts --out web/src/generated`,
or `just generate-ts`). Checked-in `web/src/generated/` is enforced by
`crates/relay-proto/tests/generated_ts_drift.rs`; `web/dist/` is rebuilt with
`npm --prefix web run build` (`just ui-build`) and checked by the CI `web` job.

### 6.5 Readiness lifecycle

`GET /readyz` is intended for load-balancer and orchestrator probes; it does not
replace `/healthz` and is exempt from rate limiting like `/healthz`. Director/
Combined readiness tracks `RelayStore::ping()` behind a short shared TTL cache
(~500 ms) with singleflight around both positive and negative results, and
probe-failure warnings are throttled, so LB or hostile probe storms cannot
amplify PostgreSQL pool usage. A Director that cannot reach PostgreSQL is
removed from rotation and the LB can fail over to a healthy stateless Director.
Cell readiness is false while draining (set by persisted drain and heartbeat
sync) and while `JwksVerifier` is not ready (no successful cache and stale-if-error
window expired); it recovers after `undrain` or a successful JWKS refresh,
including the heartbeat-driven `warm_up()` path.

## 7. Storage schema (SQLite and PostgreSQL)

SQLite migrations live in `crates/relay-store/migrations/` (`0001_init.sql`
plus additive migrations `0002_cell_heartbeat_fields.sql`,
`0003_route_epochs.sql`, and `0004_drain_deadline_active_leases.sql`);
PostgreSQL uses the embedded equivalents in
`crates/relay-store/migrations_postgres/` (`0001_init.sql` and
`0002_drain_deadline_active_leases.sql`).

| Table | Purpose |
| --- | --- |
| `cells` | Cell id, advertise URL, internal URL, capacity, active splices, epoch, `cell_incarnation`, `ready`, draining/healthy flags, persisted `drain_deadline_ms`, `active_lease_ids`, last heartbeat, timestamps. |
| `cell_endpoints` | Which Cell currently advertises which endpoint (reported by heartbeats/registration). |
| `routes` | Sticky primary endpoint -> Cell mapping with routing `epoch` and update time. |
| `route_epochs` | Monotonic per-endpoint epoch counter; bumped whenever a route changes Cell so epochs never reuse even if route rows are deleted. |
| `leases` | Lease id (pk), endpoint, cell, subject, route epoch, issued/expires/revoked timestamps. |
| `revocations` | Append-only revocation log: endpoint, lease, reason, timestamp. |

`RelayStore` is an object-safe trait (`Box<dyn Future + Send>`) so it can be
wrapped in `Arc<dyn RelayStore>`. `SqliteStore::open(path)` runs
`sqlx::migrate!("./migrations")` and enforces foreign keys/WAL where
applicable; SQLite is single-node/dev only and is not shared across Directors.

`PostgresStore::open_configured(url, max_connections, acquire_timeout)`/`open_with_options(...)` runs
`sqlx::migrate!("./migrations_postgres")` on a pool configured by
`database_max_connections` (default 32, `4..=256`) and
`database_acquire_timeout_ms` (default 10000 ms). Startup migrations acquire
`pg_advisory_lock` so concurrent Director starts serialize migrations. Eligible
sticky route reads (`resolve_route`/`assign_route` fast path) use a single
read-only `routes JOIN cells` query without a transaction or row lock;
missing/stale routes enter a transaction with deterministic lock ordering (Cell
row, endpoint advisory lock, route row) and `FOR UPDATE`/`FOR UPDATE SKIP
LOCKED`. Heartbeat upserts preserve the authoritative persisted `draining` and
`drain_deadline_ms`, store `cell_incarnation`, `ready`, load, and
`active_lease_ids`, bump Cell epoch on incarnation change/unhealthy transitions,
and use the real `healthy_after` cutoff during route sync. `insert_lease` is a
single conditional `INSERT ... SELECT ... FROM routes JOIN cells` requiring the
current route/cell/epoch and healthy/ready/non-draining state; no inserted row
returns `StaleRoute`. Candidate selection excludes full Cells and orders by
`active_splices / capacity`, then `active_splices` and `cell_id`; `assign_route`
uses the same eligibility for dynamic assignment. Background reapers and lease
cleanup use `pg_try_advisory_xact_lock` so one Director performs each sweep
without blocking. PostgreSQL integer conversions use fallible `try_from` and
return `StoreError::Decode` instead of saturating.

## 8. Configuration and operation notes

- `Role` and `ServerConfig` live in `relay-core::config`; all operational
  parameters are fields on `ServerConfig` with built-in defaults. Resolution
  precedence is `CLI flags > FAST_RELAY_* environment variables > TOML file >
  defaults`: `ServerConfig::from_toml_file/from_toml_str` rejects unknown keys,
  `apply_env` overlays environment variables, the CLI applies explicit flags,
  and `validate` runs before startup opens keys, storage, or sockets. Invalid
  or out-of-range values return `CoreError::Config` instead of being clamped.
  `config.example.toml` is the complete commented template with defaults and
  production HA recommendations, exposed by `fast-relay config example` and
  checked by `fast-relay config validate --config <path>`. Builder methods
  remain available for tests.
- Combined mode generates a random `internal_secret` and `cell_id = cell-local`
  when unset; separated Director and Cell roles **require** a non-empty
  `internal_secret` and Cell role requires `director_url` and `cell_id`.
- `TokenAuthority::load_or_generate` creates `<data_dir>/signing-key.pem` (PKCS#8
  PEM, owner-only Unix permissions) and derives `kid = fr-<sha256(pubkey)[..8]>`
  for SQLite/combined development. PostgreSQL/HA roles require an explicit
  signing key (`--signing-key-path` / `FAST_RELAY_SIGNING_KEY_PATH` or
  `--signing-key-pem`/`FAST_RELAY_SIGNING_KEY_PEM`) and fail startup with a
  configuration error before opening the store (and without creating `data_dir`
  in PG-only mode) instead of auto-generating a per-node key. The private key
  never leaves the Director/combined process except through operator tooling
  (`token issue` reads the same file). In HA deployments configure the shared
  key on every Director so all publish the same active `kid`. Rotate in two
  steps: 1) deploy the new active key on every Director while keeping the old
  active key in the verification set via repeatable `--verify-key-paths` (alias `--verify-key-path`) or
  `FAST_RELAY_VERIFY_KEYS_PEM`; 2) after Cells refresh JWKS and all old-key
  tokens/leases expire, remove the old verify key.
- **Store and HA configuration**: `--database-url` / `FAST_RELAY_DATABASE_URL`
  selects `PostgresStore` for `postgres://` or `postgresql://` and `SqliteStore`
  for `sqlite://` or the default file under `--data-dir`. PostgreSQL pool size
  and acquire timeout use `--database-max-connections` /
  `database_max_connections` / `FAST_RELAY_DATABASE_MAX_CONNECTIONS` (default
  `32`, validated `4..=256`) and `--database-acquire-timeout-ms` /
  `database_acquire_timeout_ms` / `FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS`
  (default `10000` ms). `--director-url` points Cells and HA HostAgents at the
  single Director LB URL; `--cell` keeps direct HostAgent compatibility.
  `--jwks-max-stale-ms` (default `1800000`),
  `--jwks-fetch-retry-after-ms` (default `30000`), and
  `--jwks-refresh-interval-ms` (default `60000`) tune the Cell verifier (effective
  refresh threshold `min(interval, max_stale / 2)`). Drain default grace comes
  from `--drain-default-deadline-ms` / `drain_default_deadline_ms` /
  `FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS` (default `30000`); requested deadlines
  are capped by `drain_max_deadline_ms` (default 24 h, maximum 7 days), `0`
  forces immediately. Trusted proxy hops use repeatable/comma-separated
  `--trusted-proxy` / `trusted_proxies` (TOML alias `trusted_proxy`) /
  `FAST_RELAY_TRUSTED_PROXIES` and accept IPs or CIDRs.
  `fast-relay cell undrain <cell-id>` clears persisted drain state and cancels
  the Cell timer. Production HA requires a shared PostgreSQL instance and shared
  signing key; SQLite files must not be shared between Directors.
- **Readiness and failure handling**: `/readyz` on Directors checks
  `store.ping()` behind a ~500 ms shared TTL cache with singleflight (positive
  and negative) and throttled failure logs (`503 dependency_unavailable`); on
  Cells it reports draining (`503 cell_draining`) or JWKS unavailability
  (`503 jwks_unavailable`). Expected readiness/health 503s are logged at DEBUG by
  the trace layer. Run multiple stateless Directors behind an LB whose health
  check uses `/readyz`; drain/undrain/revoke commit to PostgreSQL before
  best-effort Cell pushes, and Cell heartbeat acks reconcile `draining` and the
  persisted `drain_deadline_ms` idempotently, so a failed push or LB failover
  self-heals.
- **PostgreSQL HA tests**: `crates/relay-core/tests/postgres_ha.rs` is gated by
  `FAST_RELAY_TEST_POSTGRES_URL` and skips gracefully when unset; CI's
  `postgres-ha` job runs it against a PostgreSQL 16 service and exercises two
  stateless Directors sharing one key/DB behind a local LB, concurrent
  migrations, advisory-lock reaper exclusion, invalid pool-size rejection,
  concurrent heartbeat/assign/resolve bursts, a single-hotspot concurrent
  `resolve_route` + conditional `insert_lease` stress asserting no lock timeout
  and route/lease/epoch consistency, Director-1 kill/failover, HostAgent Cell
  migration, and revoke.
- **Native TLS (rustls + tokio-rustls, no `axum-server`)**: setting both
  `--tls-cert <pem>` (certificate chain) and `--tls-key <pem>` (private key), or
  `tls_cert_path`/`tls_key_path` in TOML, or `FAST_RELAY_TLS_CERT`/
  `FAST_RELAY_TLS_KEY`, makes `RelayListener` perform a `tokio_rustls::
  TlsAcceptor` handshake per accepted stream and switches advertised URLs to
  `https://` and `wss://`. Both flags must be set together; when unset the
  server stays plaintext. `tls::init_crypto_provider` (and the SDK equivalent)
  install `aws_lc_rs` as the rustls provider once before creating TLS
  listeners/clients. SDK/CLI clients support webpki roots plus a custom root CA
  PEM (`ca_cert_pem` / `--ca-cert`) for private-CA HTTPS resolves and WSS
  splices; the combined internal HTTP client also trusts the configured cert
  chain.
- **Pre-auth HTTP hardening**: `governor` middleware runs before authentication
  and body parsing with global and per-IP token buckets (defaults 10,000/s
  burst 20,000 and 500/s burst 1,000; configurable in TOML/CLI) and returns
  HTTP `429` JSON `{"error":"rate_limited","message":...}` while incrementing
  `fast_relay_rate_limited_total{scope=...}`. `/healthz`, `/readyz`, `/metrics`,
  `/v1/cells/heartbeat`, `/v1/internal/*`, `/v1/jwks.json`, `/ui`, `/ui/*`, and
  `/` are exempt from both buckets. Per-IP buckets use the real TCP peer and
  ignore `X-Forwarded-For` from untrusted peers; configured
  `--trusted-proxy`/`trusted_proxies` hops allow right-to-left XFF parsing that
  skips trusted hops, takes the first valid non-trusted IP, and falls back to
  the peer on malformed XFF (env `FAST_RELAY_TRUSTED_PROXIES`). `tower-http`
  layers add `RequestBodyLimitLayer` (default 1 MiB, overflow `413`),
  `TimeoutLayer` (default 30 s, `408`), and `TraceLayer` whose response
  classifier logs expected readiness/health `503` responses at DEBUG and only
  unexpected 5xx responses at ERROR.
- **WebSocket limits and Control idle timeout**: Control WebSockets enforce
  `MAX_CONTROL_FRAME_BYTES` (64 KiB); splice WebSockets enforce
  `MAX_SPLICE_FRAME_BYTES` (32768 + 16 = 32784 bytes). Host Control sessions
  time out after `control_idle_timeout_ms` (default 75 s) with Ping every half
  interval, close code `1000 control_idle_timeout`, endpoint unregistration, and
  `HostGone` cancellation of active splices; a lost host is therefore cleaned
  up automatically.
- **Host identity and reconnect**: `fast-relay expose` persists the host Noise
  static identity at `<data_dir>/host-identity.key` by default (override
  `--identity-key` / `FAST_RELAY_IDENTITY_KEY`, Unix mode 0600), prints the
  64-character hex public key on stdout once registered, and `dial` can pin it
  with `--host-pubkey` / `FAST_RELAY_HOST_PUBKEY`. `HostAgent` reconnects Control
  with `backon` exponential backoff/jitter (default 100 ms to 2 s) and
  re-registers; `MuxTunnel` uses bounded backoff retries when rebuilding a dead
  mux splice and fast-fails permanent auth/revocation/pin errors.
- **Graceful shutdown**: `RunningServer::shutdown` cancels its
  `CancellationToken`, closes its `TaskTracker`, and waits up to 5 seconds for
  the axum serve loop, Director reaper, Cell heartbeat, drain deadline timer,
  active splice proxy tasks, and other background tasks; `HostAgent`, Mux
  sessions/tunnels, and the CLI dial listener/per-connection tasks use the same
  cancellation + task tracking pattern so shutdown does not leak tasks or hang.
- Mux stream limits default to 128 (`MuxConfig::max_concurrent_streams`,
  `HostConfig::max_concurrent_streams`; CLI `--max-streams` on both `expose`
  and `dial`). `max_splices_per_endpoint` still limits physical splices per
  endpoint, while `--max-streams` limits logical connections per splice.

## 9. Test matrix

| Test (file) | Path exercised | Key assertions |
| --- | --- | --- |
| `combined_e2ee_blind_relay` (`crates/relay-core/tests/combined_blind_relay.rs`) | Combined server, real TCP echo target, HostAgent, ClientDialer resolve/splice, chunking, traffic observer | E2EE round-trip, 100 KB payload reassembly, relayed frames contain no plaintext marker, total relayed bytes > marker size. |
| `in_flight_revoke_kicks_splice_and_rejects_old_lease` (`crates/relay-core/tests/revoke_in_flight.rs`) | Admin revoke HTTP, cell cancellation signal, close code, lease verification | Revoke response has `revoked_leases >= 1`, `notified_cells >= 1`, `kicked_splices >= 1`; dialer receives close `4001` within 2 s; old lease reconnect gets HTTP `401`; fresh lease still works. |
| `separated_director_cells_drain_reroute` (`crates/relay-core/tests/separated_drain_reroute.rs`) | Director + 2 Cells, HTTP heartbeats, JWKS verification, sticky routes, drain deadline, re-route | Both cells healthy in status, route initially cell-1, drain cell-1 kicks splice `4002`, next resolve returns cell-2 and round-trips, draining cell rejects old lease with `503`, status reports draining. |
| `unidirectional_permissions_and_quota` (`crates/relay-core/tests/permissions_and_quota.rs`) | Token scope/endpoint/expiry, expired lease token, per-endpoint quota | Host token resolve `403`, client token host registration `403`, wrong endpoint token `403`, expired client `401`, expired lease `401`, second concurrent splice `429 quota_exceeded`, first splice unaffected, slot released after close. |
| `mux_quota_blind_relay` (`crates/relay-core/tests/mux_quota_blind_relay.rs`) | `max_splices_per_endpoint = 1`, 20 concurrent mux streams, Cell metrics, traffic observer | All streams echo distinct payloads; `fast_relay_splices == 1`; no plaintext marker and no decodable `MuxFrame` observed by the Cell. |
| `mux_stream_isolation` (`mux_stream_isolation.rs`) | Half-close (`shutdown`/`Fin`), `Reset`, dropped stream, unrelated traffic | Half-closed stream reads full response plus EOF; reset stream errors with `Cancelled`; other streams keep round-tripping; stream ids stay monotonic. |
| `mux_large_transfer` (`mux_large_transfer.rs`) | 4 concurrent 768 KiB transfers, 3 MiB slow-consumer stream, per-stream windows | Byte-identical reassembly, slow writer blocks on backpressure while other streams progress, later drain completes without deadlock/truncation. |
| `mux_revoke_cascade` (`mux_revoke_cascade.rs`) | In-flight revoke over mux, session cascade, lease rejection | Session closes with `4001`; all active streams read/write errors contain `code=4001` and `reason=revoked` within 2 s; old lease gets HTTP `401`; fresh mux lease works. |
| `mux_stream_limit` (`mux_stream_limit.rs`) | Host and client `max_concurrent_streams`, excess rejection, slot reuse | Host rejects fourth stream with `Reset(StreamLimitExceeded)` while session and three streams survive; client returns `SdkError::StreamLimitExceeded`; dropped stream frees slot. |
| `mux_tunnel_and_raw_compat` (`mux_tunnel_and_raw_compat.rs`) | Raw `ClientDialer::connect`, mux coexistence, `MuxTunnel` reuse and rebuild, host-gone cascade | Raw and mux splices work concurrently; tunnel lazily opens and shares one splice across streams; host shutdown yields `4404` stream errors; next `open_stream` rebuilds; invalid token returns auth error. |
| `noise_anti_mitm` (`noise_anti_mitm.rs`) | Noise XX host identity/pinning, wrong-pin rejection, traffic observer, persisted identity reload | Pinned public key completes handshake and round-trip; wrong pin returns `SdkError::HostKeyMismatch`; Cell `TrafficObserver` sees zero plaintext; reloading the identity file yields the same public key. |
| `http_limits` (`http_limits.rs`) | Pre-auth per-IP and global `governor` limiters, 429 JSON, rate-limit metric, body limit | Low thresholds return `429` `rate_limited` with `fast_relay_rate_limited_total{scope="ip"}`/`{scope="global"}`; oversized request body returns `413`; small body still succeeds. |
| `host_reconnect` (`host_reconnect.rs`) | `HostAgent` Control reconnect with `backon`, server restart same address/data dir | Unexpected Control disconnect triggers automatic backoff reconnect and re-registration; a new dial after restart succeeds. |
| `control_idle_timeout` (`control_idle_timeout.rs`) | Silent Control WS with short `control_idle_timeout_ms`, endpoint cleanup, metrics | Idle Control connection is closed, endpoint/routes removed, matching active splices cancelled, controls gauge returns to 0, registration metric labelled `role="combined"`. |
| `tls_https_wss` (`tls_https_wss.rs`) | Native tokio-rustls HTTPS/WSS with ephemeral rcgen CA/leaf chain, custom CA client, combined internal TLS | HTTPS health check succeeds with custom CA; ClientDialer does `https://` resolve + `wss://` mux round-trip; admin HTTPS revoke works through the combined internal client. |
| `metrics_shutdown` (`metrics_shutdown.rs`) | Combined metrics double-count regression, Prometheus text validity, histogram/labels, `RunningServer::shutdown` | Revoke/kicked/drain counted once under `role="combined"`; `/metrics` has valid `# TYPE`/histogram bucket/sum/count and labels; shutdown cancels active host/splice tasks within grace period without hanging. |
| `director_ui` (`crates/relay-core/tests/director_ui.rs`) | Embedded console routes, root redirect, asset content types, formal fused UI bundle, admin Cell metrics proxy | `/` redirects to `/ui`; HTML/JS/CSS served with expected content types and formal console title/features; metrics proxy rejects unauthenticated (`401`), proxies Cell Prometheus text (`200`), and returns `404` for unknown Cells. |
| `host_assign_failover` (`host_assign_failover.rs`) | HA `HostAgent` via `/v1/assign`, drain switch, Cell failure switch | Host obtains Cell via assignment, migrates on drain and on Cell shutdown; route epochs bump and traffic succeeds on new Cells. |
| `epoch_fencing` (`epoch_fencing.rs`) | Route migration epoch 1 -> epoch 2, old lease on old Cell, new lease, internal verify | Old epoch-1 lease on Cell-1 gets `409 epoch_stale` and metrics increment; epoch-2 lease on Cell-2 succeeds; behind/ahead verify epochs get 409. |
| `jwks_rotation_stale` (`jwks_rotation_stale.rs`) | Real local JWKS server: multi-key rotation, unknown kid, 5xx stale-if-error, expiry, recovery, silent warm-up, bounded warnings/metric | Cached full multi-key map; successful fetch missing kid fails closed; 5xx within `max_stale` uses cached key; beyond `max_stale` `JwksUnavailable`/`is_ready=false`; recovery updates keys; `warm_up()`-only Cell stays ready beyond `max_stale`; failure window emits bounded WARNs and increments `fast_relay_jwks_refresh_failures`. |
| `undrain_readyz` (`undrain_readyz.rs`) | Director and Cell `/readyz`, drain persist + push, undrain and traffic recovery | Drain yields Cell `503 cell_draining`, Director status persisted; undrain restores readiness and real traffic idempotently. |
| `postgres_ha` (`postgres_ha.rs`, gated by `FAST_RELAY_TEST_POSTGRES_URL`) | Real PostgreSQL 16: 2 stateless Directors same key/DB, LB, 2 Cells, HA HostAgent, ClientDialer | Concurrent migrations under `pg_advisory_lock`, reaper mutex under `pg_try_advisory_xact_lock`, identical JWKS/kid, invalid pool size rejection, concurrent assign/resolve/heartbeat burst without deadlock, single-hotspot concurrent `resolve_route` + conditional `insert_lease` stress with consistent route/lease/epoch and `StaleRoute` checks, Director-1 kill + LB failover with live traffic/heartbeats/new resolve, HostAgent migration after Cell loss, revoke through LB. Skips gracefully when env unset. |
| `rate_limit_control_plane` (`rate_limit_control_plane.rs`) | Exhausted buckets + exemption paths, untrusted spoofed XFF, trusted proxy XFF | Exempt health/control/JWKS/UI paths remain available while `/v1/resolve` returns `429`; untrusted `X-Forwarded-For` is ignored; trusted-proxy XFF clients get independent buckets. |
| `drain_deadline` (`drain_deadline.rs`) | Persisted deadline, active-state enrichment, undrain timer cancellation, repeated drain, configured default deadline | 1000 ms drain + undrain after ~100 ms lets later splices survive past old deadline; repeated drain only last deadline fires; default deadline applies when omitted; status/drain response expose active vs stale lease/splice counts. |
| `cli_serve_token_status_revoke_drain` (`crates/relay-cli/tests/cli_admin_smoke.rs`), `cli_expose_and_dial_roundtrip` (`crates/relay-cli/tests/cli_expose_dial_smoke.rs`), `cli_expose_dial_mux_carries_many_connections_over_one_splice` (`crates/relay-cli/tests/cli_expose_dial_mux.rs`) | Compiled `fast-relay` binary | Token issuance, `serve` health, `status`, `revoke`, `cell drain`, `expose`, `dial` real TCP echo round-trip; under quota 1, 16 concurrent ~50 KiB local TCP connections succeed over one default-mux splice (`fast_relay_splices 1`). |
| Unit tests | `relay-proto`, `relay-store`, `relay-core`, `relay-sdk` | Frame serialization, identifier validation, SQLite versioned migrations/sticky routes/route_epochs/reaper/revocation, PostgreSQL migration schema constraints and fallible conversions, auth/multi-key JWKS cache, Prometheus metrics rendering, `/readyz` cache/singleflight and drain-deadline helpers, trusted-proxy parsing/exemptions, missing-signing-key PG startup rejection, Noise XX round-trip/tamper/replay/pin-mismatch/oversize and handshake metadata binding, mux frame boundaries/malformed rejection, window flow control, half-close, reset/session errors, stream limits. |

CI runs `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets -- -D warnings`,
`cargo test --workspace`, `cargo deny check advisories bans licenses sources`,
a `postgres-ha` job with a `postgres:16` service that sets
`FAST_RELAY_TEST_POSTGRES_URL` and runs `cargo test -p relay-core --test
postgres_ha -- --nocapture`, and a `web` job that runs `npm ci --prefix web`,
`npm --prefix web run build`, and verifies checked-in `web/dist/` matches the
source build.

## 10. Known limitations and roadmap

- **Client identity and key distribution**: Noise XX authenticates the host's
  persistent X25519 static key, and dialers can pin it with `--host-pubkey`
  (unpinned dialers use trust-on-first-use). There is no client static identity
  or host-side client pinning, and host public keys must be distributed/pinned
  out of band; key rotation and PKI integration are future work.
- **HA deployment boundary**: PostgreSQL-backed stateless multi-Director HA is
  implemented, but SQLite remains single-node/dev only and must not be shared
  across Directors. HA requires shared PostgreSQL and a shared ES256 signing key;
  key rotation requires operators to distribute historical keys via
  `--verify-key-path`/`FAST_RELAY_VERIFY_KEYS_PEM` (no online key-management
  service). Cross-region active-active PostgreSQL latency and automatic LB
  configuration are deployment concerns; readiness is exposed via `/readyz`.
- **Token issuance API**: operator tokens are minted offline from the signing
  key (`token issue`); an online OIDC/team-backed issuance service is out of
  scope for the MVP.
- **Advanced routing and limits**: health is heartbeat-timeout based; active
  probes, weighted/region routing, per-token limits, and distributed rate
  limiting are future work (pre-auth IP/global `governor` limits exist).
- **Payload framing**: `mux_v1` provides multiplexed byte streams with 32 KiB
  frame slicing and per-stream flow control, but stream reads remain byte
  streams; applications that require exact message boundaries must encode their
  own message framing on top.
