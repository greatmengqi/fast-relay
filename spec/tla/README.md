English | [简体中文](./README.zh-CN.md)

# TLA+ specifications of the high-availability protocols

Six executable TLA+ models of the control-plane protocols that keep fast-relay
correct when several stateless Directors share one Store and Cells fail, drain
and restart. Five of them follow the Rust code: the header names the functions
the model was written from, its variables are the rows and fields those
functions read and write, and every protocol rule it depends on is a switch
that can be turned off. TLC checks each model exhaustively inside a bounded
configuration, and checks 38 mutants: the same model with one rule off, which
TLC must reject with a counterexample.

| Model | Protocol | Distinct states | Mutants caught |
|---|---|---:|---:|
| [`RouteEpochFencing`](./RouteEpochFencing.tla) | placement, route epochs, seat fencing, lease judging | 68,736 | 4 |
| [`CellEvacuation`](./CellEvacuation.tla) | drain generations, migration, capacity, deadline, undrain | 74,942 | 6 |
| [`RevokeConvergence`](./RevokeConvergence.tla) | revocation push, heartbeat reconciliation, retention | 171,249 | 7 |
| [`AdmissionSelectorCAS`](./AdmissionSelectorCAS.tla) | compare-and-set on the Cell admission selector | 52,494 | 5 |
| [`JwksKeyRotation`](./JwksKeyRotation.tla) | key rotation and the Cell-side key follower | 31,390 | 6 |
| [`DevicePairingAndRollingResume`](./DevicePairingAndRollingResume.tla) | device pairing by one-time invite, the rolling resume key | 370,091 | 10 |

## Running

```sh
bash scripts/run-tla-check.sh                  # 6 models and 38 mutants
bash scripts/run-tla-check.sh CellEvacuation   # one model and its mutants
```

It needs Java 11 or newer and `curl`. The first run downloads `tla2tools.jar`
v1.8.0 from the `tlaplus/tlaplus` release into `$TMPDIR/fast-relay-tla` and
verifies its SHA-256; no binary is committed. The whole suite takes about a
minute and a half on a laptop.

| Variable | Meaning |
|---|---|
| `JAVA` | Java binary; defaults to `java` on `PATH` |
| `TLA_CACHE_DIR` | where `tla2tools.jar` is kept |
| `TLA_WORKERS` | TLC worker threads for the passing models; defaults to `auto` |
| `TLA_LOG_DIR` | keep the full TLC output of every run there |

The run ends with `TLA+ check: PASS (44 runs)`, or with `FAIL` and the tail of
the TLC output of each failed run. `.github/workflows/tla.yml` runs the same
script on Temurin JDK 17 whenever `spec/tla/`, the script or the workflow
changes.

## How a model is checked

Every protocol rule a model depends on is a boolean constant.

- `<Model>.cfg` sets every rule to `TRUE`. TLC must find no invariant
  violation, no property violation and no deadlock.
- `<Model>_Buggy_<Rule>.cfg` changes exactly one constant and names, on its
  `\* EXPECT:` line, the property TLC must report as violated. The script
  fails unless TLC reports that property with a counterexample trace. A mutant
  is checked on one worker, so a safety counterexample is the shortest one and
  the same on every run; a liveness counterexample is a lasso whose length may
  vary.

Properties come in three kinds:

- **invariant**: a predicate on states;
- **action**: `[][...]_vars`, a safety property about single steps, used when
  the property is about what a step may do;
- **temporal**: a liveness property. It holds under the weak fairness stated
  in the model's `Fairness` formula and nothing more.

## How the models and the code are kept together

1. **Traceability.** The header of each `.tla` file lists the functions it
   follows, and each section below maps variables and rules onto them.
2. **Mutants.** A rule that is off in a `_Buggy_` configuration is a guard in
   the code; the counterexample is what removing that guard would allow.
3. **Conformance tests.** Randomized walks drive the real store, Cell and key
   follower, keep their own account of what happened, and check the models'
   properties after every step. Each was verified to fail when the guard it
   stands for is removed from the code.

