English | [简体中文](./architecture.zh-CN.md)

# fast-relay architecture

This document describes the V1 MVP design: components, wire flows, data model,
state machines, and the security boundary. Code is the source of truth; file
references point at the implementation.

## 1. Roles and topology

`fast-relay` has two logical roles:

- **Director** (control plane): owns the ES256 signing key, issues short-lived
  lease tokens, tracks Cells via heartbeats, computes sticky endpoint -> Cell
  routes, exposes admin APIs (`status`, `revoke`, `drain`) and JWKS, and pushes
  revoke/drain notifications to Cells.
- **Cell** (data plane): terminates host Control WebSockets, receives dialer
  WebSocket splices, asks the Director to verify leases, enforces quotas, and
  blindly forwards encrypted frames between dialer and host. It also applies
  revoke/drain cancellations in real time.

A single process can run both roles (`--role combined`), or they can be deployed
separately (`--role director`, `--role cell`). In separated mode Cells
authenticate to the Director with a shared `internal_secret` and verify capability
tokens using the Director's JWKS.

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

## 2. Crate map

| Crate | Key modules | Notes |
| --- | --- | --- |
| `relay-proto` | `protocol.rs`, `claims.rs`, `e2ee.rs`, `mux.rs`, `ids.rs`, `hex.rs`, `ts_export.rs` | Pure data types, validation, constants, handshake mode and binary mux frame codec; `ts-rs` v11 TypeScript export with generated headers and `index.ts`; no async runtime or storage. |
| `relay-store` | `lib.rs` (`RelayStore` trait), `sqlite.rs`, `models.rs`, `migrations/0001_init.sql` | Object-safe async trait using boxed futures; SQLite via `sqlx`, with embedded versioned migrations (`sqlx::migrate!`). |
| `relay-core` | `config.rs`, `auth.rs`, `director.rs`, `cell.rs`, `server.rs`, `metrics.rs`, `rate_limit.rs`, `tls.rs`, `cors.rs`, `ui.rs`, `error.rs` | `start_combined`/`start_director`/`start_cell` return a `RunningServer` with bound address, state handles, traffic snapshot and graceful cancellation/task-tracked shutdown; rate limit, HTTP limits, metrics, native TLS, explicit-origin CORS (`cors.rs`), optional `--ui-dir` static console routes (`ui.rs`) and the admin cross-Cell metrics proxy live here. No frontend asset is embedded at compile time. |
| `relay-sdk` | `e2ee.rs`, `transport.rs`, `mux.rs`, `mux_tunnel.rs`, `host.rs`, `client.rs` | Host agent, client dialer, mux session/streams/tunnel, Noise XX (`snow`) E2EE session/record layer with persistent host identity/pinning, `backon` reconnect/retry, WebSocket TLS/custom-CA setup. Does not depend on `relay-core`. |
| `relay-cli` | `src/main.rs` | `clap` CLI, TOML config loading, admin HTTP helper, `expose`/`dial` processes, and `generate-ts` TypeScript export. |

Dependency direction: `relay-proto` <- `relay-store` <- `relay-core` <- `relay-cli`;
`relay-sdk` depends on `relay-proto` only, and `relay-core` uses `relay-sdk` in
tests (dev-dependency), keeping the core server independent from SDK clients.

Frontend packages live outside the Rust workspace and are never required by
`cargo build` or `cargo test`:

| Package | Path | Notes |
| --- | --- | --- |
| `console-web` | `console-web/` | Standalone React 19 + TypeScript + Vite 6 + Tailwind CSS v4 SPA using shadcn/ui-style Radix primitives, `lucide-react`, `cmdk`, `sonner`, and `@tanstack/react-query`. DTOs come exclusively from `console-web/src/generated/`. `dist/` is not checked in. |
| `console-desktop` | `console-desktop/` | TypeScript Electron shell (`main`, `preload`) loading the `console-web` bundle through a custom `fast-relay-console://` protocol with CSP, `contextIsolation: true`, `nodeIntegration: false`, native menu, and `electron-builder` macOS `.app`/`.dmg` config. |

