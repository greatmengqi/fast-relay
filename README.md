English | [简体中文](./README.zh-CN.md)

# fast-relay

Zero-inbound, end-to-end encrypted blind relay control & data plane in Rust.

`fast-relay` lets a private service (the **host**) expose a local TCP target without
opening any listening port on the host network. The host dials out to a relay
**Cell**, clients ask the **Director** for a short-lived lease, and the Cell splices
the two WebSocket connections while only ever seeing ciphertext frames. Per-splice
E2EE keys are negotiated directly between host and client.

- **Zero inbound on the host**: hosts only make outbound WebSocket connections.
- **Blind relay**: after a small JSON handshake, Cells forward ChaCha20-Poly1305
  ciphertext records and never hold data-plane keys or plaintext.
- **Single-splice multiplexing (`mux_v1`)**: one E2EE splice can carry many
  concurrent logical TCP streams with independent flow control, half-close,
  and per-stream reset. Legacy raw single-stream clients still negotiate `raw`
  automatically, and the Cell remains completely blind to streams and frames.
- **Capability security**: ES256 (P-256) JWTs bound to one scope and one endpoint,
  short-TTL leases bound to one Cell, real-time revocation, drain, and quotas.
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
| `relay-sdk` | `crates/relay-sdk` | `HostAgent`, `ClientDialer`, `MuxSession`/`MuxStream`/`MuxTunnel`, X25519/HKDF/ChaCha20-Poly1305 record layer, WebSocket TLS setup. |
| `relay-cli` | `crates/relay-cli` | `fast-relay` binary: `serve`, `status`, `revoke`, `cell drain`, `token issue`, `expose`, `dial`. |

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
```

Environment variables: `FAST_RELAY_DIRECTOR`, `FAST_RELAY_ADMIN_TOKEN`,
`FAST_RELAY_DATA_DIR`, `FAST_RELAY_LOG_FORMAT` (`text` or `json`),
`FAST_RELAY_INTERNAL_SECRET`, `FAST_RELAY_ADMIN_SECRET`,
`FAST_RELAY_HOST_TOKEN`, `FAST_RELAY_CLIENT_TOKEN`, `RUST_LOG`.

## CLI reference

| Command | Description |
| --- | --- |
| `fast-relay serve [--config file.toml]` | Start a `combined`, `director` or `cell` server; Ctrl-C shuts down gracefully. |
| `fast-relay status` | `GET /v1/admin/status`; prints JSON (cells, routes, active leases, revocation counters). |
| `fast-relay revoke (--endpoint <id> \| --lease <id>) [--reason <text>]` | Revoke leases and kick in-flight splices in real time. |
| `fast-relay cell drain <cell-id> [--deadline-ms <ms>]` | Mark a Cell draining; optional deadline closes remaining splices. |
| `fast-relay token issue --scope client\|host\|admin [--endpoint <id>] [--subject <s>] [--ttl <secs>]` | Mint an ES256 capability token from `<data-dir>/signing-key.pem`. |
| `fast-relay expose --endpoint <id> --target <host:port> --cell <ws-url> --token <host-token> [--max-streams <n>]` | Run a `HostAgent`: Control connection + E2EE splice host; serves both `mux_v1` and `raw` clients. |
| `fast-relay --director <http-url> dial --endpoint <id> --listen <host:port> --token <client-token> [--mode mux\|raw] [--max-streams <n>]` | Local TCP listener; default `mux` shares one lazily connected splice across local connections, `raw` resolves and dials one splice per connection. |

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

`crates/relay-cli/tests/cli_admin_smoke.rs` and `cli_expose_dial_smoke.rs`
additionally execute the compiled `fast-relay` binary for `serve`,
`token issue`, `status`, `revoke`, `cell drain`, `expose`, and `dial`.

## Protocol and API surface

- HTTP (Director): `POST /v1/cells/heartbeat`, `POST /v1/resolve`,
  `GET /v1/admin/status`, `POST /v1/admin/revoke`,
  `POST /v1/admin/cells/{cell_id}/drain`, `GET /v1/jwks.json`, `GET /healthz`,
  `GET /metrics`, `POST /v1/internal/leases/verify` (internal secret).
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
- E2EE record layer: X25519 ephemeral exchange in JSON handshake frames, HKDF-SHA256
  per-direction keys salted with both public keys, the splice id and the
  negotiated framing mode tag, ChaCha20-Poly1305 with 96-bit deterministic
  counter nonces and splice-bound AAD. Max plaintext chunk is 32 KiB.
- Framing mode negotiation: `ClientHello`/`ServerHello` carry `mode`
  (`raw` or `mux_v1`; a missing field decodes as `raw` for legacy peers). The
  host echoes the requested mode, the dialer rejects a mismatch instead of
  silently downgrading, and the mode tag is bound into the HKDF transcript
  salt.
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
  frames are plaintext JSON metadata (version, splice id, ephemeral X25519 public
  key); application payloads are encrypted before they reach the Cell, and the
  Cell's traffic observer in tests confirms plaintext markers never appear in
  relayed frames.
- **E2EE is not endpoint-authenticated in V1.** There is no long-term host identity
  key, pairing or key pinning yet. The handshake provides confidentiality and
  forward secrecy against passive network observers, and binds records to the
  splice id against cross-splice replay, but a **malicious or compromised Cell**
  sits in the handshake path and could active-MITM the X25519 exchange. Treat the
  Cell as trusted for integrity and authenticity in V1; host authentication is a
  planned follow-up.
- **Transport encryption is deployment-dependent.** The servers accept `ws://`
  and `http://` for local development and also support `wss://`/`https://`. In
  production, put Cells/Director behind TLS termination or use `wss`/`https`;
  otherwise bearer tokens and the internal secret travel in plaintext.
- **Secrets**: the ES256 signing key is stored at `<data_dir>/signing-key.pem`
  with owner-only permissions on Unix and should be protected like a root
  credential. `internal_secret` is required in separated roles to authenticate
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
  both `max_splices_per_endpoint` and `--max-streams` for your workload. There
  is no distributed rate limiter or per-token rate limiting in V1.
- **Observability**: `/healthz`, `/metrics` and `/v1/jwks.json` are unauthenticated
  (Prometheus metrics contain counters only, no payloads or tokens). Restrict
  network access accordingly.
- **Storage**: SQLite stores Cell records, routes, lease metadata (ids, endpoint,
  Cell, subject, timestamps, revocation timestamps) and revocation reasons; it
  does not store payloads or private application data. The `RelayStore` trait is
  intentionally object-safe so a PostgreSQL backing store can be substituted.

## License

Apache-2.0. See [LICENSE](LICENSE).
