English | [简体中文](./architecture.zh-CN.md)

# fast-relay architecture

This document describes how fast-relay is built: the roles, what each credential
opens, the flows on the wire, what is stored, and what is bounded. Code is the
source of truth; module names point at the implementation.

## 1. Roles and topology

| Role | What it does | State it holds |
|---|---|---|
| **Director** | Places hosts, issues leases, records revocations and drains, answers operators. | None of its own. Everything is in the database. |
| **Cell** | Seats hosts, admits dialers, forwards ciphertext between them. | Seats and splices in memory. No key, no database. |
| **Host** (`HostAgent`) | Holds a Control connection to a Cell and joins the splices it announces. | Its X25519 identity and a `host_base` token. |
| **Dialer** (`ClientDialer`) | Resolves an endpoint at a Director and opens a splice on the Cell it names. | A `client_connect` token and, ideally, the host's public key. |

```mermaid
%%{init: {"flowchart": {"curve": "step"}}}%%
flowchart LR
    subgraph control [Control plane]
        DA[Director A]
        DB[Director B]
        PG[(PostgreSQL)]
        DA --> PG
        DB --> PG
    end
    subgraph data [Data plane]
        C1[Cell 1]
        C2[Cell 2]
    end
    H[Host] -->|assign| DA
    D[Dialer] -->|resolve| DB
    C1 -->|heartbeat, verify| DA
    C2 -->|heartbeat, verify| DB
    DA -.->|revoke, drain| C1
    DB -.->|revoke, drain| C2
    H ==>|control, splices| C1
    D ==>|splice| C1
    classDef node fill:#D8DEE9,stroke:#7B8794,color:#2E3440
    classDef store fill:#E5D9C9,stroke:#A3917B,color:#2E3440
    class DA,DB,C1,C2,H,D node
    class PG store
```

A **combined** node runs one Director and one Cell in a process, with SQLite,
and calls between the two are function calls. The **director** and **cell**
roles run them apart. Directors are stateless and active-active: any number of
them share one PostgreSQL database, one signing key and one internal secret.

## 2. Crates

| Crate | Modules |
|---|---|
| `relay-proto` | `claims` (token scopes), `protocol` (HTTP and Control DTOs), `e2ee` and `mux` (frames), `host_proof` (transcript), `seat` (seat feed), `ticket`, `ts_export`. Data and pure validation only. |
| `relay-store` | `txn` (transaction runner), `dialect` + `engine` (one implementation of the rules over SQL primitives), `postgres`, `sqlite`, `seat` and `admission` (pure planners), `url`. |
| `relay-core` | `auth` (authority, key follower), `control_auth` (seat authorization over time), `cell` (`control`, `splice`), `director` (`admin`, `pairing`), `forwarder`, `tls`, `rate_limit`, `ingress`, `readiness`, `config`, `metrics`, `server`. |
| `relay-sdk` | `host`, `client`, `profile` (paired-device profiles and rolling resume), `reconnect` (pacing and termination), `proof`, `e2ee`, `transport`, `mux`, `tunnel`. |
| `relay-cli` | `args`, `serve`, `admin`, `pairing`, `tunnel`. |

## 3. Credentials

Every token is an ES256 JWT with `iss`, `sub`, `iat`, `exp`, `jti` and a `scope`.
The scope is a tagged sum type; what a credential is bound to travels inside its
variant, so one kind can never be mistaken for another by checking an optional field.

| Scope | Issued by | Accepted by | Bound to |
|---|---|---|---|
| `client_connect { endpoint }` | `token issue --scope client` | `POST /v1/resolve` | endpoint |
| `host_base { endpoint }` | `token issue --scope host-base` (30 days by default) | `POST /v1/assign`; a Cell's Control endpoint | endpoint; revocable by `jti` |
| `host_assigned { endpoint, cell_id, route_epoch }` | `POST /v1/assign` | that Cell's Control endpoint | endpoint, Cell, epoch |
| `dialer_lease { lease_id, endpoint, cell_id, route_epoch }` | `POST /v1/resolve` | that Cell's splice endpoint | lease, endpoint, Cell, epoch |
| `admin` | `token issue --scope admin` | admin endpoints | — |

Rules that follow from the types:

