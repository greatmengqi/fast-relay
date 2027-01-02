------------------------- MODULE RevokeConvergence -------------------------
(***************************************************************************)
(* Convergence of revocation for one endpoint whose splices run on one     *)
(* Cell (Home).                                                            *)
(*                                                                         *)
(* Code this follows (crates/):                                            *)
(*   relay-store/src/portable.rs  revoke_lease, revoke_endpoint            *)
(*   relay-store/src/postgres.rs  revoked_among, purge (and sqlite.rs)     *)
(*   relay-store/src/engine.rs    heartbeat_tx, judge_lease                *)
(*   relay-core/src/director/admin.rs  revoke, fan_out_revoke, push_revoke *)
(*   relay-core/src/cell/mod.rs   heartbeat_request, heartbeat_once, kick, *)
(*                                 apply_revoke                            *)
(*                                                                         *)
(* A revocation names the endpoint or one lease. It is committed first:    *)
(* the rows of the leases it covers that are still live are marked, and a  *)
(* revocation record is written. The Director then pushes it to the        *)
(* healthy Cells, at most PushConcurrency at a time, each push ending by   *)
(* its deadline at the latest. Independently, every heartbeat of a Cell    *)
(* lists its running splices with the issue time of their leases, and the  *)
(* answer names the revoked ones, which the Cell closes with 4001.         *)
(*                                                                         *)
(* Which of the listed leases are revoked is read from the lease row while *)
(* it exists. An endpoint revocation also ends splices whose lease had     *)
(* already expired, or whose row is gone; for those the issue time is      *)
(* compared with the revocation time. The two stamps come from different   *)
(* Directors' clocks, and a millisecond holds more than one event, so for  *)
(* a lease issued close to the revocation their order is not the order of  *)
(* the events. Maintenance therefore keeps a lease row for as long as a    *)
(* retained revocation could be mistaken about it.                         *)
(*                                                                         *)
(* Abstractions: one revocation per behaviour; Directors are stateless, so *)
(* a Director crash only loses its pushes; stamps are modelled by the one  *)
(* fact the rule reads, whether a lease's issue stamp is at or before the  *)
(* revocation's, which is certain for a lease that expired before the      *)
(* revocation and arbitrary for one issued close to it; the retention      *)
(* window is longer than a live Cell's heartbeat round trip and is         *)
(* modelled by that guarantee. A push closes every splice of the endpoint  *)
(* that is on the Cell when it lands, also one admitted since the          *)
(* revocation; only reconciliation tells them apart.                       *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Cells,
    Home,                     \* the Cell that runs the endpoint's splices
    MayHang,                  \* Cells that may stop answering for good
    Leases,
    LateLeases,               \* leases only resolved after the revocation
    PushConcurrency,          \* revoke_concurrency
    MaxFaults,                \* Cell faults the environment injects
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    ReconcileOnHeartbeat,     \* the heartbeat answer carries revoked_lease_ids
    ReconcileByRevocation,    \* ... chosen by revocation, not by "no longer live"
    ReconcileReadsLeaseRow,   \* revoked_among reads the lease row before it compares stamps
    PurgeKeepsJudgedRows,     \* purge keeps a row a retained revocation is judged against
    PushHasDeadline,          \* a push ends by revoke_cell_timeout_ms
    CollectAfterRetention     \* revocation records outlive the retention window

ASSUME
    /\ IsFiniteSet(Cells) /\ IsFiniteSet(Leases)
    /\ Home \in Cells /\ MayHang \subseteq Cells \ {Home}
    /\ LateLeases \subseteq Leases
    /\ PushConcurrency \in Nat \ {0} /\ MaxFaults \in Nat
    /\ {ReconcileOnHeartbeat, ReconcileByRevocation, ReconcileReadsLeaseRow,
        PurgeKeepsJudgedRows, PushHasDeadline, CollectAfterRetention} \subseteq BOOLEAN

VARIABLES
    \* Store
    row,       \* per lease: "none", "live", "expired", or "purged" (the row is gone)
    marked,    \* per lease: leases.revoked_at_ms is set
    revoked,   \* what the revocation names: "none", "endpoint", or a lease
    record,    \* the revocations row is retained
    synced,    \* Home completed a heartbeat round trip begun after the record
    stampLe,   \* per lease: its issue stamp is at or before the revocation's
    \* Cells
    mode,      \* per Cell: "ok"; Home also "unreachable" or "crashed"; others "hung"
    splice,    \* per lease, on Home: "none", "open", "kicked" (push), "evicted" (reconcile)
    hb,        \* Home's heartbeat exchange in progress
    \* Director
    queue,     \* pushes of the fan-out that wait for a slot
    flying,    \* pushes in flight
    \* History and environment
    covered,   \* history: leases the revocation covers
    faults

vars == <<row, marked, revoked, record, synced, stampLe, mode, splice, hb, queue,
          flying, covered, faults>>

Heartbeat == [phase : {"idle", "sent"},
              active : SUBSET Leases,   \* active_leases
              late : BOOLEAN]           \* sent after the record was written
NoHeartbeat == [phase |-> "idle", active |-> {}, late |-> FALSE]

RowPresent(l) == row[l] \in {"live", "expired"}

TypeOK ==
    /\ row \in [Leases -> {"none", "live", "expired", "purged"}]
    /\ marked \in [Leases -> BOOLEAN]
    /\ revoked \in {"none", "endpoint"} \cup Leases
    /\ record \in BOOLEAN /\ synced \in BOOLEAN
    /\ stampLe \in [Leases -> BOOLEAN]
    /\ mode \in [Cells -> {"ok", "unreachable", "hung", "crashed"}]
    /\ splice \in [Leases -> {"none", "open", "kicked", "evicted"}]
    /\ hb \in Heartbeat
    /\ queue \subseteq Cells /\ flying \subseteq Cells
    /\ covered \subseteq Leases
    /\ faults \in 0 .. MaxFaults

Init ==
    /\ row = [l \in Leases |-> "none"]
    /\ marked = [l \in Leases |-> FALSE]
    /\ revoked = "none"
    /\ record = FALSE /\ synced = FALSE
    /\ stampLe = [l \in Leases |-> FALSE]
    /\ mode = [c \in Cells |-> "ok"]
    /\ splice = [l \in Leases |-> "none"]
    /\ hb = NoHeartbeat
    /\ queue = {} /\ flying = {}
    /\ covered = {}
    /\ faults = 0

(***************************************************************************)
(* Leases and splices.                                                     *)
(***************************************************************************)
\* /v1/resolve. A lease issued after an endpoint revocation may still be
\* stamped at or before it: a slower clock, or the same millisecond.
Issue(l) ==
    /\ row[l] = "none"
    /\ l \in LateLeases => revoked # "none"
    /\ row' = [row EXCEPT ![l] = "live"]
    /\ \E le \in BOOLEAN :
          stampLe' = [stampLe EXCEPT ![l] = le /\ revoked = "endpoint" /\ record]
    /\ UNCHANGED <<marked, revoked, record, synced, mode, splice, hb, queue, flying,
                   covered, faults>>

\* judge_lease refuses an expired or revoked lease.
Admit(l) ==
    /\ mode[Home] = "ok" /\ splice[l] = "none"
    /\ row[l] = "live" /\ ~marked[l]
    /\ splice' = [splice EXCEPT ![l] = "open"]
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, mode, hb, queue,
                   flying, covered, faults>>

\* The lease reaches its TTL. Its splice stays open: expiry is not revocation.
NormalLeaseExpiry(l) ==
    /\ row[l] = "live"
    /\ row' = [row EXCEPT ![l] = "expired"]
    /\ UNCHANGED <<marked, revoked, record, synced, stampLe, mode, splice, hb, queue,
                   flying, covered, faults>>

\* purge: an expired row goes, unless a retained revocation is judged against
\* it: a marked row with its revocation, an unmarked one while an endpoint
\* revocation is stamped at or after its issue time.
PurgeLease(l) ==
    /\ row[l] = "expired"
    /\ PurgeKeepsJudgedRows =>
          IF marked[l] THEN ~record
          ELSE ~(revoked = "endpoint" /\ record /\ stampLe[l])
    /\ row' = [row EXCEPT ![l] = "purged"]
    /\ UNCHANGED <<marked, revoked, record, synced, stampLe, mode, splice, hb, queue,
                   flying, covered, faults>>

(***************************************************************************)
(* Revocation: the durable record first, then the fan-out.                 *)
(***************************************************************************)
Healthy == {c \in Cells : mode[c] = "ok"}

\* revoke_endpoint. A lease that expired before it was issued at least a TTL
\* earlier, far more than clocks differ; one that is live may have been issued
\* a moment ago by a faster clock.
RevokeEndpoint ==
    /\ revoked = "none"
    /\ revoked' = "endpoint" /\ record' = TRUE
    /\ marked' = [l \in Leases |-> row[l] = "live"]
    /\ covered' = {l \in Leases : row[l] # "none"}
    /\ \E le \in [Leases -> BOOLEAN] :
          stampLe' = [l \in Leases |->
                        IF row[l] \in {"expired", "purged"} THEN TRUE
                        ELSE row[l] = "live" /\ le[l]]
    /\ queue' = Healthy /\ flying' = {}
    /\ UNCHANGED <<row, synced, mode, splice, hb, faults>>

\* revoke_lease.
RevokeLease(l) ==
    /\ revoked = "none" /\ row[l] # "none"
    /\ revoked' = l /\ record' = TRUE
    /\ marked' = [marked EXCEPT ![l] = row[l] = "live"]
    /\ covered' = {l}
    /\ queue' = Healthy /\ flying' = {}
    /\ UNCHANGED <<row, synced, stampLe, mode, splice, hb, faults>>

\* for_each_concurrent: a push starts when a slot is free.
PushStart(c) ==
    /\ c \in queue /\ Cardinality(flying) < PushConcurrency
    /\ queue' = queue \ {c}
    /\ flying' = flying \cup {c}
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, mode, splice, hb,
                   covered, faults>>

\* apply_revoke: the Cell closes the splices the push names.
PushDeliver(c) ==
    /\ c \in flying /\ mode[c] = "ok"
    /\ flying' = flying \ {c}
    /\ splice' = IF c # Home THEN splice
                 ELSE [l \in Leases |->
                         IF splice[l] = "open" /\ (revoked = "endpoint" \/ revoked = l)
                           THEN "kicked" ELSE splice[l]]
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, mode, hb, queue,
                   covered, faults>>

\* Dropped by the network, refused, or cut off at its deadline.
PushFail(c) ==
    /\ c \in flying
    /\ PushHasDeadline \/ mode[c] # "hung"
    /\ flying' = flying \ {c}
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, mode, splice, hb,
                   queue, covered, faults>>

\* The fan-out is a task of the Director that took the revocation.
DirectorCrash ==
    /\ queue # {} \/ flying # {}
    /\ queue' = {} /\ flying' = {}
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, mode, splice, hb,
                   covered, faults>>

(***************************************************************************)
(* Heartbeat reconciliation (revoked_among).                               *)
(***************************************************************************)
HeartbeatSend ==
    /\ mode[Home] = "ok" /\ hb.phase = "idle"
    /\ hb' = [phase |-> "sent", active |-> {l \in Leases : splice[l] = "open"},
              late |-> record]
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, mode, splice, queue,
                   flying, covered, faults>>

Revoked(l) ==
    \/ record /\ revoked = l                          \* a record for this very lease
    \/ ReconcileReadsLeaseRow /\ RowPresent(l) /\ marked[l]
    \/ /\ record /\ revoked = "endpoint" /\ stampLe[l]
       \* A row that was live at the revocation and is unmarked was issued after it.
       /\ ReconcileReadsLeaseRow => (~RowPresent(l) \/ (l \in covered /\ ~marked[l]))

Reconcile(active) ==
    IF ~ReconcileOnHeartbeat THEN {}
    ELSE IF ReconcileByRevocation THEN {l \in active : Revoked(l)}
    ELSE {l \in active : row[l] # "live" \/ Revoked(l)}

\* Any Director answers, from the Store alone, and the Cell closes what the
\* answer names (heartbeat_once).
HeartbeatAnswer ==
    /\ mode[Home] = "ok" /\ hb.phase = "sent"
    /\ splice' = [l \in Leases |->
                    IF l \in Reconcile(hb.active) /\ splice[l] = "open"
                      THEN "evicted" ELSE splice[l]]
    /\ synced' = (synced \/ (hb.late /\ record))
    /\ hb' = NoHeartbeat
    /\ UNCHANGED <<row, marked, revoked, record, stampLe, mode, queue, flying, covered,
                   faults>>

\* purge of the revocation record, once the retention window is over.
RetentionGC ==
    /\ record
    /\ CollectAfterRetention => (synced \/ mode[Home] = "crashed")
    /\ record' = FALSE
    /\ UNCHANGED <<row, marked, revoked, synced, stampLe, mode, splice, hb, queue,
                   flying, covered, faults>>

(***************************************************************************)
(* Cell faults. A fault of Home loses the heartbeat exchange in progress.  *)
(***************************************************************************)
\* Home cannot be reached for a while; another Cell stops answering.
Stall(c) ==
    /\ mode[c] = "ok" /\ faults < MaxFaults
    /\ c = Home \/ c \in MayHang
    /\ faults' = faults + 1
    /\ mode' = [mode EXCEPT ![c] = IF c = Home THEN "unreachable" ELSE "hung"]
    /\ hb' = IF c = Home THEN NoHeartbeat ELSE hb
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, splice, queue,
                   flying, covered>>

\* An unreachable Cell comes back. A hung one may, or may not.
Recover(c) ==
    /\ mode[c] \in {"unreachable", "hung"}
    /\ mode' = [mode EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, splice, hb, queue,
                   flying, covered, faults>>

\* Home crashes: it loses every splice, and whatever it had learnt.
Crash ==
    /\ mode[Home] # "crashed" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ mode' = [mode EXCEPT ![Home] = "crashed"]
    /\ splice' = [l \in Leases |-> "none"]
    /\ hb' = NoHeartbeat
    /\ synced' = FALSE
    /\ UNCHANGED <<row, marked, revoked, record, stampLe, queue, flying, covered>>

Restart ==
    /\ mode[Home] = "crashed"
    /\ mode' = [mode EXCEPT ![Home] = "ok"]
    /\ UNCHANGED <<row, marked, revoked, record, synced, stampLe, splice, hb, queue,
                   flying, covered, faults>>

Next ==
    \/ \E l \in Leases : Issue(l) \/ Admit(l) \/ NormalLeaseExpiry(l)
                            \/ PurgeLease(l) \/ RevokeLease(l)
    \/ RevokeEndpoint \/ DirectorCrash \/ RetentionGC
    \/ HeartbeatSend \/ HeartbeatAnswer
    \/ Crash \/ Restart
    \/ \E c \in Cells : PushStart(c) \/ PushDeliver(c) \/ PushFail(c) \/ Stall(c) \/ Recover(c)

\* No fairness on PushDeliver: every push may be dropped.
Fairness ==
    /\ WF_vars(HeartbeatSend) /\ WF_vars(HeartbeatAnswer)
    /\ WF_vars(mode[Home] = "unreachable" /\ Recover(Home))
    /\ \A c \in Cells : WF_vars(PushStart(c)) /\ WF_vars(PushFail(c))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* Reconciliation only ever closes a splice whose lease the revocation
\* covers: not one whose lease merely expired, not one issued since.
NoFalseEvictionOfUnrevokedSplice ==
    \A l \in Leases : splice[l] = "evicted" => l \in covered

\* The fan-out never holds more slots than revoke_concurrency.
FanOutWithinConcurrency == Cardinality(flying) <= PushConcurrency

(***************************************************************************)
(* Liveness.                                                               *)
(***************************************************************************)
\* Every covered lease's splice ends up closed, with no help from the pushes.
\* A covered lease is revoked or expired, so its splice cannot open again.
RevokedLeaseEventuallyClosed ==
    <>[](\A l \in covered : splice[l] # "open")

\* A push to a Cell that never answers gives its slot back, so every push
\* of the fan-out gets one.
HungCellDoesNotBlockHealthyPush == <>[](queue = {})
=============================================================================