| Test | Holds the code to |
|---|---|
| `relay-store/tests/spec_conformance.rs` `routes_keep_the_invariants_of_route_epoch_fencing` | `MonotonicEpoch`, `RouteWithinHighWater`, `EpochNamesOneCell`, `NoSplitBrainAdmission`, the fencing rule of `join_effects`, `ExactCapacityAccounting` |
| … `drain_decisions_keep_the_generation_order_of_cell_evacuation` | one generation per decision, answered by every heartbeat |
| … `reconciliation_keeps_the_invariants_of_revoke_convergence` | `NoFalseEvictionOfUnrevokedSplice` and the safety half of `RevokedLeaseEventuallyClosed`, under clock skew |
| … `selector_changes_keep_the_invariants_of_admission_selector_cas` | every property of `AdmissionSelectorCAS` |
| `relay-store/tests/pairing.rs` `randomized_walk_keeps_tla_invariants` | every invariant of `DevicePairingAndRollingResume` and its single-step rules, on SQLite and PostgreSQL; `relay-core/tests/pairing.rs`, `pairing_postgres.rs`, `relay-sdk/tests/profile.rs` and `relay-cli/tests/cli_pairing.rs` drive the HTTP, two-Director and dual-slot client paths |
| `relay-store/tests/store_contract.rs` `concurrent_placements_of_different_hosts_never_exceed_max_hosts` | `ExactCapacityAccounting` under concurrency |
| … `revocation_reconcile_trusts_the_lease_row_over_clocks` | the rules `ReconcileReadsLeaseRow` and `PurgeKeepsJudgedRows` |
| `relay-core/tests/drain_ordering.rs` (4 tests) | `ApplyDecision`, `NoPostUndrainEviction` |
| `relay-core/src/test/auth.rs` `the_key_follower_walks_in_step_with_the_jwks_key_rotation_model` | the verifier's state, field by field, and every invariant of `JwksKeyRotation` |
| `relay-core/src/test/config.rs` `a_cached_key_set_is_trusted_at_least_until_the_refresh_that_replaces_it` | the configuration `FreshWhileAnswered` needs |

The store tests run on SQLite always and on PostgreSQL when
`FAST_RELAY_TEST_POSTGRES_URL` is set, as CI does.

`DevicePairingAndRollingResume` is held to its Store and API code by the
randomized walk in `relay-store/tests/pairing.rs`, which runs on SQLite and
PostgreSQL, by the HTTP tests in `relay-core/tests/pairing.rs` and
`pairing_postgres.rs`, and by the dual-slot client tests in
`relay-sdk/tests/profile.rs` and `relay-cli/tests/cli_pairing.rs`. Its section
maps each rule to the Store statements and the Rust functions that carry it.

## RouteEpochFencing

One endpoint and its Host, placed by two Directors.

| Model | Code |
|---|---|
| `route`, `highWater` | `routes` row, `route_epochs.epoch` |
| `storeSeat[c]` | `seats` row and its `fenced_at_ms` |
| `healthy[c]`, `draining[c]` | `cell_is_live`, `cells.draining` |
| `cellSeat[c]` | `SeatEntry.route_epoch` in `cell/mod.rs` |
| `AssignRead`, `AssignFinish` | `Engine::assign_route`: the unlocked read, `keeps_placement`, then `assign_tx` under `lock_endpoints` |
| `HostConnect` | `control_terms`, `CellState::seat` |
| `Resolve`, `Splice` | `resolve_route`; `CellState::reserve` and `judge_lease` |
| `ReportSeat`, `DeliverReport`, `CloseFenced` | the seat feed, `join_effects`, `fenced_seats` in `heartbeat_once` |
| `PurgeDeadCell` | `purge` |

A placed Host whose Cell is live and not draining is answered from an unlocked
read. Otherwise the endpoint's mutex is taken, the Host is moved and the epoch
becomes `max(high water, route epoch) + 1`. A Cell seats a Host on a signed
ticket bound to that Cell and does not ask the Director, so a ticket for a
placement that has moved on is found when the seat is reported: it is fenced
and the Cell closes it. A splice is admitted only after the Director judged its
lease against the route.

Bounds: 2 Directors, 2 Cells, 1 Dialer, 1 crash or wrong suspicion, each Cell
drained at most once and never the last one, 2 seat reports in flight.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `MonotonicEpoch` | action | the high-water mark never falls; a route is never replaced by one at a lower epoch, and one on another Cell comes at a strictly higher epoch |
| `RouteWithinHighWater` | invariant | the route never runs ahead of the epochs issued |
| `EpochNamesOneCell` | invariant | no two tickets, leases, seats, reports or reads name different Cells at the same epoch |
| `NoSplitBrainAdmission` | invariant | whenever a splice can be admitted, it is by the `(cell, epoch)` the route names at that moment |
| `HostEventuallyServed` | temporal | the Host ends up seated where the route says, on a Cell that is running, live and not draining |
| `EventualFailover` | temporal | a draining Cell ends up with neither the route nor the Host; with `MonotonicEpoch`, the Host is then seated at a strictly higher epoch |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `AssignWithoutEndpointLock` | a move reads and writes under the endpoint's mutex | `EpochNamesOneCell` | 5 states |
| `VerifyIgnoresEpoch` | `judge_lease` requires the current `(cell, epoch)` | `NoSplitBrainAdmission` | 9 states |
| `StaleSeatReportTakesRoute` | a reported seat takes the route only above its epoch | `MonotonicEpoch` | 9 states |
| `DrainLeavesHostSeated` | a draining Cell tells its Host to ask for a placement | `EventualFailover` | lasso |