- `/v1/assign` accepts `host_base` only. A `host_assigned` ticket travels to a
  Cell in a header; it can never be traded for another ticket.
- A ticket or lease for another Cell is refused (`wrong_cell`), one at another
  epoch is stale (`409`).
- A token is expired from the second named by `exp`.

**Keys.** A Director signs with one key and also accepts the keys listed under
`verify_key_paths`, which is how a key is rotated. `GET /v1/jwks.json` publishes
the signing key first. A configured key file that is missing or empty is an
error; only a single node with no configured key generates one, once, with
owner-only permissions. Cells follow the published set (`JwksVerifier`):

- `Unloaded` (never fetched): retry with a short, doubling pause
  (`jwks_initial_backoff_*`), so a Cell started before its Director is ready
  about as soon as the Director answers.
- `Loaded`: refresh in the background; after a failed fetch wait
  `jwks_retry_cooldown_ms`. A cached set is trusted for `jwks_max_stale_ms`
  after it was last served, which must cover `jwks_refresh_interval_ms` plus
  `jwks_request_timeout_ms`: otherwise a Cell would go stale, and not ready,
  before each refresh its Director answers.
- A token whose key is not in a set the Director did serve is refused
  (`unknown_key`). When no fresh set could be obtained the token is *not judged*
  (`keys_unavailable`, 503): callers retry instead of discarding a credential.
- An answer that is not a well-formed, non-empty ES256 key set never replaces
  the last good one. Concurrent verifications share one fetch.

**Device pairing and rolling resume.** In front of the JWT core, a device can
be paired with a one-time invite and then renew short-lived scoped JWTs without
another operator-issued token. `POST /v1/pair/redeem` consumes a Host or Client
invite and returns the device record, an initial resume secret at version 1 and
a short-lived JWT. `POST /v1/pair/refresh` accepts only `device_id` and the
resume secret (never a JWT) and returns a fresh JWT, plus a new resume secret
and version whenever the Store rotated the current key or recovered from the
grace key. Paired Hosts can issue Client invites for their own endpoint
(`POST /v1/pair/invites`); operators manage invites and devices through
`POST/GET /v1/admin/pair/invites`, `GET /v1/admin/devices` and
`POST /v1/admin/devices/{device_id}/revoke`. Store tables `pairing_invites`,
`endpoint_hosts` and `paired_devices` hold only SHA-256 hashes of invite codes
and resume secrets, never JWTs or plaintext secrets. Presenting a retired key
older than the grace window is refused with `401` and does not mutate or revoke
the device. Clients and the SDK keep a local profile
(`~/.fast-relay/profiles/<name>.json`, mode `0600`) with the current resume key
and the fallback key it was obtained with; a `401` retries with the fallback,
and a lower or equal version is never adopted. `--profile <name>` on `expose`
and `dial` enables automatic renewal; `--token` still works unchanged.

## 4. Seating a host

### 4.1 Placement (`POST /v1/assign`)

A host with a Director asks where to go. In one transaction the Director locks
the endpoint's epoch row, keeps the current route or picks a Cell, and records a
ticket lease.

- A route is **sticky**. A renewal (`reconnect: false`) always names the
  current Cell and epoch. A reconnect keeps them too while that Cell is live and
  not draining; otherwise the host is moved and the epoch rises by exactly one.
- Candidates are the healthy, ready, non-draining Cells that admit the host
  (§7.3), below `max_hosts` and capacity. The one with the fewest assigned
  hosts wins, then the lowest load, then a rendezvous hash, so idle hosts
  spread instead of piling onto the first Cell. A Cell's hosts are counted
  from the routes, and counted again under the chosen Cell's placement lock
  before the route is written, so placements of different hosts that run
  together cannot put more than `max_hosts` on it.
- No admissible Cell, or all of them full, is `503` with `Retry-After`: a host
  never treats it as a verdict on its credential.
- The epoch only grows: it is the maximum of the durable row and any epoch a
  Cell reported for a seat, plus one.

### 4.2 Control handshake (`GET /v1/control`)

