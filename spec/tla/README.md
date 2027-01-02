English | [简体中文](./README.zh-CN.md)

# TLA+ specifications of the high-availability protocols

Five executable TLA+ models of the control-plane protocols that keep fast-relay
correct when several stateless Directors share one authoritative Store and Cells
fail, drain and restart. TLC checks each model exhaustively inside a bounded
configuration. It also checks 23 mutants: the same model with one protocol rule
removed, which TLC must reject with a counterexample.

The models specify the protocol, not a particular commit of the Rust code.

| Model | Protocol | Distinct states | Mutants caught |
|---|---|---:|---:|
| [`RouteEpochFencing`](./RouteEpochFencing.tla) | placement epochs and `409 epoch_stale` fencing | 58,304 | 4 |
| [`CellEvacuation`](./CellEvacuation.tla) | drain, migration, rollback or supersession, deadline, undrain | 204,420 | 6 |
| [`RevokeConvergence`](./RevokeConvergence.tla) | revocation push, heartbeat reconciliation, retention | 62,615 | 4 |
| [`AdmissionSelectorCAS`](./AdmissionSelectorCAS.tla) | compare-and-set on the Cell admission selector | 71,777 | 4 |
| [`JwksKeyRotation`](./JwksKeyRotation.tla) | key rotation and the Cell-side JWKS follower | 65,780 | 5 |

## Running

```sh
bash scripts/run-tla-check.sh                  # 5 models and 23 mutants
bash scripts/run-tla-check.sh CellEvacuation   # one model and its mutants
```

It needs Java 11 or newer and `curl`. The first run downloads `tla2tools.jar`
v1.8.0 from the `tlaplus/tlaplus` release into `$TMPDIR/fast-relay-tla` and
verifies its SHA-256; no binary is committed. The whole suite takes about a
minute on a laptop.

| Variable | Meaning |
|---|---|
| `JAVA` | Java binary; defaults to `java` on `PATH` |
| `TLA_CACHE_DIR` | where `tla2tools.jar` is kept |
| `TLA_WORKERS` | TLC worker threads for the passing models; defaults to `auto` |
| `TLA_LOG_DIR` | keep the full TLC output of every run there |

The run ends with `TLA+ check: PASS (28 runs)`, or with `FAIL` and the tail of
the TLC output of each failed run. `.github/workflows/tla.yml` runs the same
script on Temurin JDK 17 whenever `spec/tla/`, the script or the workflow
changes.

## How a model is checked

Every protocol rule a model depends on is a boolean constant.

- `<Model>.cfg` sets every rule to `TRUE`. TLC must find no invariant
  violation, no property violation and no deadlock.
- `<Model>_Buggy_<Rule>.cfg` sets exactly one rule to `FALSE` and names, on
  its `\* EXPECT:` line, the property TLC must report as violated. The script
  fails unless TLC reports that property with a counterexample trace. A mutant
  is checked on one worker, so a safety counterexample is the shortest one and
  the same on every run; a liveness counterexample is a lasso whose length may
  vary.

A mutant that is caught shows two things: the rule is needed, and the
property is not true by accident.

Properties come in three kinds:

- **invariant**: a predicate on states;
- **action property**: `[][...]_vars`, a safety property about single steps,
  used when the property is about what a step may do;
- **temporal**: a liveness property. It holds under the weak fairness stated
  in the model's `Fairness` formula and nothing more.

## RouteEpochFencing

One endpoint and its Host, placed by two Directors that race on `/v1/assign`.
Each Director reads the placement `(cell, epoch)` and commits against what it
read; moving the Host mints `epoch + 1`. Leases, assignment tickets and Cell
seat reports carry the epoch they were issued under. Cells crash and restart,
are wrongly suspected while still holding the Host's seat, and are drained;
seat reports arrive late and out of order.

Bounds: 2 Directors, 2 Cells, 1 Dialer, 1 crash or wrong suspicion, each Cell
drained at most once and never the last one, 2 seat reports in flight.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `MonotonicEpoch` | action | `route.epoch` never decreases |
| `NoSplitBrainAdmission` | invariant | a splice is only admitted by the `(cell, epoch)` that is authoritative at that moment, so one epoch never admits on two Cells |
| `EventualFailover` | temporal | once the placement at epoch `e` stops being servable, the Host ends up seated on a running, healthy, non-draining Cell at an epoch above `e` |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `AssignWithoutCAS` | `/v1/assign` commits only against the placement it read | `MonotonicEpoch` | 9 states |
| `VerifyIgnoresEpoch` | lease verify requires the current `(cell, epoch)` | `NoSplitBrainAdmission` | 7 states |
| `StaleSeatReportOverwrites` | a seat report for another `(cell, epoch)` is refused | `MonotonicEpoch` | 9 states |
| `DrainLeavesHostSeated` | a draining Cell tells its Host to ask for a new placement | `EventualFailover` | lasso |