Abstractions: a seat is named by its epoch, not by the Cell's generation
counter; a seat report is applied whatever its order, which covers a delayed
page and a stale snapshot; failure detection is an event of the Store, right or
wrong; the Cell's own draining flag is the Store's; judging a lease and
registering the splice are one step.

## CellEvacuation

The evacuation of one Cell, the Source.

| Model | Code |
|---|---|
| `decision` | `cells.draining`, `cells.drain_generation`, written by `set_drain` with `RETURNING` |
| `inbox` | `CellDrainRequest.generation` (push) and `HeartbeatResponse.drain_generation` |
| `applied`, `timer` | `Drain { draining, generation, timer }` in `cell/mod.rs` |
| `ApplyDecision`, `TimerFire` | `CellState::set_drain`, `finish_drain` |
| `route`, `other[c]`, `Hosts(c)` | `routes`; `assigned_routes` is counted from them |
| `MoveRead`, `MoveCommit` | `assign_tx`: `candidates`, then `lock_host_slots` and the route write |
| `HostConnect` | `CellState::seat` (`cell_draining`, `cell_full`) |
| `AdmitSplice` | `CellState::reserve`, `judge_lease` |
| `ReportSeat`, `DeliverReport` | `join_effects`, `fenced_seats` |

Every drain and undrain is recorded first and gets the next generation in the
statement that records it. It reaches the Source as a push and in every
heartbeat answer, in any order and any number of times; the Source drops a
decision older than the one in force. A Host is moved by the same placement as
any other Host: nothing is reserved ahead. A Cell's hosts are counted from the
routes, and counted again under the Cell's placement lock before the route is
written. A Target that dies before the Host is seated is left by the next
placement, back to the Source if it is live and no longer draining, or to
another Cell.

Bounds: 3 Cells taking 1 Host each, 1 splice per Cell, 2 drain decisions
(a repeated drain included), 1 fault (crash, closure or another Host arriving),
1 seat report in flight.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `NoPostUndrainEviction` | invariant | a deadline only closes splices on behalf of the newest decision the Source has been shown; the timer of a drain that was undrained or replaced never does |
| `NoStaleSourceResurrection` | action | a late seat report never reinstates an older `(cell, epoch)` |
| `ExactCapacityAccounting` | invariant | no Cell is given more Hosts than it takes, however placements interleave |
| `NoNewAdmissionWhileDraining` | action | no step opens a splice on the Source while it drains |
| `EventualCellQuiescence` | temporal | a Source that stays draining ends up with no splice, no seat and no route |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `StaleDecisionReapplied` | `set_drain` drops a decision below the generation in force | `NoPostUndrainEviction` | 10 states |
| `UndrainKeepsTimer` | applying an undrain cancels the deadline timer | `NoPostUndrainEviction` | 10 states |
| `StaleSeatReportTakesRoute` | a reported seat takes the route only above its epoch | `NoStaleSourceResurrection` | 6 states |
| `PlacementWithoutCellLock` | a placement counts the Cell's hosts again under its lock | `ExactCapacityAccounting` | 8 states |
| `DrainingAdmitsSplice` | `reserve` answers `503 cell_draining` | `NoNewAdmissionWhileDraining` | 6 states |
| `DrainWithoutDeadline` | applying a drain arms its deadline timer | `EventualCellQuiescence` | lasso |

`PlacementWithoutCellLock` is a race the code had: two placements of
different Hosts each held only their own endpoint's mutex, read the same host
count and both wrote a route to a Cell with one place left.

Abstractions: other Hosts are a count per Cell; drain state is modelled for
the Source only; every drain has a deadline, whose timer is a token that may
fire at any moment after it is armed, which covers every grace period
including zero; a crash and its detection are one step. `finish_drain` also
checks that the Cell is still draining; the model relies on the token alone,
so the code has one guard more than the model needs.

## RevokeConvergence

One endpoint whose splices run on one Cell.