## 3. Capability and permission model

Tokens are ES256 JWTs (`iss = "fast-relay"`) signed by the Director authority.
Claims include `sub`, `iat`, `exp` (seconds), `jti`, `scope`, optional `endpoint`,
optional `cell_id`.

| Scope | Issued to | Accepted by | Constraints |
| --- | --- | --- | --- |
| `client_connect` | Client / dialer | `POST /v1/resolve` | Must be bound to the requested endpoint. |
| `host_control` | Host agent | Control WS, `/v1/splice/host` | Must be bound to the Control/splice endpoint. |
| `lease_splice` | Director `/v1/resolve` only | Cell `/v1/splice` | Short TTL (default 30 s), `jti = lease_id`, endpoint-bound, cell-bound. Not accepted by resolve/control/admin. |
| `admin` | Operator | `/v1/admin/status`, `/v1/admin/revoke`, `/v1/admin/cells/{id}/drain` | Or `x-fast-relay-admin-secret` header when configured. |

Every token is checked for algorithm (ES256), issuer, expiry and signature. Cells
in combined mode verify locally with the in-process authority; standalone Cells
fetch and cache `/v1/jwks.json` from the Director (`JwksVerifier`). Wrong scope
returns `403`, expired/invalid signatures `401`, endpoint/cell mismatch `403`.

Leases are persisted in the `leases` table (`lease_id`, endpoint, cell, subject,
routing epoch, issue/expiry timestamps, optional revocation timestamp). Before
creating a splice the Cell calls `POST /v1/internal/leases/verify` on the
Director, which rejects revoked, expired, endpoint-mismatched or
cell-mismatched leases. This makes revocation durable even after a Cell restart,
while the synchronous push handles real-time kicking of in-flight splices.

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
  local Cell's endpoints, active splice count and draining flag.
- Separated mode: each Cell `POST /v1/cells/heartbeat` with the internal secret;
  the Director stores the heartbeat and returns `HeartbeatResponse{draining}` so
  a drain requested in the store is honored by the Cell loop.
- A Director reaper loop calls `reap_unhealthy_cells` on an interval; Cells with
  `last_heartbeat_ms < now - cell_timeout_ms` are marked unhealthy and their
  routes are removed. `resolve` also checks `last_heartbeat_ms >= now - timeout`.
- Routing is sticky: `sync_cell_routes` keeps the existing primary while it is
  healthy and not draining, and switches (incrementing route `epoch`) when the
  primary is ineligible. `resolve_route` falls back to the healthy, non-draining
  Cell advertising the endpoint with the fewest active splices (ties by cell id).

### 4.3 Resolve and lease issuance

