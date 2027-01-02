------------------------- MODULE RouteEpochFencing -------------------------
(***************************************************************************)
(* Route-epoch fencing for one endpoint (one Host) placed by stateless,    *)
(* active-active Directors over a single authoritative Store.              *)
(*                                                                         *)
(* The Store holds the endpoint's placement (cell, epoch). Directors race  *)
(* on /v1/assign: each reads the placement, then commits against the epoch *)
(* it read. Moving the Host mints epoch + 1. A lease, an assignment ticket *)
(* and a Cell's seat report all carry the epoch they were issued under, and *)
(* anything that does not carry the current (cell, epoch) is refused with  *)
(* 409 epoch_stale.                                                        *)
(*                                                                         *)
(* Abstractions: one endpoint; the Director's verify and the Cell's splice *)
(* registration are one step, taken at the Store transaction; failure      *)
(* detection is an event of the Store, right (DetectCrash) or wrong        *)
(* (Suspect); seat reports are delayed and reordered but not lost.         *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Directors,            \* stateless Directors racing on /v1/assign
    Cells,
    Dialers,
    NoCell,               \* model value: no Cell
    MaxFaults,            \* crashes plus wrong suspicions the environment injects
    MaxInFlight,          \* seat reports in flight at once
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    AssignIsCAS,          \* /v1/assign commits only against the placement it read
    VerifyChecksEpoch,    \* lease verify requires the current (cell, epoch)
    FenceStaleSeatReport, \* a seat report for another (cell, epoch) is refused
    DrainTellsHostToMove  \* a draining Cell tells its Host to ask for a new placement

ASSUME
    /\ IsFiniteSet(Directors) /\ IsFiniteSet(Cells) /\ IsFiniteSet(Dialers)
    /\ NoCell \notin Cells
    /\ MaxFaults \in Nat /\ MaxInFlight \in Nat \ {0}
    /\ {AssignIsCAS, VerifyChecksEpoch, FenceStaleSeatReport, DrainTellsHostToMove}
          \subseteq BOOLEAN

VARIABLES
    cellUp,    \* Cell process is running
    cellSeat,  \* epoch of the Host seat a Cell believes it holds; 0 is none
    healthy,   \* Store: the Cell passes failure detection
    draining,  \* Store: the Cell is being drained
    route,     \* Store: the endpoint's placement
    assign,    \* per Director: the /v1/assign in flight and the placement it read
    ticket,    \* assignment ticket held by the Host
    hostSeat,  \* where the Host's control connection is seated
    lease,     \* per Dialer: the lease it holds
    reports,   \* seat reports in flight; delivered in any order
    admitted,  \* history: each admitted splice and the placement in force then
    faults     \* faults injected so far

vars == <<cellUp, cellSeat, healthy, draining, route, assign, ticket, hostSeat,
          lease, reports, admitted, faults>>

\* Every epoch is minted after a distinct fault or drain, plus the first one.
Epochs == 0 .. (MaxFaults + Cardinality(Cells))
Placement == [cell : Cells \cup {NoCell}, epoch : Epochs]
Nowhere == [cell |-> NoCell, epoch |-> 0]
Idle == [busy |-> FALSE, seen |-> Nowhere]

Eligible(c) == healthy[c] /\ ~draining[c]
RouteServable == route.cell # NoCell /\ Eligible(route.cell)
\* The Host asks when it has no seat, or when its Cell drains; it keeps the old
\* seat until it is seated elsewhere.
HostWantsTicket ==
    /\ ticket = Nowhere
    /\ IF hostSeat = Nowhere THEN TRUE
       ELSE DrainTellsHostToMove /\ draining[hostSeat.cell]

TypeOK ==
    /\ cellUp \in [Cells -> BOOLEAN]
    /\ cellSeat \in [Cells -> Epochs]
    /\ healthy \in [Cells -> BOOLEAN]
    /\ draining \in [Cells -> BOOLEAN]
    /\ route \in Placement
    /\ assign \in [Directors -> [busy : BOOLEAN, seen : Placement]]
    /\ ticket \in Placement
    /\ hostSeat \in Placement
    /\ lease \in [Dialers -> Placement]
    /\ reports \subseteq Placement /\ Cardinality(reports) <= MaxInFlight
    /\ admitted \subseteq [cell : Cells, epoch : Epochs, auth : Placement]
    /\ faults \in 0 .. MaxFaults

Init ==
    /\ cellUp = [c \in Cells |-> TRUE]
    /\ cellSeat = [c \in Cells |-> 0]
    /\ healthy = [c \in Cells |-> TRUE]
    /\ draining = [c \in Cells |-> FALSE]
    /\ route = Nowhere
    /\ assign = [d \in Directors |-> Idle]
    /\ ticket = Nowhere
    /\ hostSeat = Nowhere
    /\ lease = [a \in Dialers |-> Nowhere]
    /\ reports = {}
    /\ admitted = {}
    /\ faults = 0

(***************************************************************************)
(* /v1/assign, in two steps so that Directors interleave.                  *)
(***************************************************************************)
AssignRead(d) ==
    /\ HostWantsTicket
    /\ ~assign[d].busy
    /\ assign' = [assign EXCEPT ![d] = [busy |-> TRUE, seen |-> route]]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, route, ticket, hostSeat,
                   lease, reports, admitted, faults>>

Grant(t) == ticket' = IF HostWantsTicket THEN t ELSE ticket

AssignCommit(d) ==
    LET seen == assign[d].seen IN
    /\ assign[d].busy
    /\ assign' = [assign EXCEPT ![d] = Idle]
    /\ IF AssignIsCAS /\ seen # route
         THEN UNCHANGED <<route, ticket>>          \* lost the race; the Host asks again
         ELSE IF seen.cell # NoCell /\ Eligible(seen.cell)
           THEN Grant(seen) /\ UNCHANGED route     \* sticky: same Cell, same epoch
           ELSE \/ \E c \in Cells :
                     /\ Eligible(c)
                     /\ route' = [cell |-> c, epoch |-> seen.epoch + 1]
                     /\ Grant(route')
                \/ /\ ~\E c \in Cells : Eligible(c)
                   /\ UNCHANGED <<route, ticket>>  \* 503: nowhere to place
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, hostSeat, lease, reports,
                   admitted, faults>>

\* The Cell accepts a ticket only for the current placement.
HostConnect ==
    /\ ticket # Nowhere
    /\ ticket' = Nowhere
    /\ IF cellUp[ticket.cell] /\ ticket = route /\ ~draining[ticket.cell]
         THEN /\ hostSeat' = ticket
              /\ cellSeat' = [cellSeat EXCEPT ![ticket.cell] = ticket.epoch]
         ELSE UNCHANGED <<hostSeat, cellSeat>>     \* 409 epoch_stale or 503
    /\ UNCHANGED <<cellUp, healthy, draining, route, assign, lease, reports,
                   admitted, faults>>

(***************************************************************************)
(* Dialers: a lease is bound to the placement it was resolved against.     *)
(***************************************************************************)
Resolve(a) ==
    /\ lease[a] = Nowhere
    /\ RouteServable
    /\ lease' = [lease EXCEPT ![a] = route]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, route, assign, ticket,
                   hostSeat, reports, admitted, faults>>

Splice(a) ==
    LET l == lease[a] IN
    /\ l # Nowhere
    /\ lease' = [lease EXCEPT ![a] = Nowhere]
    /\ IF cellUp[l.cell] /\ cellSeat[l.cell] = l.epoch /\ (VerifyChecksEpoch => l = route)
         THEN admitted' = admitted \cup {[cell |-> l.cell, epoch |-> l.epoch, auth |-> route]}
         ELSE UNCHANGED admitted                   \* 409 epoch_stale or unreachable
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, route, assign, ticket,
                   hostSeat, reports, faults>>

(***************************************************************************)
(* Cell heartbeats report the seat the Cell holds. A report may arrive     *)
(* long after the placement moved on.                                      *)
(***************************************************************************)
ReportSeat(c) ==
    LET m == [cell |-> c, epoch |-> cellSeat[c]] IN
    /\ cellUp[c] /\ cellSeat[c] # 0
    /\ m \notin reports /\ Cardinality(reports) < MaxInFlight
    /\ reports' = reports \cup {m}
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, route, assign, ticket,
                   hostSeat, lease, admitted, faults>>

DeliverReport(m) ==
    /\ m \in reports
    /\ reports' = reports \ {m}
    /\ IF m = route
         THEN UNCHANGED <<route, cellSeat, hostSeat>>
         ELSE IF FenceStaleSeatReport
           THEN \* 409 epoch_stale: the Cell closes the outranked seat.
                /\ cellSeat' = [cellSeat EXCEPT ![m.cell] = IF @ = m.epoch THEN 0 ELSE @]
                /\ hostSeat' = IF hostSeat = m THEN Nowhere ELSE hostSeat
                /\ UNCHANGED route
           ELSE \* Rule off: the report is upserted, last writer wins.
                /\ route' = m
                /\ UNCHANGED <<cellSeat, hostSeat>>
    /\ UNCHANGED <<cellUp, healthy, draining, assign, ticket, lease, admitted, faults>>

(***************************************************************************)
(* Environment: crashes, failure detection, drains.                        *)
(***************************************************************************)
Crash(c) ==
    /\ cellUp[c] /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ cellUp' = [cellUp EXCEPT ![c] = FALSE]
    /\ cellSeat' = [cellSeat EXCEPT ![c] = 0]
    /\ hostSeat' = IF hostSeat.cell = c THEN Nowhere ELSE hostSeat
    /\ UNCHANGED <<healthy, draining, route, assign, ticket, lease, reports, admitted>>

Restart(c) ==
    /\ ~cellUp[c]
    /\ cellUp' = [cellUp EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<cellSeat, healthy, draining, route, assign, ticket, hostSeat,
                   lease, reports, admitted, faults>>

\* A Cell declared failed loses its placement; the epoch counter is kept.
MarkDown(c) ==
    /\ healthy' = [healthy EXCEPT ![c] = FALSE]
    /\ route' = IF route.cell = c THEN [route EXCEPT !.cell = NoCell] ELSE route

DetectCrash(c) ==
    /\ ~cellUp[c] /\ healthy[c]
    /\ MarkDown(c)
    /\ UNCHANGED <<cellUp, cellSeat, draining, assign, ticket, hostSeat, lease,
                   reports, admitted, faults>>

\* The Cell is alive but its heartbeats were late: it is fenced while still seated.
Suspect(c) ==
    /\ cellUp[c] /\ healthy[c] /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ MarkDown(c)
    /\ UNCHANGED <<cellUp, cellSeat, draining, assign, ticket, hostSeat, lease,
                   reports, admitted>>

DetectRecovery(c) ==
    /\ cellUp[c] /\ ~healthy[c]
    /\ healthy' = [healthy EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<cellUp, cellSeat, draining, route, assign, ticket, hostSeat,
                   lease, reports, admitted, faults>>

\* An operator never drains the last Cell that still takes Hosts.
Drain(c) ==
    /\ ~draining[c]
    /\ \E other \in Cells \ {c} : ~draining[other]
    /\ draining' = [draining EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, route, assign, ticket, hostSeat,
                   lease, reports, admitted, faults>>

Next ==
    \/ \E d \in Directors : AssignRead(d) \/ AssignCommit(d)
    \/ HostConnect
    \/ \E a \in Dialers : Resolve(a) \/ Splice(a)
    \/ \E c \in Cells : ReportSeat(c) \/ Crash(c) \/ Restart(c) \/ DetectCrash(c)
                            \/ Suspect(c) \/ DetectRecovery(c) \/ Drain(c)
    \/ \E m \in reports : DeliverReport(m)

Fairness ==
    /\ \A d \in Directors : WF_vars(AssignRead(d)) /\ WF_vars(AssignCommit(d))
    /\ WF_vars(HostConnect)
    /\ \A c \in Cells :
          /\ WF_vars(Restart(c)) /\ WF_vars(DetectCrash(c))
          /\ WF_vars(DetectRecovery(c)) /\ WF_vars(ReportSeat(c))
    /\ \A m \in [cell : Cells, epoch : Epochs \ {0}] : WF_vars(DeliverReport(m))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* route_epoch never decreases.
MonotonicEpoch == [][route'.epoch >= route.epoch]_vars

\* Only the authoritative (cell, epoch) admits a splice, so one epoch never
\* admits on two Cells.
NoSplitBrainAdmission ==
    /\ \A s \in admitted : s.cell = s.auth.cell /\ s.epoch = s.auth.epoch
    /\ \A s, t \in admitted : s.epoch = t.epoch => s.cell = t.cell

(***************************************************************************)
(* Liveness: once the placement stops being servable at epoch e (its Cell  *)
(* was declared failed or drained), the Host ends up seated on a healthy,  *)
(* running, non-draining Cell at a strictly higher epoch.                  *)
(***************************************************************************)
EventualFailover ==
    \A e \in Epochs :
        (route.epoch = e /\ ~RouteServable)
            ~> (hostSeat.epoch > e /\ cellUp[hostSeat.cell] /\ Eligible(hostSeat.cell))
=============================================================================