| Model | Code |
|---|---|
| `row[l]`, `marked[l]` | `leases` row, `leases.revoked_at_ms` |
| `revoked`, `record` | the `revocations` row written by `revoke_endpoint` or `revoke_lease` |
| `stampLe[l]` | `r.revoked_at_ms >= a.issued_at_ms` in `revoked_among` |
| `Revoked(l)`, `Reconcile` | `revoked_among` |
| `PurgeLease`, `RetentionGC` | `purge` |
| `queue`, `flying`, `PushStart`, `PushFail` | `fan_out_revoke`: `for_each_concurrent(revoke_concurrency)`, `revoke_cell_timeout_ms` |
| `PushDeliver` | `apply_revoke`, `kick` |
| `HeartbeatSend`, `HeartbeatAnswer` | `heartbeat_request` (`active_leases`), `heartbeat_once` |

A revocation names the endpoint or one lease. It is committed first: the rows
of the leases it covers that are still live are marked, and a record is
written. Which of the leases a Cell lists are revoked is read from the lease
row while it exists. An endpoint revocation also ends splices whose lease had
already expired or whose row is gone, and for those the issue time is compared
with the revocation time. The two stamps come from different Directors' clocks,
and a millisecond holds more than one event, so for a lease issued close to the
revocation the order of the stamps is not the order of the events. Maintenance
therefore keeps a lease row for as long as a retained revocation could be
mistaken about it.

Bounds: 2 Cells, 2 leases (one of them only resolved after the revocation),
1 revocation, 1 push at a time, 1 Cell fault.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `NoFalseEvictionOfUnrevokedSplice` | invariant | reconciliation only closes a splice whose lease the revocation covers: not one whose lease merely expired, not one issued since |
| `FanOutWithinConcurrency` | invariant | the fan-out never holds more slots than `revoke_concurrency` |
| `RevokedLeaseEventuallyClosed` | temporal | every covered lease's splice ends up closed, with no fairness on pushes: all of them may be dropped |
| `HungCellDoesNotBlockHealthyPush` | temporal | a push to a Cell that never answers gives its slot back, so every push gets one |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `ExpiryTreatedAsRevoke` | reconciliation goes by revocation, not by "no longer live" | `NoFalseEvictionOfUnrevokedSplice` | 6 states |
| `StampsDecideFalseEviction` | `revoked_among` reads the lease row before it compares stamps | `NoFalseEvictionOfUnrevokedSplice` | 6 states |
| `StampsDecideMissedRevocation` | the same rule | `RevokedLeaseEventuallyClosed` | lasso |
| `PurgeForgetsJudgedRow` | `purge` keeps a row a retained revocation is judged against | `NoFalseEvictionOfUnrevokedSplice` | 8 states |
| `NoHeartbeatReconcile` | the heartbeat answer carries `revoked_lease_ids` | `RevokedLeaseEventuallyClosed` | lasso |
| `PushWithoutDeadline` | a push ends by `revoke_cell_timeout_ms` | `HungCellDoesNotBlockHealthyPush` | lasso |
| `EarlyRetentionGC` | records outlive the retention window | `RevokedLeaseEventuallyClosed` | lasso |

The two `StampsDecide…` mutants are what the code did: it compared stamps
without reading the lease row, so it closed a lease issued in the millisecond
of an endpoint revocation and missed a revoked one stamped by a faster clock.

Abstractions: stamps are modelled by the one fact the rule reads, whether a
lease's issue stamp is at or before the revocation's, which is certain for a
lease that expired before the revocation and arbitrary for one issued close to
it; the retention window is longer than a live Cell's heartbeat round trip and
is modelled by that guarantee, with no clock; a heartbeat answer is applied in
the step that computes it.

## AdmissionSelectorCAS

| Model | Code |
|---|---|
| `admission`, `generation`, `selAttempt` | `cells.admission`, the `admission_selector` row |
| `SetAdmission` | `set_admission_tx` (refused with `BoundaryActive` past generation 0) |
| `Propose`, `Submit` | `apply_admission`: `decide_intent`, `decide_apply`, `write_selector … WHERE generation = $5` |
| `cas[d].read` | `expected_membership_sha256`, `require_fingerprint` |
| `Place`, `Reconnect` | `assign_tx`: `choose_cell` with `migrating_from`, `keeps_placement` |
| `fit[c]` | `cell_is_live` and not draining |

Until the first operator change a Cell's state can be set directly and the
generation does not move, so a change at generation 0 must also name the
membership it read. From then on the membership changes only by compare-and-set
on the generation, each change recorded under an attempt id, so a caller that
lost the answer replays the same attempt. A Host with no route goes to a
`general` Cell. A Host whose Cell is not live or is draining is moved, to a
`general` or a `migration_only` Cell. A Host whose Cell is live keeps it
whatever its admission state.