```mermaid
%%{init: {"sequence": {"mirrorActors": false}}}%%
sequenceDiagram
    participant H as Host
    participant C as Cell
    H->>C: upgrade with token (host_base or host_assigned)
    H->>C: Hello { endpoint, host_public_key, previous_generation }
    C->>H: HostChallenge { origin, cell, nonce, window, Noise NK message 1 }
    H->>C: HostChallengeAck { Noise NK message 2 }
    C->>H: HelloAck { generation, auth_expires_at }
    C-->>H: OpenSplice { splice_id, conn_ticket, generation }
    H-->>C: AuthRefresh { token }
    C-->>H: AuthRefreshAck { outcome, auth_expires_at, state }
```

The Cell opens a Noise `NK` exchange against the key the host announced. The
prologue is a length-prefixed transcript of the Cell's origin and id, a nonce,
the challenge id and validity window, the token's subject, the endpoint, the
host key, the route epoch and the generation being replaced
(`HostProofTranscript`). Only the holder of the key, looking at the same
transcript, produces an answer the Cell accepts.

- The host builds the transcript from the origin **it dialled**, and refuses a
  challenge that claims another one or lies outside a ±30 s clock window. A relay
  forwarding another Cell's challenge gets no usable answer. This is why a
  Cell's `advertise_url` must be the URL hosts connect to.
- Nothing about the current holder of a seat changes until the proof verified.
  A failed or abandoned handshake leaves the seated host serving.
- A proven host replaces the previous holder, which is closed with `4009`, and
  dialers still waiting for the replaced connection are closed rather than left
  hanging. Each seat gets a new **generation**.
- Why a host closed during the handshake is counted from a fixed set
  (`clock_skew`, `origin_mismatch`, `proof_refused`, `other`); its text is never
  recorded.
- A `host_base` token presented directly is checked against the Director's
  token revocations before the upgrade.

### 4.3 Seat feed and fencing

Cells tell Directors which hosts they seat inside heartbeats, as a **seat feed**:
a cursor (`incarnation`, `seq`) and either a full snapshot or the changes since.
A new incarnation or a gap in the sequence makes the Director ask for a snapshot;
a snapshot larger than one page continues as joins. Seat changes trigger an early
heartbeat, so a dialer can resolve a host within milliseconds of it being seated.

When a host is seated on a new Cell at a higher epoch, the Director tells the old
Cell in its next heartbeat answer which seat is **fenced**, and the old Cell
closes it with `4409`. Seats of a Cell that stopped heartbeating are unverifiable,
never assumed gone; they are removed after `dead_cell_retention_ms`.

### 4.4 Authorization over time (`control_auth`)

A seat is authorized by the credential that opened it.

| Phase | When | Effect |
|---|---|---|
| Active | until the credential's expiry | new splices start |
| Drain-only | for `expired_auth_grace_ms` after it | existing splices continue, none start |
| Closed | after the grace | Control closed with `4401` |

A host renews in place with `AuthRefresh`. The token must be bound to the same
subject, endpoint and epoch; anything else closes the seat at once. Replaying a
renewal changes nothing, and an older token never shortens a seat. If the Cell
could not judge a renewal because no verification key was available, the seat
is **held** past its grace, once per credential and for at most
`keys_unavailable_grace_ms` (less a random amount), so a key outage does not make
every host reconnect in the same instant.

The SDK host renews about two thirds into a ticket's life by asking the Director
(`reconnect: false`) and sending the new ticket in-band; it never reconnects to
renew.

### 4.5 When a host moves (`reconnect`)

The host sends a ping every `ping_interval` and records when it last received
anything. After `control_silence_timeout` without a frame it treats the seat as
lost, which is the only way to notice a Cell that vanished without closing.

| What happened | What the agent does |
|---|---|
| Director refuses the host's own credential (401/403) | stops: `TerminationReason::CredentialRefused` |
| A fixed Cell refuses the host's own credential | stops, same reason |
| A Cell the Director chose refuses its ticket | asks the Director again (spread ≤ 2 s) |
| Drain (`Drain` message, `4002`, 503 `cell_draining`) | moves; the old connection stays until its splices end (spread ≤ 10 s) |
| Superseded (`4009`) | waits at least 30 s: two hosts on one endpoint do not evict each other in a loop |
| Silence, transport error, `4408`, `4409`, 5xx | reconnects (spread ≤ 3 s) |

Waits are jittered and back off up to five minutes; only a connection that lived
a minute resets the backoff. A `Retry-After` is a floor that later failures
cannot shorten, with jitter on top. `HostHandle::wait_terminated()` resolves with
the reason, and `fast-relay expose` exits non-zero for every reason but shutdown.

