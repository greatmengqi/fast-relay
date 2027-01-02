--------------------------- MODULE CellEvacuation ---------------------------
(***************************************************************************)
(* End-to-end evacuation of one Cell (the Source): drain, Host migration   *)
(* to a Target, a Target fault before the Host settles, rollback or        *)
(* supersession to a Backup, fencing of the Source's late seat reports,    *)
(* the grace-deadline eviction, and undrain racing a delayed decision.     *)
(*                                                                         *)
(* Drain decisions are persisted first. The Store numbers them: decision 1 *)
(* drains, 2 undrains, 3 drains again. A decision reaches the Source as a  *)
(* push or a heartbeat acknowledgement, both tagged with its number, in    *)
(* any order and any number of times.                                      *)
(*                                                                         *)
(* Abstractions: one Host; drain state is modelled for the Source only;    *)
(* the deadline timer is a cancellable token that may fire at any moment   *)
(* after it is armed, which covers every grace period including zero;      *)
(* a crash and its detection are one step; decisions in flight are lost    *)
(* with the Cell incarnation they were addressed to.                       *)
(***************************************************************************)
EXTENDS Integers, FiniteSets

CONSTANTS
    Cells,
    Source,                    \* the Cell being evacuated
    NoCell,                    \* model value: no Cell
    Capacity,                  \* Host slots per Cell
    MaxSplices,                \* splices per Cell
    MaxDecisions,              \* drain and undrain decisions an operator makes
    MaxFaults,                 \* crashes, disables and competing placements
    MaxInFlight,               \* seat reports in flight at once
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    FenceStaleDecision,        \* the Source ignores a decision older than the one it applied
    DrainArmsDeadline,         \* applying a drain arms its deadline timer
    CancelTimerOnUndrain,      \* applying an undrain cancels the deadline timer
    FenceStaleSeatReport,      \* a seat report for another (cell, epoch) is refused
    ReleaseSupersededSlot,     \* superseding a Target gives its reserved slot back
    RefuseSpliceWhileDraining  \* a draining Cell answers new splices with 503

ASSUME
    /\ IsFiniteSet(Cells) /\ Source \in Cells /\ NoCell \notin Cells
    /\ Capacity \in Nat \ {0} /\ MaxSplices \in Nat \ {0}
    /\ MaxDecisions \in Nat /\ MaxFaults \in Nat /\ MaxInFlight \in Nat \ {0}
    /\ {FenceStaleDecision, DrainArmsDeadline, CancelTimerOnUndrain, FenceStaleSeatReport,
        ReleaseSupersededSlot, RefuseSpliceWhileDraining} \subseteq BOOLEAN

VARIABLES
    \* Store
    status,       \* per Cell: "ok", "down" or "disabled" for new placements
    decision,     \* number of the newest drain decision for the Source; 0 is none
    route,        \* the Host's placement
    pendingFrom,  \* Cell the Host is migrating away from; NoCell once settled
    slots,        \* reserved Host slots per Cell
    other,        \* slots held by other Hosts
    minted,       \* history: highest epoch ever minted
    \* Source
    applied,      \* decision the Source acts on
    newest,       \* history: newest decision ever delivered to this incarnation
    timer,        \* decision whose deadline timer is armed; 0 is none
    \* Cells
    seat,         \* epoch of the Host seat a Cell believes it holds; 0 is none
    splices,      \* active splices per Cell
    \* Network and Host
    inbox,        \* decisions in flight to the Source
    reports,      \* seat reports in flight
    hostSeat,     \* where the Host's control connection is seated
    lease,        \* the outstanding lease
    \* History and environment
    evictions,    \* history: deadline evictions that closed at least one splice
    faults

storeVars == <<status, decision, route, pendingFrom, slots, other, minted>>
sourceVars == <<applied, newest, timer>>
vars == <<storeVars, sourceVars, seat, splices, inbox, reports, hostSeat, lease,
          evictions, faults>>

Decisions == 0 .. MaxDecisions
\* Every epoch after the first is minted after a distinct decision or fault.
Epochs == 0 .. (1 + MaxDecisions + MaxFaults)
Placement == [cell : Cells \cup {NoCell}, epoch : Epochs]
Nowhere == [cell |-> NoCell, epoch |-> 0]

IsDrain(g) == g % 2 = 1
StoreDraining == IsDrain(decision)
SourceDraining == IsDrain(applied)
Fit(c) == status[c] = "ok" /\ (c = Source => ~StoreDraining)
MustLeave(c) == status[c] = "down" \/ (c = Source /\ StoreDraining)

TypeOK ==
    /\ status \in [Cells -> {"ok", "down", "disabled"}]
    /\ decision \in Decisions
    /\ route \in [cell : Cells, epoch : Epochs \ {0}]
    /\ pendingFrom \in Cells \cup {NoCell}
    /\ slots \in [Cells -> 0 .. Capacity]
    /\ other \in [Cells -> 0 .. Capacity]
    /\ minted \in Epochs
    /\ applied \in Decisions /\ newest \in Decisions /\ timer \in Decisions
    /\ seat \in [Cells -> Epochs]
    /\ splices \in [Cells -> 0 .. MaxSplices]
    /\ inbox \subseteq Decisions \ {0}
    /\ reports \subseteq Placement /\ Cardinality(reports) <= MaxInFlight
    /\ hostSeat \in Placement
    /\ lease \in Placement
    /\ evictions \subseteq [by : Decisions, newest : Decisions]
    /\ faults \in 0 .. MaxFaults

\* The Host starts settled on the Source at epoch 1.
Init ==
    /\ status = [c \in Cells |-> "ok"]
    /\ decision = 0
    /\ route = [cell |-> Source, epoch |-> 1]
    /\ pendingFrom = NoCell
    /\ slots = [c \in Cells |-> IF c = Source THEN 1 ELSE 0]
    /\ other = [c \in Cells |-> 0]
    /\ minted = 1
    /\ applied = 0 /\ newest = 0 /\ timer = 0
    /\ seat = [c \in Cells |-> IF c = Source THEN 1 ELSE 0]
    /\ splices = [c \in Cells |-> 0]
    /\ inbox = {}
    /\ reports = {}
    /\ hostSeat = [cell |-> Source, epoch |-> 1]
    /\ lease = Nowhere
    /\ evictions = {}
    /\ faults = 0

(***************************************************************************)
(* Drain decisions: persisted first, then delivered.                       *)
(***************************************************************************)
Decide ==
    /\ decision < MaxDecisions
    /\ decision' = decision + 1
    /\ UNCHANGED <<status, route, pendingFrom, slots, other, minted, sourceVars,
                   seat, splices, inbox, reports, hostSeat, lease, evictions, faults>>

Drain == ~StoreDraining /\ Decide
Undrain == StoreDraining /\ Decide

\* A Director pushes the persisted decision or acknowledges a heartbeat with it.
Notify ==
    /\ decision > 0 /\ decision \notin inbox
    /\ status[Source] # "down"
    /\ inbox' = inbox \cup {decision}
    /\ UNCHANGED <<storeVars, sourceVars, seat, splices, reports, hostSeat, lease,
                   evictions, faults>>

ApplyDecision(g) ==
    /\ g \in inbox
    /\ inbox' = inbox \ {g}
    /\ newest' = IF g > newest THEN g ELSE newest
    /\ IF g > applied \/ (~FenceStaleDecision /\ g # applied)
         THEN /\ applied' = g
              /\ timer' = IF IsDrain(g) THEN (IF DrainArmsDeadline THEN g ELSE 0)
                          ELSE IF CancelTimerOnUndrain THEN 0 ELSE timer
         ELSE UNCHANGED <<applied, timer>>
    /\ UNCHANGED <<storeVars, seat, splices, reports, hostSeat, lease, evictions, faults>>

\* The grace deadline: what is still open on the Source is closed with 4002.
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
(* Migration. A Target's slot is reserved when the placement moves; the    *)
(* Source's slot is released when the Host settles.                        *)
(***************************************************************************)
BeginMigration ==
    /\ pendingFrom = NoCell
    /\ MustLeave(route.cell)
    /\ \E t \in Cells \ {route.cell} :
          /\ Fit(t) /\ slots[t] < Capacity
          /\ route' = [cell |-> t, epoch |-> route.epoch + 1]
          /\ slots' = [slots EXCEPT ![t] = @ + 1]
    /\ pendingFrom' = route.cell
    /\ minted' = route'.epoch
    /\ UNCHANGED <<status, decision, other, sourceVars, seat, splices, inbox,
                   reports, hostSeat, lease, evictions, faults>>

\* The Target failed or was disabled before the Host settled, and the Source
\* is healthy and no longer draining: the Host stays, under a new epoch.
Rollback ==
    /\ pendingFrom # NoCell
    /\ ~Fit(route.cell) /\ Fit(pendingFrom)
    /\ route' = [cell |-> pendingFrom, epoch |-> route.epoch + 1]
    /\ slots' = [slots EXCEPT ![route.cell] = @ - 1]
    /\ pendingFrom' = NoCell
    /\ minted' = route'.epoch
    /\ UNCHANGED <<status, decision, other, sourceVars, seat, splices, inbox,
                   reports, hostSeat, lease, evictions, faults>>

\* Same fault, but a Backup takes the Host: one transaction moves the reservation.
Supersede ==
    /\ pendingFrom # NoCell
    /\ ~Fit(route.cell)
    /\ \E b \in Cells \ {route.cell, pendingFrom} :
          /\ Fit(b) /\ slots[b] < Capacity
          /\ route' = [cell |-> b, epoch |-> route.epoch + 1]
          /\ slots' = [slots EXCEPT ![b] = @ + 1,
                                    ![route.cell] = IF ReleaseSupersededSlot THEN @ - 1 ELSE @]
    /\ minted' = route'.epoch
    /\ UNCHANGED <<status, decision, pendingFrom, other, sourceVars, seat, splices,
                   inbox, reports, hostSeat, lease, evictions, faults>>

\* The Host registers with the Cell of the current placement.
HostConnect ==
    LET c == route.cell IN
    /\ hostSeat # route
    /\ status[c] # "down"
    /\ pendingFrom # NoCell => status[c] = "ok"   \* a disabled Cell takes no new Host
    /\ c = Source => ~SourceDraining              \* 503 cell_draining
    /\ hostSeat' = route
    /\ seat' = [seat EXCEPT ![c] = route.epoch]
    /\ IF pendingFrom # NoCell
         THEN /\ slots' = [slots EXCEPT ![pendingFrom] = @ - 1]
              /\ pendingFrom' = NoCell
         ELSE UNCHANGED <<slots, pendingFrom>>
    /\ UNCHANGED <<status, decision, route, other, minted, sourceVars, splices,
                   inbox, reports, lease, evictions, faults>>

(***************************************************************************)
(* Splices. A lease is resolved against the placement and presented later. *)
(***************************************************************************)
IssueLease ==
    /\ lease = Nowhere
    /\ Fit(route.cell)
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
          /\ (RefuseSpliceWhileDraining /\ c = Source) => ~SourceDraining
         THEN splices' = [splices EXCEPT ![c] = @ + 1]
         ELSE UNCHANGED splices
    /\ UNCHANGED <<storeVars, sourceVars, seat, inbox, reports, hostSeat, evictions, faults>>

CloseSplice(c) ==
    /\ splices[c] > 0
    /\ splices' = [splices EXCEPT ![c] = @ - 1]
    /\ UNCHANGED <<storeVars, sourceVars, seat, inbox, reports, hostSeat, lease,
                   evictions, faults>>

(***************************************************************************)
(* Seat reports: a fenced Source that heartbeats late. Only the Source can *)
(* hold an outranked seat; any other Cell loses its seat with its process. *)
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
         ELSE IF FenceStaleSeatReport
           THEN /\ seat' = [seat EXCEPT ![m.cell] = IF @ = m.epoch THEN 0 ELSE @]
                /\ hostSeat' = IF hostSeat = m THEN Nowhere ELSE hostSeat
                /\ UNCHANGED route
           ELSE /\ route' = m
                /\ UNCHANGED <<seat, hostSeat>>
    /\ UNCHANGED <<status, decision, pendingFrom, slots, other, minted, sourceVars,
                   splices, inbox, lease, evictions, faults>>

(***************************************************************************)
(* Environment.                                                            *)
(***************************************************************************)
Crash(c) ==
    /\ status[c] # "down" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ status' = [status EXCEPT ![c] = "down"]
    /\ seat' = [seat EXCEPT ![c] = 0]
    /\ splices' = [splices EXCEPT ![c] = 0]
    /\ hostSeat' = IF hostSeat.cell = c THEN Nowhere ELSE hostSeat
    /\ IF c = Source
         THEN applied' = 0 /\ newest' = 0 /\ timer' = 0 /\ inbox' = {}
         ELSE UNCHANGED <<sourceVars, inbox>>
    /\ UNCHANGED <<decision, route, pendingFrom, slots, other, minted, reports,
                   lease, evictions>>

Recover(c) ==
    /\ status[c] = "down"
    /\ status' = [status EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<decision, route, pendingFrom, slots, other, minted, sourceVars,
                   seat, splices, inbox, reports, hostSeat, lease, evictions, faults>>

Disable(c) ==
    /\ c # Source /\ status[c] = "ok" /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ status' = [status EXCEPT ![c] = "disabled"]
    /\ UNCHANGED <<decision, route, pendingFrom, slots, other, minted, sourceVars,
                   seat, splices, inbox, reports, hostSeat, lease, evictions>>

Enable(c) ==
    /\ status[c] = "disabled"
    /\ status' = [status EXCEPT ![c] = "ok"]
    /\ UNCHANGED <<decision, route, pendingFrom, slots, other, minted, sourceVars,
                   seat, splices, inbox, reports, hostSeat, lease, evictions, faults>>

\* Another Host takes a slot, which is how a Target comes to lack capacity.
OtherArrive(c) ==
    /\ status[c] = "ok" /\ slots[c] < Capacity /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ slots' = [slots EXCEPT ![c] = @ + 1]
    /\ other' = [other EXCEPT ![c] = @ + 1]
    /\ UNCHANGED <<status, decision, route, pendingFrom, minted, sourceVars, seat,
                   splices, inbox, reports, hostSeat, lease, evictions>>

OtherLeave(c) ==
    /\ other[c] > 0
    /\ slots' = [slots EXCEPT ![c] = @ - 1]
    /\ other' = [other EXCEPT ![c] = @ - 1]
    /\ UNCHANGED <<status, decision, route, pendingFrom, minted, sourceVars, seat,
                   splices, inbox, reports, hostSeat, lease, evictions, faults>>

Next ==
    \/ Drain \/ Undrain \/ Notify \/ TimerFire \/ ReportSeat
    \/ \E g \in inbox : ApplyDecision(g)
    \/ BeginMigration \/ Rollback \/ Supersede \/ HostConnect
    \/ IssueLease \/ AdmitSplice
    \/ \E c \in Cells : CloseSplice(c) \/ Crash(c) \/ Recover(c)
                            \/ Disable(c) \/ Enable(c) \/ OtherArrive(c) \/ OtherLeave(c)
    \/ \E m \in reports : DeliverReport(m)

Fairness ==
    /\ WF_vars(Notify) /\ WF_vars(TimerFire)
    /\ \A g \in Decisions \ {0} : WF_vars(ApplyDecision(g))
    /\ WF_vars(BeginMigration) /\ WF_vars(Rollback) /\ WF_vars(Supersede)
    /\ WF_vars(HostConnect)
    /\ \A c \in Cells : WF_vars(Recover(c)) /\ WF_vars(Enable(c)) /\ WF_vars(OtherLeave(c))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* A deadline only ever closes splices on behalf of the newest decision the
\* Source has seen. The timer of a drain that was undrained, or replaced,
\* never does.
NoPostUndrainEviction == \A ev \in evictions : ev.by = ev.newest

\* The placement is always the newest one minted: a late seat report never
\* reinstates an older (cell, epoch).
NoStaleSourceResurrection == route.epoch = minted

\* Slot counters match the placements that exist: nothing leaked, nothing
\* negative, nothing above capacity, across rollback and supersession.
HostSlots(c) == (IF route.cell = c THEN 1 ELSE 0) + (IF pendingFrom = c THEN 1 ELSE 0)
ExactCapacityAccounting ==
    \A c \in Cells : slots[c] = HostSlots(c) + other[c] /\ slots[c] >= 0 /\ slots[c] <= Capacity

\* A step that opens a splice on the Source is never taken while it drains.
NoNewAdmissionWhileDraining ==
    [][splices'[Source] > splices[Source] => ~SourceDraining]_vars

(***************************************************************************)
(* Liveness: a Source that stays draining ends up with no splice, no seat  *)
(* and no placement.                                                       *)
(***************************************************************************)
Quiesced ==
    /\ splices[Source] = 0 /\ seat[Source] = 0
    /\ route.cell # Source /\ pendingFrom # Source

EventualCellQuiescence == <>[]StoreDraining => <>[]Quiesced
=============================================================================