Bounds: 2 Directors, 1 general and 1 migration-only Cell at the start, 1 Host,
3 selector changes, 1 direct setting, 1 Cell failure.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `SingleWinnerPerGeneration` | action | a step that installs an attempt raises the generation by exactly one |
| `ChangeReplacesWhatItRead` | action | a committed change replaces exactly the membership its author read, also at generation 0 |
| `NoLegacyCellReEnable` | action | past the first change, a Cell retired to `existing_only` is never opened again |
| `StickyPreservedAcrossUpdates` | action | a Host that has a Cell is given another only when its own is not live or is draining |
| `NewPlacementOnlyOnGeneral` | action | a Host that had no Cell is put on one that is `general` in that transaction |
| `EveryAttemptDecided` | temporal | every attempt is answered |
| `ContendedGenerationAdvances` | temporal | past the first change, a generation contended by an admissible attempt is left behind |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `NoGenerationCheck` | `write_selector` only at the generation the change read | `SingleWinnerPerGeneration` | 6 states |
| `NoFingerprintAtGenerationZero` | a change at generation 0 names the membership it read | `ChangeReplacesWhatItRead` | 4 states |
| `LegacyReenabled` | past the first change, an `existing_only` Cell stays so | `NoLegacyCellReEnable` | 5 states |
| `NewHostOnMigrationOnly` | `choose_cell` gives a `migration_only` Cell only a moving Host | `NewPlacementOnlyOnGeneral` | 2 states |
| `StickyOnlyOnGeneral` | `keeps_placement` does not look at the admission state | `StickyPreservedAcrossUpdates` | 6 states |

Abstractions: the set of Cells is fixed (no heartbeat of a new Cell, no
`add_migration_cells`); the membership is stored once, so there is no
membership drift to refuse; a proposal changes one Cell of the membership it
read; an answer is lost at most once per attempt; operators keep one `general`
Cell.

## JwksKeyRotation

| Model | Code |
|---|---|
| `loaded`, `keys`, `fetchedAgo`, `failed` | `JwksState::{Unloaded, Loaded { keys, fetched_at, failed_at }}` |
| `backoff`, `nextBackoff` | `retry_at` and `backoff` of `Unloaded`; `failed_at + retry_cooldown` of `Loaded` |
| `Accepts(c, k)` | `known && !stale` in `JwksVerifier::verify` |
| `Fetch` | `JwksVerifier::fetch` |
| `Refresh`, `RefreshDue` | `JwksVerifier::run_refresher` |
| `VerifyToken` | the on-demand fetch of `verify` (`cooling`, `just_fetched`) |
| `ColdStart` | `JwksVerifier::new` |
| `Jwks` | `TokenAuthority::jwks` |

The Directors sign with one key and rotate in two steps: publish the new
signing key next to the previous one, then stop publishing the previous one.
The endpoint may answer `503`. A Cell is `Unloaded` until its first successful
fetch and retries after a short pause that doubles up to a ceiling. Once
`Loaded` it pauses for the cooldown after a failed fetch and keeps using its
cached keys, but only while they are younger than `MaxStale`. The refresher
fetches a refresh interval after a success; a token whose kid the cache cannot
vouch for fetches once.

Time is discrete. The verifier only reads differences from `now`, so the model
stores `fetched_at` as an age and `retry_at` and `failed_at` as a countdown.
Time does not pass a refresh that is due. A token is its kid, and the
invariants hold for every kid, including one no Director ever published, in
every reachable state. The verifier's bookkeeping is kept apart from ground
truth: what was really served to this incarnation, and how long ago.

Bounds: 2 Cells, 3 keys, pauses 1 then 2, refresh interval 2, cooldown 3,
`MaxStale` 4 ticks, 1 outage, 1 cold start; the endpoint may be down when the
Cells boot.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `ColdBootFailsClosed` | invariant | nothing is accepted before this incarnation's first successful fetch |
| `UnloadedNeverEntersLongCooldown` | invariant | until that first fetch, the next attempt is never further away than the ceiling of the short pause |
| `BoundedStaleWindow` | invariant | nothing is accepted on keys that were really fetched more than `MaxStale` ago |
| `UnknownKidFailsClosed` | invariant | only a kid that was in the set most recently served to the Cell is accepted |
| `FreshWhileAnswered` | invariant | a Cell whose last fetch was answered never holds a stale set, so it stays ready |
| `EventualKeyPickup` | temporal | once the endpoint stays up, every Cell ends up holding exactly the published set |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `ColdStartKeepsKeys` | `JwksVerifier::new` starts `Unloaded` | `ColdBootFailsClosed` | 3 states |
| `UnloadedLongCooldown` | a failed fetch while `Unloaded` never starts the cooldown | `UnloadedNeverEntersLongCooldown` | 2 states |
| `FailedFetchRenewsAge` | a failed fetch leaves `fetched_at` alone | `BoundedStaleWindow` | 11 states |
| `FetchMergesKeys` | a fetched set replaces the cached one | `UnknownKidFailsClosed` | 7 states |
| `NoPeriodicRefresh` | `run_refresher` fetches without waiting for a token | `EventualKeyPickup` | lasso |
| `StaleBeforeRefresh` | `RefreshInterval <= MaxStale` (a configuration, not a rule) | `FreshWhileAnswered` | 8 states |

