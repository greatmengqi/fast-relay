------------------------- MODULE RevokeConvergence -------------------------
(***************************************************************************)
(* Convergence of lease revocation.                                        *)
(*                                                                         *)
(* A revocation is written to the Store first. The Director that took it   *)
(* then pushes it to every Cell at once; each push is bounded and may be   *)
(* delivered, dropped, or time out. Independently, every Cell heartbeat    *)
(* lists the leases of its open splices, and the acknowledgement names the *)
(* ones that carry a revocation record; the Cell closes those with 4001.   *)
(* A lease that merely expired is not revoked: its splice lives on.        *)
(*                                                                         *)
(* Revocation records are kept for a retention window and then collected.  *)
(* The window is longer than a live Cell's heartbeat round trip, so the    *)
(* model represents it by that guarantee: a record may be collected once   *)
(* its lease has expired and every Cell that is not crashed has completed  *)
(* a heartbeat round trip begun after the record was written.              *)
(*                                                                         *)
(* Abstractions: Directors are stateless, so any of them answers a         *)
(* heartbeat from the Store alone and a Director crash only loses its own  *)
(* pushes; a heartbeat exchange is lost only when its Cell faults.         *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Directors,
    Cells,
    Leases,
    MaxFaults,                    \* Cell faults the environment injects
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    ReconcileOnHeartbeat,         \* the acknowledgement carries revoked_lease_ids
    ReconcileByRevocationRecord,  \* ... chosen by revocation record, not by "no longer live"
    ConcurrentFanOut,             \* pushes to different Cells do not wait for each other
    CollectAfterRetention         \* records outlive the retention window

ASSUME
    /\ IsFiniteSet(Directors) /\ IsFiniteSet(Cells) /\ IsFiniteSet(Leases)
    /\ MaxFaults \in Nat
    /\ {ReconcileOnHeartbeat, ReconcileByRevocationRecord, ConcurrentFanOut,
        CollectAfterRetention} \subseteq BOOLEAN

VARIABLES
    ttl,          \* Store, per lease: "live" or "expired"
    revoked,      \* Store: leases with a retained revocation record
    everRevoked,  \* history: leases that were ever revoked
    synced,       \* per record: Cells with a full heartbeat round trip since it was written
    mode,         \* per Cell: "ok", "unreachable", "hung" or "crashed"
    splice,       \* per Cell and lease: "none", "open" or "evicted" (closed with 4001)
    hb,           \* per Cell: the heartbeat exchange in progress
    pushes,       \* revocation pushes not yet finished
    faults

vars == <<ttl, revoked, everRevoked, synced, mode, splice, hb, pushes, faults>>

Push == [dir : Directors, lease : Leases, cell : Cells]
Heartbeat == [phase : {"idle", "sent", "acked"},
              active : SUBSET Leases,   \* active_lease_ids
              mark : SUBSET Leases,     \* records that already existed when it was sent
              kill : SUBSET Leases]     \* revoked_lease_ids
NoHeartbeat == [phase |-> "idle", active |-> {}, mark |-> {}, kill |-> {}]

TypeOK ==
    /\ ttl \in [Leases -> {"live", "expired"}]
    /\ revoked \subseteq Leases /\ everRevoked \subseteq Leases
    /\ synced \in [Leases -> SUBSET Cells]
    /\ mode \in [Cells -> {"ok", "unreachable", "hung", "crashed"}]
    /\ splice \in [Cells -> [Leases -> {"none", "open", "evicted"}]]
    /\ hb \in [Cells -> Heartbeat]
    /\ pushes \subseteq Push
    /\ faults \in 0 .. MaxFaults

Init ==
    /\ ttl = [l \in Leases |-> "live"]
    /\ revoked = {} /\ everRevoked = {}
    /\ synced = [l \in Leases |-> {}]
    /\ mode = [c \in Cells |-> "ok"]
    /\ splice = [c \in Cells |-> [l \in Leases |-> "none"]]
    /\ hb = [c \in Cells |-> NoHeartbeat]
    /\ pushes = {}
    /\ faults = 0

(***************************************************************************)
(* Leases and splices.                                                     *)
(***************************************************************************)
\* Lease verify refuses an expired or revoked lease.
Admit(c, l) ==
    /\ mode[c] = "ok" /\ splice[c][l] = "none"
    /\ ttl[l] = "live" /\ l \notin revoked
    /\ splice' = [splice EXCEPT ![c][l] = "open"]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, hb, pushes, faults>>

Close(c, l) ==
    /\ splice[c][l] = "open"
    /\ splice' = [splice EXCEPT ![c][l] = "none"]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, hb, pushes, faults>>

\* The lease reaches its TTL. Its splices stay open: expiry is not revocation.
NormalLeaseExpiry(l) ==
    /\ ttl[l] = "live"
    /\ ttl' = [ttl EXCEPT ![l] = "expired"]
    /\ UNCHANGED <<revoked, everRevoked, synced, mode, splice, hb, pushes, faults>>

(***************************************************************************)
(* Revocation: durable record, then a concurrent bounded fan-out.          *)
(***************************************************************************)
Revoke(d, l) ==
    /\ l \notin everRevoked
    /\ revoked' = revoked \cup {l}
    /\ everRevoked' = everRevoked \cup {l}
    /\ pushes' = pushes \cup {[dir |-> d, lease |-> l, cell |-> c] : c \in Cells}
    /\ UNCHANGED <<ttl, synced, mode, splice, hb, faults>>

\* With the rule off the fan-out is one Cell after another, so a push waits
\* for the same fan-out's push to a Cell that never answers.
Blocked(p) ==
    /\ ~ConcurrentFanOut
    /\ \E q \in pushes :
          q.dir = p.dir /\ q.lease = p.lease /\ q.cell # p.cell /\ mode[q.cell] = "hung"

PushDeliver(p) ==
    /\ p \in pushes /\ ~Blocked(p)
    /\ mode[p.cell] = "ok"
    /\ pushes' = pushes \ {p}
    /\ splice' = [splice EXCEPT ![p.cell][p.lease] = IF @ = "open" THEN "evicted" ELSE @]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, hb, faults>>

\* Dropped by the network, refused by an unreachable Cell, or timed out
\* against a hung one.
PushFail(p) ==
    /\ p \in pushes /\ ~Blocked(p)
    /\ pushes' = pushes \ {p}
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, splice, hb, faults>>

\* A Director holds nothing but its own pushes.
DirectorCrash(d) ==
    /\ \E p \in pushes : p.dir = d
    /\ pushes' = {p \in pushes : p.dir # d}
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, splice, hb, faults>>

(***************************************************************************)
(* Heartbeat reconciliation.                                               *)
(***************************************************************************)
HeartbeatSend(c) ==
    /\ mode[c] = "ok" /\ hb[c].phase = "idle"
    /\ hb' = [hb EXCEPT ![c] = [phase |-> "sent",
                                active |-> {l \in Leases : splice[c][l] = "open"},
                                mark |-> revoked,
                                kill |-> {}]]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, splice, pushes, faults>>