## 5. Reaching a host

### 5.1 Resolve (`POST /v1/resolve`)

The Director finds the endpoint's route and seat and issues a `dialer_lease`
token (`lease_ttl_secs`) bound to the lease, endpoint, Cell and epoch, recording
the lease. An unknown endpoint is `404`; a host that is offline or whose Cell is
not serving is `503` with `Retry-After`.

### 5.2 Splice lifecycle (`cell::splice`)

```mermaid
%%{init: {"flowchart": {"curve": "step"}}}%%
flowchart LR
    A[Verify lease token] --> B[Reserve slot]
    B --> C[Director verifies lease]
    C --> D[Upgrade]
    D --> E[OpenSplice to host]
    E --> F[Host joins with ticket]
    F --> G[Forward ciphertext]
    classDef step fill:#D8DEE9,stroke:#7B8794,color:#2E3440
    class A,B,C,D,E,F,G step
```

- **The slot comes first and is owned.** `reserve` takes the per-endpoint and
  per-Cell slot before the lease is checked with the Director, so a revocation
  racing the check finds the splice. The slot is a `SpliceSlotGuard`; dropping
  it, on any path, gives the slot back: a refused lease, a refused or aborted
  upgrade, a cancelled handler, a host that never joined, a replaced or departed
  host, revocation, drain, or the splice ending.
- **Joining needs a one-time ticket.** `OpenSplice` carries a random
  `conn_ticket` and the seat generation. The host presents both as headers on
  `/v1/splice/host`; the ticket is compared in constant time, works once, and
  only while the Control connection it was sent on is still the seat. Joining a
  splice never depends on the lifetime of a JWT.
- **Early data.** What the dialer sends before the host joined is held, in
  order, up to one direction's byte window, and delivered first.
- **Close codes pass through.** A peer's normal close and application codes
  reach the other side unchanged.

### 5.3 Forwarding and backpressure (`forwarder`)

Each direction reads frames into a bounded queue (`splice_queue_frames`,
`splice_queue_bytes`) and writes them to the other side. When the sink is slow
the queue fills and the source is simply not read, so TCP pushes back on the
sender. A frame gets as long to leave as `splice_min_drain_bytes_per_sec` allows
for its size, and never less than `splice_wedged_timeout_ms`: a large frame over
a slow link is fine, a link that stopped is closed with `4429`. A process-wide
`ProcessQueuedByteBudget` (`process_queued_bytes`) caps what all splices queue
together; past it a splice is closed rather than the process growing.

### 5.4 End-to-end encryption (`relay-sdk::e2ee`)

Dialer and host run Noise `XX` (`Noise_XX_25519_ChaChaPoly_SHA256`) through the
splice. The prologue and the handshake payload bind the protocol version, the
framing mode and the splice id, so a handshake cannot be moved to another splice
or have its mode relabelled. The host's static key is its persistent identity;
a dialer with a pin rejects any other key (`HostKeyMismatch`). After the
handshake each direction is a stream of AEAD records of at most 32 KiB; an
altered, replayed or reordered record fails to open. The Cell never has a key.

### 5.5 Multiplexing (`mux_v1`)

Inside the encrypted records, frames `Open`, `Data`, `Fin`, `Reset`,
`WindowUpdate` and `GoAway` carry logical streams opened by the dialer. Each
stream has a 256 KiB window, can be closed in one direction while the other
keeps flowing, and can be reset without touching its neighbours. A peer that
sends past a window loses that stream; a frame that breaks the protocol ends the
session. A raw splice has no half-close: it ends for both directions when either
side finishes, after delivering what was already sent.

## 6. Revocation

`POST /v1/admin/revoke` names an endpoint or a lease.

1. The revocation is committed to the database first. From then on the lease is
   refused everywhere.
2. The Director pushes it to every healthy Cell, `revoke_concurrency` at a
   time, each under `revoke_cell_timeout_ms`. The pushes are detached from the
   request: it answers after `revoke_budget_ms` at the latest and lists the
   Cells that had not confirmed (`unconfirmed_cells`), among them every Cell
   that was not healthy and was not pushed to.