```mermaid
sequenceDiagram
    participant D as ClientDialer
    participant Dir as Director
    participant C as Cell
    participant H as HostAgent
    D->>Dir: POST /v1/resolve {endpoint_id} (Bearer client_connect)
    Dir->>Dir: verify token/scope/endpoint; choose route/cell; insert lease
    Dir-->>D: ResolveResponse{cell_id, cell_url, lease_id, lease_token, expires_at, epoch}
    D->>C: WS /v1/splice?splice_id=<client-chosen> (Bearer lease_token)
    C->>Dir: POST /v1/internal/leases/verify {lease_id, endpoint_id, cell_id}
    Dir-->>C: {valid: true}
    C->>C: check draining, endpoint online, quota & capacity; create pending splice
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
currently advertises the endpoint. Quota/capacity is enforced at splice creation
on the Cell: per-endpoint `max_splices_per_endpoint` and Cell-wide `capacity`
both return `429` (`quota_exceeded` / `capacity_exceeded`) before any host
`OpenSplice` is emitted. Pending splices count toward both.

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
3. Synchronously pushes `CellRevokeRequest` to each target Cell's
   `/v1/internal/revoke` with the internal secret. Each Cell cancels matching
   active splices (`4001`), sends `ControlMessage::Revoke` to affected endpoint
   Control connections, increments revocation/kick metrics, and returns
   `kicked_splices`.
4. Aggregates `RevokeResponse{revoked, revoked_leases, notified_cells,
   kicked_splices}`. Push failures are logged and reflected in `notified_cells`;
   durable lease revocation still rejects future splices via lease verification.

### 6.2 Drain

`POST /v1/admin/cells/{cell_id}/drain` with optional `{deadline_ms}`:

1. Marks the Cell draining in the store (`set_cell_draining`), so route
   resolution excludes it and the next heartbeat ack/report propagates draining.
2. Pushes `CellDrainRequest` to the Cell `/v1/internal/drain`. The Cell sets its
   in-memory `draining` flag (rejecting new Control registrations and new
   splices with `503 cell_draining`) and, if `deadline_ms` is present, sleeps
   that long and cancels all still-active splices with `Drained` (`4002`).
3. Returns `DrainResponse{cell_id, draining, notified_cell}`.

New resolves route to another healthy, non-draining Cell advertising the
endpoint; existing splices keep running until their side closes or the deadline
fires.

### 6.3 Observability

`GET /healthz` returns `{status, role, version}`; `GET /metrics` renders text
exposition from an official `prometheus-client` `Registry`:

- Gauges: `fast_relay_controls`, `fast_relay_splices`.
- Counters (stored in `Family` values and rendered with `_total` and a `role`
  label such as `role="combined"`, `role="director"`, or `role="cell"`):
  `fast_relay_control_registrations_total`,
  `fast_relay_splices_created_total`, `fast_relay_revocations_total`,
  `fast_relay_kicked_splices_total`, `fast_relay_resolve_total`,
  `fast_relay_heartbeats_total`, `fast_relay_drains_total`,
  `fast_relay_host_timeouts_total`. `fast_relay_splice_bytes_relayed_total` is
  an unlabelled counter.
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

Frontend and backend are fully decoupled. `crates/relay-core/src/ui.rs` no longer
embeds any built asset; when `--ui-dir <path>` (or `FAST_RELAY_UI_DIR` / TOML
`ui_dir`) is set at startup, combined and Director routers validate the directory
contains `index.html` and serve `GET /` as a `302` to `/ui`, `/ui`, `/ui/`, and
`/ui/{*path}` (SPA fallback, safe canonicalized path containment, content types,
`Cache-Control: no-cache`, `X-Content-Type-Options: nosniff`). When `--ui-dir` is
unset, no UI routes are mounted and `/` returns `404`. Cross-origin access for
an independently hosted console is explicit opt-in via `--cors-origin <origin>`
(repeatable/comma-separated, env `FAST_RELAY_CORS_ORIGIN`, TOML `cors_origin`;
scheme://host[:port] origins including the Electron `fast-relay-console://app`
scheme are supported); `*` is rejected, and CORS headers are added only to
matching origins on
`/v1/admin/*`, `/healthz`, `/metrics`, and `/v1/jwks.json`, with `OPTIONS`
preflight returning `204` and `Vary: Origin`.

`console-web/` is a standalone React 19 + TypeScript + Vite 6 single-page console
styled with Tailwind CSS v4 and shadcn/ui-style Radix primitives
(dialog/tabs/tooltip/sheet), `lucide-react` icons, `cmdk` command palette,
`sonner` toasts, and `@tanstack/react-query` polling/cache invalidation. It can
connect to any Director Base URL (defaulting to same-origin when mounted by the
Director, or `http://127.0.0.1:19480` standalone/Electron), keeps saved
environment profiles, and can run via Vite dev/preview, any static host, or the
optional Director mount. `console-desktop/` is a thin Electron wrapper that loads
the same built `console-web` bundle in a macOS `hiddenInset` window via the
`fast-relay-console://` protocol (its origin `fast-relay-console://app` must be
listed in `--cors-origin` when connecting to a Director).