Reconcile(active) ==
    IF ~ReconcileOnHeartbeat THEN {}
    ELSE IF ReconcileByRevocationRecord THEN active \cap revoked
    ELSE {l \in active : ttl[l] # "live" \/ l \in revoked}

\* Any Director answers; the answer is a function of the Store.
HeartbeatServe(c) ==
    /\ hb[c].phase = "sent"
    /\ hb' = [hb EXCEPT ![c].phase = "acked", ![c].kill = Reconcile(hb[c].active)]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, mode, splice, pushes, faults>>

HeartbeatAck(c) ==
    /\ mode[c] = "ok" /\ hb[c].phase = "acked"
    /\ splice' = [splice EXCEPT ![c] =
                    [l \in Leases |-> IF l \in hb[c].kill /\ @[l] = "open" THEN "evicted" ELSE @[l]]]
    /\ synced' = [l \in Leases |->
                    IF l \in hb[c].mark \cap revoked THEN synced[l] \cup {c} ELSE synced[l]]
    /\ hb' = [hb EXCEPT ![c] = NoHeartbeat]
    /\ UNCHANGED <<ttl, revoked, everRevoked, mode, pushes, faults>>

RetentionElapsed(l) ==
    /\ ttl[l] = "expired"
    /\ \A c \in Cells : mode[c] # "crashed" => c \in synced[l]