3. Every heartbeat carries a window of the leases the Cell is running. The
   answer names those that were revoked, and the Cell closes them (`4001`). A
   lost push is therefore applied within a few heartbeats. Revoked is told apart
   from merely expired, so a long-running splice whose lease expired is not cut.
   The verdict is read from the lease row while it exists. An endpoint
   revocation also ends splices whose lease had already expired or whose row is
   gone; only for those are the issue and revocation times compared, because
   the two are stamped by different Directors' clocks and say nothing reliable
   about a lease issued within moments of the revocation.

Revoking an endpoint ends its splices and leases but leaves the host seated.
`POST /v1/admin/tokens/revoke` revokes a `host_base` credential by `jti`:
Directors refuse it at `/v1/assign`, and Cells check it when it is presented
directly or as a renewal. Revocations are kept for `revocation_retention_ms`,
and with them the lease rows they are judged against.

## 7. Drain, readiness and admission

### 7.1 Drain

`POST /v1/admin/cells/{id}/drain` with an optional `grace_ms` (otherwise
`drain_default_grace_ms`, which may be unset for "no deadline") is recorded in
the database, pushed to the Cell, and repeated in every heartbeat answer.

- A draining Cell refuses new hosts and dialers (`503 cell_draining`) and is
  not ready. Directors place nothing on it and resolve nothing to it.