`StaleBeforeRefresh` is a configuration the code used to accept: with
`jwks_max_stale_ms` below `jwks_refresh_interval_ms` a Cell reported itself not
ready before each refresh, although its Director answered every one.
`ServerConfig::validate` now refuses it.

Abstractions: a fetch takes no time, so the deadline of one request, which the
validation adds to the refresh interval, does not appear;
`jwks_min_refetch_interval_ms` is one tick; concurrent verifications sharing a
fetch are one fetch.

## DevicePairingAndRollingResume

An optional front door to the JWT core: a device is paired once with a
one-time invite and from then on trades a rolling resume key for short-lived
JWTs. The table names the Rust code that follows the model.

| Model | Code |
|---|---|
| `hostPk` | `endpoint_hosts.host_pubkey`, pinned by `pin_host` in `relay-store/src/portable.rs`; migrations `migrations/{sqlite,postgres}/0002_pairing.sql` |
| `invite[i]` | a `pairing_invites` row (`PairingInviteRecord` in `relay-store/src/pairing.rs`): `used_at`, `expires_at`, `pinned_pubkey`; created by `create_invite_tx`, consumed by `redeem_tx` and `redeem_invite`; `hash_secret` stores only the code hash |
| `device[i]` | a `paired_devices` row (`PairedDeviceRecord` in `relay-store/src/pairing.rs`): `revoked_at`, `pinned_pubkey`, `current_ver`, `grace_ver`; `age` is `now - last_rotated_at` and `graceTtl` is `grace_exp - now`; `rotate_current`, `recover_grace` and `touch_current` in `portable.rs` |
| `client[i]` | `DeviceProfile` and `ResumeKey` in `relay-sdk/src/profile.rs`: the newest key, the fallback key it presented for it, and the JWT kept only in memory; `ProfileSession::apply_refresh` adopts only a higher version and its request path retries `401` with the fallback |
| `RedeemStart`, `RedeemCommit` | `redeem_pairing_invite` -> `redeem_tx` in `relay-store/src/engine.rs`; `redeem` in `relay-core/src/director/pairing.rs`; `redeem_pairing_invite` in `relay-sdk/src/profile.rs` |
| `RefreshStart`, `RefreshCommit` | `refresh_pairing` -> `refresh_tx` in `relay-store/src/engine.rs`; `refresh` and `mint_device_token` in `relay-core/src/director/pairing.rs`; `ProfileSession::refresh_now` and `with_profile_token` in `relay-sdk/src/profile.rs` |
| `Replay` | the same refresh served a second time by `refresh_tx`; exercised by the store conformance walk and `relay-core/tests/pairing.rs` |
| `ReplyDelivered`, `ReplyLost` | `RefreshOutcome` and `RefreshKind` in `relay-store/src/pairing.rs`; the reply carries the new version and secret while the Store keeps only hashes; `ProfileSession` retains the presented key as fallback |
| `RevokeDevice` | `revoke_paired_device` -> `revoke_tx` and `revoke_device` in `relay-store`; `admin_revoke_device` in `relay-core/src/director/pairing.rs`; `admin_list_devices`, `admin_list_invites` and `host_invite` expose the admin and paired-Host surfaces |

Two Directors race to redeem an invite. The commit turns the invite from
unused to used, inserts the device row at key version 1 and, for a Host
invite, pins the endpoint's Host pubkey. A Client invite carries the pinned
pubkey from the moment the Admin or a paired Host issues it. A second Host
invite is redeemed by the same Host again or by another one; another pubkey
is refused with `409` and the invite stays unused. The first key travels in
the redeem reply. If that reply is lost the row is an orphan and the device
needs a new invite: a used invite is never redeemed again.

