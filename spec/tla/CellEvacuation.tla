--------------------------- MODULE CellEvacuation ---------------------------
(***************************************************************************)
(* Evacuation of one Cell (the Source): drain, Host migration, a Target    *)
(* that fails, closes or fills before the Host is seated, fencing of the   *)
(* Source's late seat reports, the grace-deadline eviction, and undrain    *)
(* racing a delayed decision.                                              *)
(*                                                                         *)
(* Code this follows (crates/):                                            *)
(*   relay-store/src/portable.rs  set_drain (drain_generation + 1,         *)
(*                                 RETURNING), touch_cell, candidates      *)
(*   relay-store/src/engine.rs    set_cell_drain, assign_tx, choose_cell,  *)
(*                                 keeps_placement, join_effects           *)
(*   relay-store/src/postgres.rs  lock_host_slots                          *)
(*   relay-core/src/director/admin.rs  change_drain, push_drain            *)
(*   relay-core/src/cell/mod.rs   DrainDecision, CellState::set_drain,     *)
(*                                 finish_drain, reserve, heartbeat_once   *)
(*   relay-core/src/cell/control.rs  CellState::seat                       *)
(*   relay-sdk/src/host.rs        SessionEnd::Draining, Agent::recover     *)
(*                                                                         *)
(* Every drain and undrain is recorded first and gets the next             *)
(* drain_generation in the statement that records it. The decision reaches *)
(* the Source as a push (CellDrainRequest.generation) and in every         *)
(* heartbeat answer (HeartbeatResponse.drain_generation), in any order and *)
(* any number of times. The Source drops a decision older than the one in  *)
(* force. A restarted Source is at generation 0 again.                     *)
(*                                                                         *)
(* A Host is moved by the same placement as any other: nothing is reserved *)
(* ahead. A Cell's hosts are counted from the routes, and the count is     *)
(* taken again under the Cell's placement lock before the route is         *)
(* written. A Target that stops being live before the Host is seated is    *)
(* left by the next placement, back to the Source if it is live and no     *)
(* longer draining, or to another Cell.                                    *)
(*                                                                         *)
(* Abstractions: one Host, other Hosts only as a count per Cell; drain     *)
(* state for the Source only; every drain has a deadline, whose timer is a *)
(* token that may fire at any moment after it is armed (every grace period *)
(* including zero); a crash and its detection are one step; a fenced seat  *)
(* is closed in the step that applies its report. finish_drain also checks *)
(* that the Cell is still draining; the model relies on the token alone.   *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Cells,
    Source,                     \* the Cell being evacuated
    NoCell,                     \* model value: no Cell
    Capacity,                   \* max_hosts of every Cell
    MaxSplices,                 \* splices per Cell
    MaxDecisions,               \* drain and undrain decisions an operator makes
    MaxFaults,                  \* crashes, closures and other Hosts arriving
    MaxInFlight,                \* seat reports in flight at once
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    FenceStaleDecision,         \* set_drain drops a decision below the generation in force
    DrainArmsDeadline,          \* applying a drain arms its deadline timer
    CancelTimerOnUndrain,       \* applying an undrain cancels the deadline timer
    FenceStaleSeatReport,       \* a reported seat takes the route only above its epoch
    PlacementLocksCell,         \* a placement counts the Cell's hosts again under its lock
    RefuseSpliceWhileDraining   \* reserve answers 503 cell_draining

ASSUME
    /\ IsFiniteSet(Cells) /\ Source \in Cells /\ NoCell \notin Cells
    /\ Capacity \in Nat \ {0} /\ MaxSplices \in Nat \ {0}
    /\ MaxDecisions \in Nat /\ MaxFaults \in Nat /\ MaxInFlight \in Nat \ {0}
    /\ {FenceStaleDecision, DrainArmsDeadline, CancelTimerOnUndrain, FenceStaleSeatReport,
        PlacementLocksCell, RefuseSpliceWhileDraining} \subseteq BOOLEAN

VARIABLES
    \* Store
    status,     \* per Cell: "ok", "down", or "closed" to new Hosts (existing_only, not ready)
    decision,   \* Source: cells.drain_generation and cells.draining
    route,      \* the Host's routes row
    other,      \* per Cell: routes of other Hosts
    \* Placements in flight, between counting a Cell's hosts and writing the route
    move,       \* Cell chosen for the Host; NoCell when none
    arrival,    \* Cell chosen for another Host; NoCell when none
    \* Source (cell/mod.rs Drain)
    applied,    \* generation and draining flag in force
    timer,      \* generation of the drain whose deadline timer is armed; 0 is none
    newest,     \* history: highest generation this incarnation was shown
    \* Cells
    seat,       \* route_epoch of the Host's seat on a Cell; 0 is none
    splices,    \* active splices per Cell
    \* Network, Host, Dialer
    inbox,      \* decisions in flight to the Source
    reports,    \* seat feed pages in flight
    hostSeat,   \* where the Host's Control connection is seated
    lease,      \* the outstanding dialer_lease
    \* History and environment
    evictions,  \* history: deadline evictions that closed at least one splice
    faults

storeVars == <<status, decision, route, other, move, arrival>>
sourceVars == <<applied, timer, newest>>
vars == <<storeVars, sourceVars, seat, splices, inbox, reports, hostSeat, lease,
          evictions, faults>>

Generations == 0 .. MaxDecisions
Decision == [gen : Generations, draining : BOOLEAN]
\* Every epoch after the first is minted after a distinct decision or fault.
Epochs == 0 .. (1 + MaxDecisions + MaxFaults)
Placement == [cell : Cells \cup {NoCell}, epoch : Epochs]
Nowhere == [cell |-> NoCell, epoch |-> 0]

Max(a, b) == IF a >= b THEN a ELSE b
\* cell_is_live and not draining: what lets a Host keep its placement.
Live(c) == status[c] # "down" /\ (c = Source => ~decision.draining)
\* A candidate for a Host that is being placed.
Open(c) == status[c] = "ok" /\ (c = Source => ~decision.draining)
\* assigned_routes: counted from the routes, never stored.
Hosts(c) == (IF route.cell = c THEN 1 ELSE 0) + other[c]
\* The Host asks again when it is not seated where the route says, or when
\* the Source told it to move.
HostAsks ==
    \/ hostSeat # route
    \/ IF hostSeat.cell = Source THEN applied.draining ELSE FALSE

TypeOK ==
    /\ status \in [Cells -> {"ok", "down", "closed"}]
    /\ decision \in Decision
    /\ route \in [cell : Cells, epoch : Epochs \ {0}]
    /\ other \in [Cells -> 0 .. Capacity]
    /\ move \in Cells \cup {NoCell} /\ arrival \in Cells \cup {NoCell}
    /\ applied \in Decision /\ timer \in Generations /\ newest \in Generations
    /\ seat \in [Cells -> Epochs]
    /\ splices \in [Cells -> 0 .. MaxSplices]
    /\ inbox \subseteq Decision
    /\ reports \subseteq Placement /\ Cardinality(reports) <= MaxInFlight
    /\ hostSeat \in Placement
    /\ lease \in Placement
    /\ evictions \subseteq [by : Generations, newest : Generations]
    /\ faults \in 0 .. MaxFaults

\* The Host starts seated on the Source at epoch 1.
Init ==
    /\ status = [c \in Cells |-> "ok"]
    /\ decision = [gen |-> 0, draining |-> FALSE]
    /\ route = [cell |-> Source, epoch |-> 1]
    /\ other = [c \in Cells |-> 0]
    /\ move = NoCell /\ arrival = NoCell
    /\ applied = [gen |-> 0, draining |-> FALSE]
    /\ timer = 0 /\ newest = 0
    /\ seat = [c \in Cells |-> IF c = Source THEN 1 ELSE 0]
    /\ splices = [c \in Cells |-> 0]
    /\ inbox = {}
    /\ reports = {}
    /\ hostSeat = [cell |-> Source, epoch |-> 1]
    /\ lease = Nowhere
    /\ evictions = {}
    /\ faults = 0

(***************************************************************************)
(* Drain decisions (set_cell_drain, change_drain, set_drain).              *)
(***************************************************************************)
Decide(draining) ==
    /\ decision.gen < MaxDecisions
    /\ decision' = [gen |-> decision.gen + 1, draining |-> draining]
    /\ UNCHANGED <<status, route, other, move, arrival, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions, faults>>

\* A repeated drain is a new decision with a new deadline.
Drain == Decide(TRUE)
Undrain == decision.draining /\ Decide(FALSE)

\* push_drain, or the answer to a heartbeat: the decision in force at the Store.
Notify ==
    /\ decision.gen > 0 /\ decision \notin inbox
    /\ status[Source] # "down"
    /\ inbox' = inbox \cup {decision}
    /\ UNCHANGED <<storeVars, sourceVars, seat, splices, reports, hostSeat, lease,
                   evictions, faults>>

\* set_drain. The generation is adopted; the timer is touched only when the
\* decision differs from the one in force.
ApplyDecision(m) ==
    LET same == /\ m.draining = applied.draining
                /\ m.draining => m.gen = applied.gen
    IN
    /\ m \in inbox /\ status[Source] # "down"
    /\ inbox' = inbox \ {m}
    /\ newest' = Max(newest, m.gen)
    /\ IF FenceStaleDecision /\ m.gen < applied.gen
         THEN UNCHANGED <<applied, timer>>
         ELSE /\ applied' = m
              /\ timer' = IF same THEN timer
                          ELSE IF m.draining THEN (IF DrainArmsDeadline THEN m.gen ELSE 0)
                          ELSE IF CancelTimerOnUndrain THEN 0 ELSE timer
    /\ UNCHANGED <<storeVars, seat, splices, reports, hostSeat, lease, evictions, faults>>

\* finish_drain: what is still open on the Source is closed with 4002.
TimerFire ==
    /\ timer # 0
    /\ timer' = 0
    /\ evictions' = IF splices[Source] > 0
                      THEN evictions \cup {[by |-> timer, newest |-> newest]}
                      ELSE evictions
    /\ splices' = [splices EXCEPT ![Source] = 0]
    /\ seat' = [seat EXCEPT ![Source] = 0]
    /\ hostSeat' = IF hostSeat.cell = Source THEN Nowhere ELSE hostSeat
    /\ UNCHANGED <<storeVars, applied, newest, inbox, reports, lease, faults>>

(***************************************************************************)
(* Placement (assign_tx). Candidates are read with their host counts; the  *)
(* chosen Cell is then locked and counted again (lock_host_slots).         *)
(***************************************************************************)
MoveRead ==
    /\ HostAsks /\ move = NoCell
    /\ ~Live(route.cell)
    /\ \E t \in Cells \ {route.cell} :
          /\ Open(t) /\ Hosts(t) < Capacity
          /\ move' = t
    /\ UNCHANGED <<status, decision, route, other, arrival, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions, faults>>

MoveCommit ==
    /\ move # NoCell
    /\ move' = NoCell
    /\ IF PlacementLocksCell => Hosts(move) < Capacity
         THEN route' = [cell |-> move, epoch |-> route.epoch + 1]
         ELSE UNCHANGED route                       \* the Cell filled first: choose again
    /\ UNCHANGED <<status, decision, other, arrival, sourceVars, seat, splices, inbox,
                   reports, hostSeat, lease, evictions, faults>>

\* Another Host is placed the same way, which is how a Target comes to be full.
ArriveRead(c) ==
    /\ arrival = NoCell /\ faults < MaxFaults
    /\ Open(c) /\ Hosts(c) < Capacity
    /\ arrival' = c
    /\ faults' = faults + 1
    /\ UNCHANGED <<status, decision, route, other, move, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions>>

ArriveCommit ==
    /\ arrival # NoCell
    /\ arrival' = NoCell
    /\ IF PlacementLocksCell => Hosts(arrival) < Capacity
         THEN other' = [other EXCEPT ![arrival] = @ + 1]
         ELSE UNCHANGED other
    /\ UNCHANGED <<status, decision, route, move, sourceVars, seat, splices, inbox,
                   reports, hostSeat, lease, evictions, faults>>

OtherLeave(c) ==
    /\ other[c] > 0
    /\ other' = [other EXCEPT ![c] = @ - 1]
    /\ UNCHANGED <<status, decision, route, move, arrival, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions, faults>>

\* CellState::seat: 4002 from a draining Cell, 4429 cell_full from a full one.
HostConnect ==
    LET c == route.cell IN
    /\ hostSeat # route
    /\ status[c] # "down"
    /\ c = Source => ~applied.draining
    /\ other[c] < Capacity
    /\ hostSeat' = route
    /\ seat' = [seat EXCEPT ![c] = route.epoch]
    /\ UNCHANGED <<storeVars, sourceVars, splices, inbox, reports, lease, evictions, faults>>

(***************************************************************************)
(* Splices. A lease is resolved against the route and presented later.     *)
(***************************************************************************)
IssueLease ==
    /\ lease = Nowhere
    /\ Live(route.cell) /\ seat[route.cell] = route.epoch
    /\ lease' = route
    /\ UNCHANGED <<storeVars, sourceVars, seat, splices, inbox, reports, hostSeat,
                   evictions, faults>>

AdmitSplice ==
    LET c == lease.cell IN
    /\ lease # Nowhere
    /\ lease' = Nowhere
    /\ IF /\ status[c] # "down"
          /\ lease = route /\ seat[c] = lease.epoch
          /\ splices[c] < MaxSplices
          /\ (RefuseSpliceWhileDraining /\ c = Source) => ~applied.draining
         THEN splices' = [splices EXCEPT ![c] = @ + 1]
         ELSE UNCHANGED splices
    /\ UNCHANGED <<storeVars, sourceVars, seat, inbox, reports, hostSeat, evictions, faults>>

CloseSplice(c) ==
    /\ splices[c] > 0
    /\ splices' = [splices EXCEPT ![c] = @ - 1]
    /\ UNCHANGED <<storeVars, sourceVars, seat, inbox, reports, hostSeat, lease,
                   evictions, faults>>

(***************************************************************************)
(* Seat reports of the Source (join_effects). Only the Source can hold an  *)
(* outranked seat; any other Cell loses its seat with its process.         *)
(***************************************************************************)
ReportSeat ==
    LET m == [cell |-> Source, epoch |-> seat[Source]] IN
    /\ status[Source] # "down" /\ seat[Source] # 0
    /\ m \notin reports /\ Cardinality(reports) < MaxInFlight
    /\ reports' = reports \cup {m}
    /\ UNCHANGED <<storeVars, sourceVars, seat, splices, inbox, hostSeat, lease,
                   evictions, faults>>

DeliverReport(m) ==
    /\ m \in reports
    /\ reports' = reports \ {m}
    /\ IF m = route
         THEN UNCHANGED <<route, seat, hostSeat>>
         ELSE IF FenceStaleSeatReport => route.epoch < m.epoch
           THEN /\ route' = m
                /\ UNCHANGED <<seat, hostSeat>>
           ELSE \* Outranked: the heartbeat answer fences it and the Cell closes it (4409).
                /\ seat' = [seat EXCEPT ![m.cell] = IF @ = m.epoch THEN 0 ELSE @]
                /\ hostSeat' = IF hostSeat = m THEN Nowhere ELSE hostSeat
                /\ UNCHANGED route
    /\ UNCHANGED <<status, decision, other, move, arrival, sourceVars, splices, inbox,
                   lease, evictions, faults>>

(***************************************************************************)
(* Environment.                                                            *)
(***************************************************************************)
\* A restarted Source knows no generation. Decisions in flight stay in flight.
Crash(c) ==
    /\ status[c] # "down" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ status' = [status EXCEPT ![c] = "down"]
    /\ seat' = [seat EXCEPT ![c] = 0]
    /\ splices' = [splices EXCEPT ![c] = 0]
    /\ hostSeat' = IF hostSeat.cell = c THEN Nowhere ELSE hostSeat
    /\ IF c = Source
         THEN applied' = [gen |-> 0, draining |-> FALSE] /\ timer' = 0 /\ newest' = 0
         ELSE UNCHANGED sourceVars
    /\ UNCHANGED <<decision, route, other, move, arrival, inbox, reports, lease, evictions>>

Recover(c) ==
    /\ status[c] = "down"
    /\ status' = [status EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<decision, route, other, move, arrival, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions, faults>>

Close(c) ==
    /\ c # Source /\ status[c] = "ok" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ status' = [status EXCEPT ![c] = "closed"]
    /\ UNCHANGED <<decision, route, other, move, arrival, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions>>

Reopen(c) ==
    /\ status[c] = "closed"
    /\ status' = [status EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<decision, route, other, move, arrival, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions, faults>>

Next ==
    \/ Drain \/ Undrain \/ Notify \/ TimerFire \/ ReportSeat
    \/ \E m \in inbox : ApplyDecision(m)
    \/ MoveRead \/ MoveCommit \/ ArriveCommit \/ HostConnect
    \/ IssueLease \/ AdmitSplice
    \/ \E c \in Cells : ArriveRead(c) \/ OtherLeave(c) \/ CloseSplice(c) \/ Crash(c)
                            \/ Recover(c) \/ Close(c) \/ Reopen(c)
    \/ \E m \in reports : DeliverReport(m)

Fairness ==
    /\ WF_vars(Notify) /\ WF_vars(TimerFire)
    /\ \A m \in Decision : WF_vars(ApplyDecision(m))
    /\ WF_vars(MoveRead) /\ WF_vars(MoveCommit) /\ WF_vars(ArriveCommit)
    /\ WF_vars(HostConnect)
    /\ \A c \in Cells : WF_vars(Recover(c)) /\ WF_vars(Reopen(c)) /\ WF_vars(OtherLeave(c))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* A deadline only ever closes splices on behalf of the newest decision the
\* Source has been shown. The timer of a drain that was undrained, or
\* replaced by a later drain, never does.
NoPostUndrainEviction == \A ev \in evictions : ev.by = ev.newest

\* A late seat report never reinstates an older (cell, epoch).
NoStaleSourceResurrection == [][route'.epoch >= route.epoch]_vars

\* No Cell is given more Hosts than it takes, however placements interleave.
ExactCapacityAccounting == \A c \in Cells : Hosts(c) <= Capacity

\* A step that opens a splice on the Source is never taken while it drains.
NoNewAdmissionWhileDraining ==
    [][splices'[Source] > splices[Source] => ~applied.draining]_vars

(***************************************************************************)
(* Liveness: a Source that stays draining ends up with no splice, no seat  *)
(* and no route.                                                           *)
(***************************************************************************)
Quiesced == splices[Source] = 0 /\ seat[Source] = 0 /\ route.cell # Source

EventualCellQuiescence == <>[](decision.draining) => <>[]Quiesced
=============================================================================