- Its hosts are told (`Drain`) and move; splices they carry keep running.
- At the deadline remaining splices close with `4002` and seats are closed.
- Every drain and undrain is a new **drain generation**, incremented in the
  statement that records the decision and carried by the push and by every
  heartbeat answer. The two paths can deliver decisions in either order: the
  answer to a heartbeat sent before an undrain may arrive after the undrain
  push. A Cell drops a decision older than the one in force, so a lifted drain
  is never applied again and a fresh drain is never lifted by a stale answer.
  The same decision arriving twice changes nothing. (A Cell starts at
  generation 0 and takes the Director's on its first heartbeat.)
- The deadline timer is one cancellation token replaced under the same lock as
  the drain state, so a push and a heartbeat arriving together cannot leave a
  stale timer or lose the deadline. `undrain` cancels it.
- Drain answers count splice leases only; a host's control ticket is not a splice.

### 7.2 Readiness

`/healthz` says the process is alive. `/readyz` says it can do its job: a
Director's store answers a ping; a Cell has usable verification keys and is not
draining. The Director's probe runs one at a time under `readiness_timeout_ms`;
callers that arrive meanwhile share its verdict, which is stamped when the probe
finishes and reused for `readiness_cache_ms`. Twenty probes during a database
outage cost one short ping, not twenty pool timeouts in a row.

### 7.3 Admission states

Each Cell is `general` (any host), `existing_only` (keeps its hosts, gets no
others) or `migration_only` (gets only hosts moving off another Cell). An
operator changes the membership as a whole with a compare-and-set on the
generation and membership fingerprint it read (`/v1/admin/admission`), keyed by
an idempotent attempt id. A retired Cell is never reopened by a later change.

## 8. Storage (`relay-store`)

Tables: `cells`, `seats`, `route_epochs`, `routes`, `leases`, `revocations`,
`revoked_tokens`, `admission_selector`, `admission_intents`,
`pairing_invites`, `endpoint_hosts`, `paired_devices`. Migrations are applied
by `sqlx::migrate!` for each backend (pairing adds `0002_pairing.sql`).

The rules are written once, in `engine`, over the SQL primitives of a `Dialect`.
PostgreSQL and SQLite implement the primitives; a contract suite runs every rule
against both.

**Transaction runner (`txn`).** Every rule runs through one runner:

- A serialization failure, deadlock or lock timeout retries the whole
  transaction, a bounded number of times. A stale cached plan does too.
- A reply that was lost (timeout, broken connection) **poisons** the
  transaction: nothing is committed afterwards, even if the code caught the
  error and carried on, and the connection is destroyed rather than reused. A
  lost `COMMIT` reply is an unknown outcome: no rollback, no retry.
- After-commit hooks run once, only after a real commit, and those of a retried
  attempt are dropped.

**Locking.** The per-endpoint mutex is its `route_epochs` row; rows are locked
in primary-key order. A heartbeat costs a fixed number of statements whatever
the number of endpoints (set operations with `unnest`). Maintenance takes an
advisory lock, so one Director runs it at a time, and skips rows a heartbeat
holds instead of waiting on them.

**Maintenance** removes the placements of Cells that stayed away past
`dead_cell_retention_ms`, revocations past their retention, and expired leases
that no retained revocation is judged against.

## 9. Configuration

`ServerConfig` is declared once (`config_schema!`): each setting has a type, a
default and a doc line, from which the TOML layer, the environment layer, the
command-line flags and `config.example.toml` are all derived. Layers are applied
in order — defaults, file, environment, command line — and the result is
validated as a whole (`validate`): every bound, and what a role cannot honour.

- `combined` must not name a `director_url`.
- `director` needs `internal_secret` and carries no traffic settings.
- `cell` needs `director_url` and `internal_secret`, and holds no store or key.
- A PostgreSQL store needs an explicit `signing_key_path` and `internal_secret`:
  Directors that each generated a key would refuse one another's tokens.
- A database URL with an unknown scheme is an error, never a file path. Its
  password is redacted wherever the URL is shown.

## 10. Edges

- **TLS (`tls`).** The accept loop only accepts TCP. Each handshake runs in its
  own task under `tls_handshake_timeout_ms`, at most `max_tls_handshakes` at a
  time, and hands the finished connection to the server.
- **Rate limiting (`rate_limit`).** A global and a per-address token bucket run
  before authentication. Health, readiness, metrics, keys and Cell-to-Director
  calls are exempt. The client address comes from a verified ingress header, or
  from `X-Forwarded-For` read right to left through `trusted_proxies`.
- **Ingress header (`ingress`).** A TLS-terminating front may add
  `x-fast-relay-ingress: v1 <name> <origin> <client-ip> <unix-seconds> <hmac>`,
  signed with a secret from `ingress_secrets`. It is trusted only when the MAC
  verifies within two minutes; otherwise the request is treated exactly as if
  the header were absent.
- **Limits.** `max_request_body_bytes` for ordinary requests,
  `heartbeat_body_bytes` for heartbeats, 32 KiB + tag per splice frame, 64 KiB
  per Control message, `max_splices_per_endpoint`, `cell_capacity`,
  `cell_max_hosts`, and at most 2000 seats and 2000 leases per heartbeat.
- **CORS and UI.** `cors_origins` is an explicit allow-list, no wildcard.
  `ui_dir` serves a built console at `/ui` with a content security policy,
  `X-Frame-Options: DENY`, `nosniff`, and immutable caching for hashed assets.

## 11. Observability

`GET /metrics` (OpenMetrics). Gauges: `fast_relay_controls`,
`fast_relay_splices`, `fast_relay_splice_queued_bytes`. Counters:
`splices_created`, `splice_bytes_relayed`, `splice_ends{kind}`, `revocations`,
`kicked_splices`, `revoke_unconfirmed_cells`, `resolve`, `assigns{kind}`,
`heartbeats`, `drains`, `host_timeouts`, `rate_limited{kind}`,
`tls_handshakes{kind}`, `control_handshakes{kind}`, `control_auth_expiry{kind}`,
and the histogram `resolve_duration_seconds`. Every label value comes from a
fixed set. The Director proxies a Cell's metrics to operators at
`/v1/admin/cells/{id}/metrics`.

Request logs are one span per request; a 5xx answer is not logged a second time
as an error. Background tasks log when they start failing and when they recover,
not on every attempt.

## 12. Limits of the design

- A dialer that does not pin the host key trusts the relay.
- Directors compare heartbeat times written by one another; their clocks must
  agree well inside `cell_timeout_ms`.
- The Director knows live splices per Cell, not per lease. The console's
  per-lease "live" marking is inferred from the route and the Cell's count.
- A raw splice cannot half-close. Use `mux_v1` for protocols that need it.
- Control protocol 2 and its token format do not interoperate with earlier
  builds; see the upgrade note in the README.

## 13. Formal models

`spec/tla/` holds TLA+ models of placement and fencing, Cell evacuation,
revocation, the admission selector, the key follower, and device pairing by
one-time invite with a rolling resume key, written against the functions named
above and checked by TLC in CI. Its README maps each model onto the code, lists
what each proves and assumes, and names the tests that hold the code to them.