The console authenticates with an admin secret (`x-fast-relay-admin-secret`) or
admin JWT and keeps the credential only in tab-scoped `sessionStorage`. TanStack
Query polls `/v1/admin/status`, `/metrics`, `/healthz`, and (in separated mode)
the per-Cell metrics proxy every 2 seconds (configurable to 5 s or paused) and
invalidates caches after mutations. Data displayed in the UI is real runtime
state, not fixtures:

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
- `⌘K` / `Ctrl+K` opens the `cmdk` command palette over Cells, Endpoints, Leases,
  saved environment switching, and operations; `j`/`k`, `d`, `r`, `/`, and `Esc`
  provide keyboard navigation/actions. The Node Inspector is rendered in a Radix
  Sheet; mutations surface `sonner` toasts. In Electron on macOS the preload
  bridge exposes only desktop metadata and a palette IPC event, and the top bar
  reserves traffic-light spacing with drag/no-drag regions.

Frontend DTOs are generated from Rust with `ts-rs` v11 by
`relay-proto/src/ts_export.rs`
(`fast-relay generate-ts --out console-web/src/generated`, or
`just generate-ts`). Checked-in `console-web/src/generated/` is enforced by
`crates/relay-proto/tests/generated_ts_drift.rs`; `console-web/dist/` is not
checked in and is built with `npm --prefix console-web run build` (`just
console-web-build`). `console-desktop` is compiled with
`npm --prefix console-desktop run build`.

## 7. Storage schema (SQLite)

Migration `crates/relay-store/migrations/0001_init.sql`:

| Table | Purpose |
| --- | --- |
| `cells` | Cell id, advertise URL, internal URL, capacity, active splices, epoch, draining/healthy flags, last heartbeat, timestamps. |
| `cell_endpoints` | Which Cell currently advertises which endpoint (reported by heartbeats/registration). |
| `routes` | Sticky primary endpoint -> Cell mapping with routing `epoch` and update time. |
| `leases` | Lease id (pk), endpoint, cell, subject, epoch, issued/expires/revoked timestamps. |
| `revocations` | Append-only revocation log: endpoint, lease, reason, timestamp. |

`RelayStore` is an object-safe trait (`Box<dyn Future + Send>`) so it can be
wrapped in `Arc<dyn RelayStore>`; the SQLite implementation uses
`SqliteStore::open(path)` and runs `sqlx::migrate!("./migrations").run(&pool)`
so migrations are embedded, checksum-tracked in `_sqlx_migrations`, and applied
exactly once; it enforces foreign keys/WAL where applicable. A PostgreSQL
implementation can satisfy the same trait without changing `relay-core`.

## 8. Configuration and operation notes

- `Role` and `ServerConfig` live in `relay-core::config`; builder methods exist
  for tests, and the CLI maps TOML file values then explicit flags (flags win).
- Combined mode generates a random `internal_secret` and `cell_id = cell-local`
  when unset; separated Director and Cell roles **require** a non-empty
  `internal_secret` and Cell role requires `director_url` and `cell_id`.
- `TokenAuthority::load_or_generate` creates `<data_dir>/signing-key.pem` (PKCS#8
  PEM, owner-only Unix permissions) and derives `kid = fr-<sha256(pubkey)[..8]>`.
  The private key never leaves the Director/combined process except through
  operator tooling (`token issue` reads the same file).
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
- **CORS and optional console hosting**: `--cors-origin <origin>` (repeatable,
  comma-separated; env `FAST_RELAY_CORS_ORIGIN`; TOML `cors_origin`) allows
  explicit browser origins to call `/v1/admin/*`, `/healthz`, `/metrics`, and
  `/v1/jwks.json`; wildcard `*` is rejected and CORS is disabled by default.
  `--ui-dir <path>` (env `FAST_RELAY_UI_DIR`; TOML `ui_dir`) optionally serves a
  prebuilt `console-web/dist` at `/ui` with `/` redirecting to `/ui`; startup
  fails fast when the directory or `index.html` is missing, and no UI routes are
  mounted when unset.