RetentionGC(l) ==
    /\ l \in revoked
    /\ CollectAfterRetention => RetentionElapsed(l)
    /\ revoked' = revoked \ {l}
    /\ synced' = [synced EXCEPT ![l] = {}]
    /\ UNCHANGED <<ttl, everRevoked, mode, splice, hb, pushes, faults>>

(***************************************************************************)
(* Cell faults. A fault loses the heartbeat exchange in progress.          *)
(***************************************************************************)
Stall(c, how) ==
    /\ mode[c] = "ok" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ mode' = [mode EXCEPT ![c] = how]
    /\ hb' = [hb EXCEPT ![c] = NoHeartbeat]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, splice, pushes>>

Recover(c) ==
    /\ mode[c] \in {"unreachable", "hung"}
    /\ mode' = [mode EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, splice, hb, pushes, faults>>

\* A crashed Cell loses every splice, and whatever it had learnt.
Crash(c) ==
    /\ mode[c] # "crashed" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ mode' = [mode EXCEPT ![c] = "crashed"]
    /\ splice' = [splice EXCEPT ![c] = [l \in Leases |-> "none"]]
    /\ hb' = [hb EXCEPT ![c] = NoHeartbeat]
    /\ synced' = [l \in Leases |-> synced[l] \ {c}]
    /\ UNCHANGED <<ttl, revoked, everRevoked, pushes>>

Restart(c) ==
    /\ mode[c] = "crashed"
    /\ mode' = [mode EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<ttl, revoked, everRevoked, synced, splice, hb, pushes, faults>>

Next ==
    \/ \E c \in Cells, l \in Leases : Admit(c, l) \/ Close(c, l)
    \/ \E l \in Leases : NormalLeaseExpiry(l) \/ RetentionGC(l)
    \/ \E d \in Directors, l \in Leases : Revoke(d, l)
    \/ \E d \in Directors : DirectorCrash(d)
    \/ \E p \in pushes : PushDeliver(p) \/ PushFail(p)
    \/ \E c \in Cells :
          \/ HeartbeatSend(c) \/ HeartbeatServe(c) \/ HeartbeatAck(c)
          \/ Stall(c, "unreachable") \/ Stall(c, "hung")
          \/ Recover(c) \/ Crash(c) \/ Restart(c)

\* No fairness on pushes: every one of them may be dropped.
Fairness ==
    \A c \in Cells :
        /\ WF_vars(HeartbeatSend(c)) /\ WF_vars(HeartbeatServe(c))
        /\ WF_vars(HeartbeatAck(c)) /\ WF_vars(Recover(c))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* Only an explicitly revoked lease is ever closed with 4001. A splice whose
\* lease expired normally is never evicted by reconciliation.
NoFalseEvictionOfUnrevokedSplice ==
    \A c \in Cells, l \in Leases : splice[c][l] = "evicted" => l \in everRevoked

\* A push to a healthy Cell never waits behind a push to a hung one.
HungCellDoesNotBlockHealthyPush ==
    \A p \in pushes : mode[p.cell] = "ok" => ~Blocked(p)

(***************************************************************************)
(* Liveness: a revoked lease's splice is closed on every Cell, with no     *)
(* help from the pushes.                                                   *)
(***************************************************************************)
RevokedLeaseEventuallyClosed ==
    \A c \in Cells, l \in Leases :
        (l \in everRevoked /\ splice[c][l] = "open") ~> (splice[c][l] # "open")
=============================================================================