The Store keeps the hashes of two keys per device, current and grace, and no
plaintext, so a key can only be handed out by the transaction that mints it. A
refresh on the current key rotates once per rotation interval, and the
presented key becomes the grace key for the grace window. A refresh on the
grace key comes from a holder that never received the rotated key. That key
cannot be sent again, so the Director mints the next version at once in its
place and leaves the grace slot and its deadline untouched. Any other key is
answered with `401` and nothing is written: it does not revoke the device. The
holder keeps two keys as well, the one it received and the one it presented
for it. It takes a key only from a reply with a higher version, and falls back
on the presented key when the Store refuses the newer one.

Refresh replies are lost, or arrive late and out of order. A request is
duplicated and the copy is served at any later moment. An Admin revokes a
device between a Director's read and its commit. The clock expires invites,
grace keys, current keys and JWTs.

Bounds: 2 Directors, 2 Host invites, 1 Client invite, 2 Host pubkeys; the
holder of the Client device is followed, and invites are issued before it has
its first key; invite TTL 1, rotation interval 2, grace window 2, resume TTL
3, JWT TTL 1 tick; scheduled rotations up to version 4, 2 lost replies and
1 duplicated request, so recoveries reach version 8.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `InviteAtMostOnce` | invariant | an invite inserts at most one device row, however many Directors and retries race on it |
| `HostPubkeyPinned` | invariant | every paired device and every Client invite carries the pubkey the endpoint is pinned to, so a pinned pubkey is never replaced |
| `VersionOrder` | invariant | the grace key is older than the current one and no holder is ahead of the Store |
| `AtMostTwoLiveKeys` | invariant | at most two keys of a device pass verification at any instant |
| `NoSelfLockoutUnderLostReply` | invariant | the Store never retires every key a holder has, whatever is lost, duplicated or late; only the clock can leave a holder without an accepted key |
| `VersionMonotonic` | action | neither the Store's current version nor a holder's newest key goes back |
| `RetiredKeyNeverAccepted` | action | a refresh is only answered on a key that is current or grace, and unexpired, at that moment; presenting any other key never revokes the device |
| `RevokeDominatesRefresh` | action | a revoked row is never written again, and no key or JWT is minted for it |
| `LostReplyEventuallyRecovers` | temporal | a holder that is behind the Store ends up with the current key unless it is revoked or the clock closes its window first, with no fairness on the clock |
| `RevokedDeviceConvergesUnauthorized` | temporal | once the clock moves, a revoked device is left without a valid JWT for good |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `NonAtomicInviteRedeem` | redeem commits only if the invite is still unused then | `InviteAtMostOnce` | 6 states |
| `HostRedeemOverwritesPin` | a pinned Host pubkey is never replaced by a redeem | `HostPubkeyPinned` | 7 states |
| `RefreshResurrectsRevoked` | refresh commits only if the row is unrevoked then | `RevokeDominatesRefresh` | 11 states |
| `RetiredKeyAccepted` | only the current and the grace key are accepted | `RetiredKeyNeverAccepted` | 12 states |
| `RetiredKeyRevokesDevice` | a refused key costs the device nothing | `RetiredKeyNeverAccepted` | 12 states |
| `GraceOverwriteOnLostReply` | only a refresh on the current key moves the grace slot | `NoSelfLockoutUnderLostReply` | 13 states |
| `ClientDropsPresentedKey` | a holder keeps the key it presented next to the one it got | `NoSelfLockoutUnderLostReply` | 14 states |
| `ClientDowngradesReorderedReply` | a holder never replaces its key by an older one | `VersionMonotonic` | 15 states |
| `RecoveryRateLimited` | a refresh on the grace key rotates at once | `LostReplyEventuallyRecovers` | lasso |
| `JwtRenewedWithoutStore` | a JWT is minted only by a refresh the Store accepted | `RevokedDeviceConvergesUnauthorized` | lasso |

`GraceOverwriteOnLostReply` is the recovery that treats the grace key like
the current one. Version 2 is minted and its reply is lost. The holder
retries with version 1, now the grace key; the Director mints version 3 and
moves the grace slot to version 2, which nobody ever received. The holder's
only key is retired while version 3 exists in a single reply, and losing
that reply too means pairing again. The shortest trace gets there with a
duplicated request in place of the first loss; with duplicates switched off
it is this one, 15 states long.

`ClientDropsPresentedKey` shows that the rule on the Store is not enough on
its own. A request that presents version 1 is duplicated. One copy rotates
to version 2; the other finds version 1 in the grace slot and recovers to
version 3, which drops version 2. The reply with version 2 arrives, and a
holder that keeps a single key now holds a retired one. Keeping the
presented key closes this: version 1 is still the grace key, the Store
refuses version 2 without revoking anything, and the holder recovers with
version 1. With no duplicated request a single key is enough.