- **Pre-auth HTTP hardening**: `governor` middleware runs before authentication
  and body parsing with global and per-IP token buckets (defaults 10,000/s
  burst 20,000 and 500/s burst 1,000; configurable in TOML/CLI) and returns
  HTTP `429` JSON `{"error":"rate_limited","message":...}` while incrementing
  `fast_relay_rate_limited_total{scope=...}`. `tower-http` layers add
  `RequestBodyLimitLayer` (default 1 MiB, overflow `413`), `TimeoutLayer`
  (default 30 s, `408`), and `TraceLayer` for request tracing.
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
| `director_ui` (`crates/relay-core/tests/director_ui.rs`) | `--ui-dir` static console routes, no-UI default, configurable CORS/preflight + wildcard rejection, invalid UI dir validation, admin Cell metrics proxy | `/` redirects to `/ui`; HTML/JS/CSS served with expected content types, SPA fallback and traversal `404`; no UI routes when unset; CORS headers appear only for allowed origins (including the Electron desktop scheme) and `OPTIONS` preflight returns `204`, `*` rejected; invalid `ui_dir` fails startup; metrics proxy rejects unauthenticated (`401`), proxies Cell Prometheus text (`200`), and returns `404` for unknown Cells. |
| `cli_cors_ui` (`crates/relay-cli/tests/cli_cors_ui.rs`) | Compiled `fast-relay serve` CLI/TOML/env config | `--cors-origin` / `--ui-dir` flags, TOML `ui_dir`, and `FAST_RELAY_CORS_ORIGIN` configure CORS responses and `/ui` serving. |
| `cli_serve_token_status_revoke_drain` (`crates/relay-cli/tests/cli_admin_smoke.rs`), `cli_expose_and_dial_roundtrip` (`crates/relay-cli/tests/cli_expose_dial_smoke.rs`), `cli_expose_dial_mux_carries_many_connections_over_one_splice` (`crates/relay-cli/tests/cli_expose_dial_mux.rs`) | Compiled `fast-relay` binary | Token issuance, `serve` health, `status`, `revoke`, `cell drain`, `expose`, `dial` real TCP echo round-trip; under quota 1, 16 concurrent ~50 KiB local TCP connections succeed over one default-mux splice (`fast_relay_splices 1`). |
| Unit tests | `relay-proto`, `relay-store`, `relay-core`, `relay-sdk` | Frame serialization, identifier validation, SQLite versioned migrations/sticky routes/reaper/revocation, auth/JWKS cache, Prometheus metrics rendering, Noise XX round-trip/tamper/replay/pin-mismatch/oversize and handshake metadata binding, mux frame boundaries/malformed rejection, window flow control, half-close, reset/session errors, stream limits. |

CI runs a pure-Rust `rust` job with no Node installed
(`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D
warnings`, `cargo test --workspace`), a `cargo-deny` job
(`cargo deny check advisories bans licenses sources`), and a separate `console`
job that installs from public-registry lockfiles and runs
`npm ci --prefix console-web && npm --prefix console-web run build`, then
`ELECTRON_SKIP_BINARY_DOWNLOAD=1 npm ci --prefix console-desktop` and
`npm --prefix console-desktop run build` (TypeScript compilation).

## 10. Known limitations and roadmap

- **Client identity and key distribution**: Noise XX authenticates the host's
  persistent X25519 static key, and dialers can pin it with `--host-pubkey`
  (unpinned dialers use trust-on-first-use). There is no client static identity
  or host-side client pinning, and host public keys must be distributed/pinned
  out of band; key rotation and PKI integration are future work.
- **PostgreSQL store**: implement `RelayStore` on PostgreSQL for multi-region
  Director HA; SQLite is single-node.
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