Assumptions: the Director's verify and the Cell's splice registration are one
step, taken at the Store transaction; a Cell that the Store declared failed
loses its placement, so returning to it costs a new epoch; seat reports are
delayed and reordered but not lost; faults are finite and a crashed Cell
restarts.

## CellEvacuation

The evacuation of one Cell, the Source, with a Target and a Backup. Drain
decisions are persisted first and numbered by the Store (1 drains, 2 undrains,
3 drains again). A decision reaches the Source as a push or a heartbeat
acknowledgement, in any order and any number of times. The Source arms a
deadline timer when it applies a drain and cancels it when it applies an
undrain. Meanwhile the Host migrates: the Target's slot is reserved when the
placement moves and the Source's slot is released when the Host settles. A
Target that crashes or is disabled before the Host settles leads to a rollback
to the Source, if it is healthy and no longer draining, or to supersession by
the Backup in one transaction. Another Host may take a slot, which is how a
Target comes to lack capacity.

Bounds: 3 Cells with 1 Host slot each, 1 splice per Cell, 3 drain decisions,
1 fault (crash, disable or competing placement), 1 seat report in flight.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `NoPostUndrainEviction` | invariant | a deadline only closes splices on behalf of the newest decision the Source has seen; the timer of a drain that was undrained or replaced never does |
| `NoStaleSourceResurrection` | invariant | the placement is always the newest one minted; a late seat report never reinstates an older `(cell, epoch)` |
| `ExactCapacityAccounting` | invariant | every Cell's slot counter equals the placements that reference it, is never negative and never above capacity |
| `NoNewAdmissionWhileDraining` | action | no step opens a splice on the Source while it drains |
| `EventualCellQuiescence` | temporal | a Source that stays draining ends up with no splice, no seat and no placement |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `StaleDecisionReapplied` | the Source ignores a decision older than the one it applied | `NoPostUndrainEviction` | 10 states |
| `UndrainKeepsTimer` | applying an undrain cancels the deadline timer | `NoPostUndrainEviction` | 10 states |
| `StaleSeatReportOverwrites` | a seat report for another `(cell, epoch)` is refused | `NoStaleSourceResurrection` | 5 states |
| `SupersedeLeaksSlot` | superseding a Target gives its reserved slot back | `ExactCapacityAccounting` | 5 states |
| `DrainingAdmitsSplice` | a draining Cell answers new splices with `503` | `NoNewAdmissionWhileDraining` | 6 states |
| `DrainWithoutDeadline` | applying a drain arms its deadline timer | `EventualCellQuiescence` | lasso |

`StaleDecisionReapplied` is the delayed-acknowledgement race: drain, undrain,
the Source applies the undrain, a new splice opens, the old drain
acknowledgement arrives, re-arms the timer and the timer closes the new splice.

Assumptions: drain state is modelled for the Source only; the deadline timer
is a cancellable token that may fire at any moment after it is armed, which
covers every grace period including zero; a crash and its detection are one
step; decisions in flight are lost with the Cell incarnation they were
addressed to; faults are finite and every fault is eventually repaired.

## RevokeConvergence

A revocation is written to the Store first. The Director that took it pushes
it to every Cell at once; each push may be delivered, dropped or time out, and
a Director crash loses its pushes. Independently, every Cell heartbeat lists
the leases of its open splices and the acknowledgement names those that carry
a revocation record; the Cell closes them with `4001`. A lease that reaches its
TTL is not revoked and its splice stays open. Revocation records are collected
after a retention window. Cells become unreachable, hang, crash and restart.

Bounds: 2 Directors, 2 Cells, 1 lease, 2 Cell faults.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `NoFalseEvictionOfUnrevokedSplice` | invariant | only an explicitly revoked lease is ever closed with `4001`; a splice whose lease expired normally is never evicted |
| `HungCellDoesNotBlockHealthyPush` | invariant | a push to a healthy Cell never waits behind a push to a hung one |
| `RevokedLeaseEventuallyClosed` | temporal | a revoked lease's splice is closed on every Cell, with no fairness on pushes: all of them may be dropped |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `ExpiryTreatedAsRevoke` | reconciliation goes by revocation record, not by "no longer live" | `NoFalseEvictionOfUnrevokedSplice` | 6 states |
| `SequentialFanOut` | pushes to different Cells do not wait for each other | `HungCellDoesNotBlockHealthyPush` | 3 states |
| `NoHeartbeatReconcile` | the acknowledgement carries `revoked_lease_ids` | `RevokedLeaseEventuallyClosed` | lasso |
| `EarlyRetentionGC` | records outlive the retention window | `RevokedLeaseEventuallyClosed` | lasso |

Assumptions: the retention window is longer than a live Cell's heartbeat round
trip and than the lease TTL. The model has no clock and represents the window
by that guarantee: a record is collected once its lease has expired and every
Cell that is not crashed has completed a heartbeat round trip begun after the
record was written. A heartbeat exchange is lost only when its Cell faults; an
unreachable or hung Cell eventually answers again.

## AdmissionSelectorCAS