`RecoveryRateLimited`: the grace window is as long as the rotation interval,
so a recovery that waits for the next scheduled rotation finds the grace key
expired by then.

The Store statements the rules stand for. Each group is one transaction,
every condition sits in the statement that writes, and a statement that
changes no row has decided nothing. Table and column names are indicative.

```sql
-- Redeem. 0 rows: the invite is used or expired.
UPDATE pairing_invites SET used_at = :now
 WHERE code_hash = :code AND used_at IS NULL AND expires_at > :now;
-- Host invite only. 0 rows: another pubkey is pinned; roll back, 409.
INSERT INTO endpoint_hosts (endpoint, host_pubkey) VALUES (:endpoint, :pubkey)
    ON CONFLICT (endpoint) DO UPDATE SET host_pubkey = excluded.host_pubkey
 WHERE endpoint_hosts.host_pubkey = excluded.host_pubkey;
INSERT INTO paired_devices (device_id, role, endpoint, pinned_pubkey, current_ver,
                            current_key, current_exp, last_rotated_at)
VALUES (:device, :role, :endpoint, :pinned, 1, :key_hash, :now + :resume_ttl, :now);

-- Refresh on the current key, rotation due.
UPDATE paired_devices
   SET grace_ver = current_ver, grace_key = current_key,
       grace_exp = :now + :grace_window,
       current_ver = current_ver + 1, current_key = :new_hash,
       current_exp = :now + :resume_ttl, last_rotated_at = :now
 WHERE device_id = :device AND revoked_at IS NULL
   AND current_key = :presented AND current_exp > :now
   AND last_rotated_at <= :now - :rotation_interval;

-- Refresh on the grace key: no rate limit, and grace_* is not written.
UPDATE paired_devices
   SET current_ver = current_ver + 1, current_key = :new_hash,
       current_exp = :now + :resume_ttl, last_rotated_at = :now
 WHERE device_id = :device AND revoked_at IS NULL
   AND grace_key = :presented AND grace_exp > :now;

-- Revoke.
UPDATE paired_devices SET revoked_at = :now
 WHERE device_id = :device AND revoked_at IS NULL;
```

A refresh runs its two updates in that order. If neither changes a row, the
current key inside its rotation interval is read in the same transaction
with `revoked_at IS NULL AND current_key = :presented AND current_exp > :now`
and answered with a JWT alone; everything else is `401` and writes nothing.
A Client invite is redeemed only if its `pinned_pubkey` is the endpoint's
pinned pubkey in that transaction. The reply to a rotation carries the new
version and key; the holder stores both next to the key it presented, and
drops that one only when a later rotation replaces it.

Abstractions: a pinned Host pubkey changes only through an explicit re-bind,
which is not modelled; an issued invite does not depend on who issued it; the
holders of Host devices are not followed, and a live Host row stands for a
Host that has its key; a holder sends one refresh at a time, the duplicate
being the second; a request lost before its commit is a request never sent;
losses and duplicates are finite; a JWT counts from the delivery of its
reply, which is later than its minting; the push that closes the splices of
a revoked device is the subject of RevokeConvergence.

## Limits

- The checks are exhaustive for the bounds above and say nothing beyond them.
  The conformance tests are walks, not proofs.
- Liveness holds under the fairness each model states; none assumes that a
  push is delivered.
- A restarted Cell has forgotten the drain generation it had applied. Until
  its first heartbeat answer it takes whatever decision reaches it, so a push
  that was in flight across the restart can drain it for one heartbeat.
- A revocation push closes every splice of the endpoint that is on the Cell
  when it lands, also one admitted since the revocation was committed. Only
  reconciliation tells them apart.
- Reconciliation reaches a Cell that heartbeats. A Cell cut off from every
  Director keeps its splices, and a revocation is applied when it returns only
  if that is within `revocation_retention_ms`.
- Placement no longer gives a Cell more Hosts than `max_hosts`. A Host whose
  Cell refuses it as full for another reason, such as a lowered `max_hosts`,
  still keeps that Cell for as long as it is live.

## Changing a model or the code it follows

Keep `TypeOK` in every passing configuration. A new rule gets a constant, a
`_Buggy_` configuration with an `\* EXPECT:` line, and a test that fails when
the guard is removed from the code. When bounds grow, watch the run time:
liveness checking dominates it, and a property of the form `<>[]P` is far
cheaper to check than one `~>` per value.