The selector says, for every Cell, which Hosts it may be given: `general`,
`existing_only` or `migration_only`. It changes only by compare-and-set on a
generation, and each change is recorded under an attempt id, so a caller that
lost the answer replays the same attempt. Two Directors race on the selector
while Hosts are placed, reconnect, are migrated onto migration-only Cells and
leave. A placement reads the selector without a lock and commits later.

Bounds: 2 Directors, 2 general Cells and 1 migration-only Cell at the start,
1 Host, 3 selector changes in total.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `SingleWinnerPerGeneration` | invariant | at most one attempt commits generation `g` to `g + 1` |
| `StickyPreservedAcrossUpdates` | invariant | a Host's assignment changes only when it is placed, migrated or leaves, never because of a Cell's admission state |
| `NewPlacementOnlyOnGeneral` | invariant | a brand-new Host is only ever committed to a Cell that is `general` at that moment |
| `NoLegacyCellReEnable` | invariant | a Cell retired to `existing_only` past the first change is never opened again |
| `EveryAttemptDecided` | temporal | every attempt is answered |
| `ContendedGenerationAdvances` | temporal | a generation contended by an admissible attempt is left behind |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `NoGenerationCheck` | a change commits only at the generation it read | `SingleWinnerPerGeneration` | 5 states |
| `LegacyReenabled` | past the first change, an `existing_only` Cell stays so | `NoLegacyCellReEnable` | 5 states |
| `StalePlacementCommit` | a placement commits only if its Cell is still `general` | `NewPlacementOnlyOnGeneral` | 5 states |
| `StickyOnlyOnGeneral` | a sticky Host keeps its Cell whatever the Cell's state | `StickyPreservedAcrossUpdates` | 5 states |

Assumptions: a proposal changes one Cell of the membership it read; an answer
is lost at most once per attempt; operators keep at least one `general` Cell.

## JwksKeyRotation

The Directors sign with one key and rotate in two steps: publish the new
signing key next to the previous one, then stop publishing the previous one.
The JWKS endpoint may answer `503`. A Cell is `Unloaded` until its first
successful fetch and `Loaded` after. `Unloaded` retries after a short delay.
`Loaded` pauses for a long cooldown after a failed fetch and keeps using its
cached keys, but only while they are younger than `MaxStale`. A Cell refreshes
in the background and also fetches once when a token carries a kid its cache
cannot vouch for.

Time is discrete. The verifier only reads differences from `now`, so the model
stores `fetched_at` and `failed_at` as ages and the retry time as a countdown.
A token is its kid, and `Accepts(c, k)` is the verdict; the invariants hold
for every kid, including one that no Director ever published, in every
reachable state. The verifier's own bookkeeping is kept apart from ground
truth: what was really served to this incarnation, and how long ago.

Bounds: 2 Cells, 3 keys, short retry 1, refresh interval 2, cooldown 3,
`MaxStale` 4 ticks, 1 outage, 1 cold start; the endpoint may be down when the
Cells boot.

| Property | Kind | Statement |
|---|---|---|
| `TypeOK` | invariant | every variable stays in its type |
| `ColdBootFailsClosed` | invariant | nothing is accepted before this incarnation's first successful fetch |
| `UnloadedNeverEntersLongCooldown` | invariant | until that first fetch, the next attempt is never further away than the short retry |
| `BoundedStaleWindow` | invariant | nothing is accepted on keys that were really fetched more than `MaxStale` ago |
| `UnknownKidFailsClosed` | invariant | only a kid that was in the set most recently served to the Cell is accepted |
| `EventualKeyPickup` | temporal | once the endpoint stays up, every Cell ends up holding exactly the published set |

| Mutant | Rule removed | Violates | Trace |
|---|---|---|---:|
| `ColdStartKeepsKeys` | a restarted Cell trusts nothing it held before | `ColdBootFailsClosed` | 3 states |
| `UnloadedLongCooldown` | a failed fetch while `Unloaded` never starts the cooldown | `UnloadedNeverEntersLongCooldown` | 2 states |
| `FailedFetchRenewsAge` | a failed fetch does not renew the age of the cached set | `BoundedStaleWindow` | 9 states |
| `FetchMergesKeys` | a fetched set replaces the cached one | `UnknownKidFailsClosed` | 6 states |
| `NoPeriodicRefresh` | the Cell refreshes without waiting for a token | `EventualKeyPickup` | lasso |

Assumptions: outages and cold starts are finite; the exponential backoff of an
`Unloaded` Cell is represented by its upper bound, the short retry.

## Limits

- The checks are exhaustive for the bounds above and say nothing beyond them.
- A model is as good as its abstractions, which each section lists.
- Liveness holds under the fairness each model states; none of the models
  assumes that a push is delivered.
- Conformance of the Rust code to these models is not checked mechanically.

## Changing a model

Keep `TypeOK` in every passing configuration. When a rule is added, give it a
constant and a `_Buggy_` configuration with an `\* EXPECT:` line. When bounds
grow, watch the run time: liveness checking dominates it.
