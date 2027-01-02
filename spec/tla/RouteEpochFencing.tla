------------------------- MODULE RouteEpochFencing -------------------------
(***************************************************************************)
(* Route-epoch fencing for one endpoint (one Host) placed by stateless,    *)
(* active-active Directors over one Store.                                 *)
(*                                                                         *)
(* Code this follows (crates/):                                            *)
(*   relay-store/src/engine.rs    assign_route, assign_tx, keeps_placement,*)
(*                                 join_effects, judge_lease, resolve_route*)
(*   relay-store/src/postgres.rs  lock_endpoints, raise_epochs, purge      *)
(*   relay-core/src/cell/control.rs  control_terms, CellState::seat        *)
(*   relay-core/src/cell/mod.rs   reserve, heartbeat_once (fenced_seats)   *)
(*   relay-core/src/cell/splice.rs   splice_dialer                         *)
(*   relay-sdk/src/host.rs        Agent::recover, Agent::place             *)
(*                                                                         *)
(* The Store holds the endpoint's route (cell, epoch), its epoch           *)
(* high-water mark, and the seats Cells report. /v1/assign answers a       *)
(* placed, servable Host from an unlocked read; otherwise it takes the     *)
(* endpoint's mutex, moves the Host and mints max(high water, epoch) + 1.  *)
(* A Cell seats a Host on a signed ticket bound to that Cell: it does not  *)
(* ask the Director. A ticket for a placement that has moved on is found   *)
(* when the seat is reported, fenced, and closed by the Cell. A splice is  *)
(* admitted only after the Director judged its lease against the route.    *)
(*                                                                         *)
(* Abstractions: one endpoint; a seat is named by its epoch, not by the    *)
(* Cell's generation counter; a seat report is applied whatever its order, *)
(* which covers a delayed page and a stale snapshot; failure detection is  *)
(* an event of the Store, right (DetectCrash) or wrong (Suspect); the      *)
(* Cell's own draining flag is the Store's; the judging of a lease and the *)
(* Cell's registration of the splice are one step.                         *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Directors,               \* stateless Directors answering /v1/assign
    Cells,
    Dialers,
    NoCell,                  \* model value: no Cell
    MaxFaults,               \* crashes plus wrong suspicions the environment injects
    MaxInFlight,             \* seat reports in flight at once
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    AssignTakesEndpointLock, \* a move reads and writes under the endpoint's mutex
    VerifyChecksEpoch,       \* judge_lease requires the current (cell, epoch)
    FenceStaleSeatReport,    \* a reported seat takes the route only above its epoch
    DrainTellsHostToMove     \* a draining Cell tells its Host to ask for a placement

ASSUME
    /\ IsFiniteSet(Directors) /\ IsFiniteSet(Cells) /\ IsFiniteSet(Dialers)
    /\ NoCell \notin Cells
    /\ MaxFaults \in Nat /\ MaxInFlight \in Nat \ {0}
    /\ {AssignTakesEndpointLock, VerifyChecksEpoch, FenceStaleSeatReport,
        DrainTellsHostToMove} \subseteq BOOLEAN

VARIABLES
    cellUp,     \* Cell process is running
    cellSeat,   \* Cell: route_epoch of the seat it holds (SeatEntry); 0 is none
    healthy,    \* Store: cells.ready and a recent last_heartbeat_ms (cell_is_live)
    draining,   \* Store: cells.draining
    highWater,  \* Store: route_epochs.epoch
    route,      \* Store: the routes row; cell is NoCell when there is none
    storeSeat,  \* Store: per Cell, the seats row [epoch, fenced]; epoch 0 is none
    assign,     \* per Director: the /v1/assign in flight and what it read unlocked
    ticket,     \* host_assigned ticket held by the Host
    hostSeat,   \* where the Host's Control connection is seated
    lease,      \* per Dialer: the dialer_lease it holds
    reports,    \* seat feed pages in flight: [cell, epoch], epoch 0 for "left"
    faults      \* faults injected so far

vars == <<cellUp, cellSeat, healthy, draining, highWater, route, storeSeat, assign,
          ticket, hostSeat, lease, reports, faults>>

\* Every epoch is minted after a distinct fault or drain, plus the first one.
Epochs == 0 .. (MaxFaults + Cardinality(Cells))
Placement == [cell : Cells \cup {NoCell}, epoch : Epochs]
Nowhere == [cell |-> NoCell, epoch |-> 0]
NoSeat == [epoch |-> 0, fenced |-> FALSE]
Idle == [busy |-> FALSE, seen |-> Nowhere, stays |-> FALSE]

Max(a, b) == IF a >= b THEN a ELSE b
Eligible(c) == healthy[c] /\ ~draining[c]
\* keeps_placement for a Host that lost its Control connection (reconnect).
Stays(r) == IF r.cell = NoCell THEN FALSE ELSE Eligible(r.cell)
\* Agent::recover asks when the seat is gone, or when the Cell said Drain.
HostWantsTicket ==
    /\ ticket = Nowhere
    /\ IF hostSeat = Nowhere THEN TRUE
       ELSE DrainTellsHostToMove /\ draining[hostSeat.cell]

TypeOK ==
    /\ cellUp \in [Cells -> BOOLEAN]
    /\ cellSeat \in [Cells -> Epochs]
    /\ healthy \in [Cells -> BOOLEAN]
    /\ draining \in [Cells -> BOOLEAN]
    /\ highWater \in Epochs
    /\ route \in Placement
    /\ storeSeat \in [Cells -> [epoch : Epochs, fenced : BOOLEAN]]
    /\ assign \in [Directors -> [busy : BOOLEAN, seen : Placement, stays : BOOLEAN]]
    /\ ticket \in Placement
    /\ hostSeat \in Placement
    /\ lease \in [Dialers -> Placement]
    /\ reports \subseteq [cell : Cells, epoch : Epochs]
    /\ Cardinality(reports) <= MaxInFlight
    /\ faults \in 0 .. MaxFaults

Init ==
    /\ cellUp = [c \in Cells |-> TRUE]
    /\ cellSeat = [c \in Cells |-> 0]
    /\ healthy = [c \in Cells |-> TRUE]
    /\ draining = [c \in Cells |-> FALSE]
    /\ highWater = 0
    /\ route = Nowhere
    /\ storeSeat = [c \in Cells |-> NoSeat]
    /\ assign = [d \in Directors |-> Idle]
    /\ ticket = Nowhere
    /\ hostSeat = Nowhere
    /\ lease = [a \in Dialers |-> Nowhere]
    /\ reports = {}
    /\ faults = 0

(***************************************************************************)
(* /v1/assign (Engine::assign_route). The first read takes no lock.        *)
(***************************************************************************)
AssignRead(d) ==
    /\ HostWantsTicket
    /\ ~assign[d].busy
    /\ assign' = [assign EXCEPT ![d] = [busy |-> TRUE, seen |-> route, stays |-> Stays(route)]]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, highWater, route, storeSeat,
                   ticket, hostSeat, lease, reports, faults>>

\* The answer reaches the Host only if it is still waiting for one.
Grant(t) == ticket' = IF HostWantsTicket THEN t ELSE ticket

\* assign_tx: the new route, the raised high-water mark, and every seat of the
\* endpoint on another Cell fenced.
MoveTo(c, epoch) ==
    /\ route' = [cell |-> c, epoch |-> epoch]
    /\ highWater' = Max(highWater, epoch)
    /\ storeSeat' = [x \in Cells |->
                       IF x # c /\ storeSeat[x].epoch # 0
                         THEN [storeSeat[x] EXCEPT !.fenced = TRUE]
                         ELSE storeSeat[x]]
    /\ Grant(route')

AssignFinish(d) ==
    LET seen == assign[d].seen IN
    /\ assign[d].busy
    /\ assign' = [assign EXCEPT ![d] = Idle]
    /\ IF assign[d].stays
         THEN \* Placed and servable when read: a ticket for what was read, no lock.
              Grant(seen) /\ UNCHANGED <<highWater, route, storeSeat>>
         ELSE IF AssignTakesEndpointLock
           THEN \* lock_endpoints, then everything is read again.
                IF Stays(route)
                  THEN Grant(route) /\ UNCHANGED <<highWater, route, storeSeat>>
                  ELSE \/ \E c \in Cells \ {route.cell} :
                            Eligible(c) /\ MoveTo(c, Max(highWater, route.epoch) + 1)
                       \/ /\ ~\E c \in Cells \ {route.cell} : Eligible(c)
                          /\ UNCHANGED <<highWater, route, storeSeat, ticket>>
           ELSE \* Rule off: the move is computed from the unlocked read.
                \/ \E c \in Cells \ {seen.cell} : Eligible(c) /\ MoveTo(c, seen.epoch + 1)
                \/ /\ ~\E c \in Cells \ {seen.cell} : Eligible(c)
                   /\ UNCHANGED <<highWater, route, storeSeat, ticket>>
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, hostSeat, lease, reports,
                   faults>>

\* control_ws and CellState::seat: the ticket's signature and Cell binding are
\* checked, the route is not. A seat the endpoint already had here is replaced.
HostConnect ==
    /\ ticket # Nowhere
    /\ ticket' = Nowhere
    /\ IF cellUp[ticket.cell] /\ ~draining[ticket.cell]
         THEN /\ hostSeat' = ticket
              /\ cellSeat' = [cellSeat EXCEPT ![ticket.cell] = ticket.epoch]
         ELSE UNCHANGED <<hostSeat, cellSeat>>      \* unreachable or 503 cell_draining
    /\ UNCHANGED <<cellUp, healthy, draining, highWater, route, storeSeat, assign,
                   lease, reports, faults>>

(***************************************************************************)
(* Dialers. /v1/resolve needs the route's Cell live and not draining, and  *)
(* an unfenced seat reported there at the route's epoch.                   *)
(***************************************************************************)
Resolve(a) ==
    /\ lease[a] = Nowhere
    /\ Stays(route)
    /\ storeSeat[route.cell] = [epoch |-> route.epoch, fenced |-> FALSE]
    /\ lease' = [lease EXCEPT ![a] = route]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, highWater, route, storeSeat,
                   assign, ticket, hostSeat, reports, faults>>

\* What admits a splice: reserve compares the lease with the Cell's own seat,
\* judge_lease with the route.
Admissible(l) ==
    /\ l # Nowhere
    /\ cellUp[l.cell] /\ ~draining[l.cell]
    /\ cellSeat[l.cell] = l.epoch
    /\ VerifyChecksEpoch => l = route

\* The Dialer presents its lease: a splice, or 409 epoch_stale, 503, unreachable.
Splice(a) ==
    /\ lease[a] # Nowhere
    /\ lease' = [lease EXCEPT ![a] = Nowhere]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, highWater, route, storeSeat,
                   assign, ticket, hostSeat, reports, faults>>

(***************************************************************************)
(* Seat feed (heartbeat_tx, apply_seat_plan, join_effects).                *)
(***************************************************************************)
ReportSeat(c) ==
    LET m == [cell |-> c, epoch |-> cellSeat[c]] IN
    /\ cellUp[c]
    /\ storeSeat[c].epoch # cellSeat[c]
    /\ m \notin reports /\ Cardinality(reports) < MaxInFlight
    /\ reports' = reports \cup {m}
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, highWater, route, storeSeat,
                   assign, ticket, hostSeat, lease, faults>>

\* Whether a newly reported seat is where the endpoint is, and whether it
\* takes the route: only when its epoch is above the row's, or the row is
\* gone and no higher epoch was ever issued.
Holds(c, e) == route = [cell |-> c, epoch |-> e]
Takes(c, e) ==
    /\ ~Holds(c, e)
    /\ \/ ~FenceStaleSeatReport
       \/ IF route.cell = NoCell THEN highWater <= e ELSE route.epoch < e

DeliverReport(m) ==
    LET c == m.cell
        e == m.epoch
        here == Holds(c, e) \/ Takes(c, e)
    IN
    /\ m \in reports
    /\ reports' = reports \ {m}
    /\ IF e = 0
         THEN /\ storeSeat' = [storeSeat EXCEPT ![c] = NoSeat]
              /\ UNCHANGED <<route, highWater>>
         ELSE IF storeSeat[c].epoch = e
           THEN UNCHANGED <<storeSeat, route, highWater>>           \* a seat already known
           ELSE /\ storeSeat' = [x \in Cells |->
                                   IF x = c THEN [epoch |-> e, fenced |-> ~here]
                                   ELSE IF here /\ storeSeat[x].epoch # 0
                                     THEN [storeSeat[x] EXCEPT !.fenced = TRUE]
                                     ELSE storeSeat[x]]
                /\ IF Takes(c, e)
                     THEN /\ route' = [cell |-> c, epoch |-> e]
                          /\ highWater' = Max(highWater, e)
                     ELSE UNCHANGED <<route, highWater>>
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, assign, ticket, hostSeat,
                   lease, faults>>

\* A heartbeat answer names the fenced seat; the Cell closes it (4409).
CloseFenced(c) ==
    /\ cellUp[c] /\ storeSeat[c].fenced
    /\ cellSeat[c] # 0 /\ cellSeat[c] = storeSeat[c].epoch
    /\ cellSeat' = [cellSeat EXCEPT ![c] = 0]
    /\ hostSeat' = IF hostSeat = [cell |-> c, epoch |-> cellSeat[c]] THEN Nowhere ELSE hostSeat
    /\ UNCHANGED <<cellUp, healthy, draining, highWater, route, storeSeat, assign,
                   ticket, lease, reports, faults>>

(***************************************************************************)
(* Environment: crashes, failure detection, drains, maintenance.           *)
(***************************************************************************)
Crash(c) ==
    /\ cellUp[c] /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ cellUp' = [cellUp EXCEPT ![c] = FALSE]
    /\ cellSeat' = [cellSeat EXCEPT ![c] = 0]
    /\ hostSeat' = IF hostSeat.cell = c THEN Nowhere ELSE hostSeat
    /\ UNCHANGED <<healthy, draining, highWater, route, storeSeat, assign, ticket,
                   lease, reports>>

Restart(c) ==
    /\ ~cellUp[c]
    /\ cellUp' = [cellUp EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<cellSeat, healthy, draining, highWater, route, storeSeat, assign,
                   ticket, hostSeat, lease, reports, faults>>

\* The Cell's heartbeats stopped: it is not live, its route and seats stay.
DetectCrash(c) ==
    /\ ~cellUp[c] /\ healthy[c]
    /\ healthy' = [healthy EXCEPT ![c] = FALSE]
    /\ UNCHANGED <<cellUp, cellSeat, draining, highWater, route, storeSeat, assign,
                   ticket, hostSeat, lease, reports, faults>>

\* The Cell is alive but its heartbeats were late.
Suspect(c) ==
    /\ cellUp[c] /\ healthy[c] /\ faults < MaxFaults
    /\ faults' = faults + 1
    /\ healthy' = [healthy EXCEPT ![c] = FALSE]
    /\ UNCHANGED <<cellUp, cellSeat, draining, highWater, route, storeSeat, assign,
                   ticket, hostSeat, lease, reports>>

DetectRecovery(c) ==
    /\ cellUp[c] /\ ~healthy[c]
    /\ healthy' = [healthy EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<cellUp, cellSeat, draining, highWater, route, storeSeat, assign,
                   ticket, hostSeat, lease, reports, faults>>

\* purge: a Cell away past dead_cell_retention_ms loses its seats and routes.
\* The high-water mark stays, so an epoch is never issued twice.
PurgeDeadCell(c) ==
    /\ ~healthy[c]
    /\ storeSeat[c] # NoSeat \/ route.cell = c
    /\ storeSeat' = [storeSeat EXCEPT ![c] = NoSeat]
    /\ route' = IF route.cell = c THEN Nowhere ELSE route
    /\ UNCHANGED <<cellUp, cellSeat, healthy, draining, highWater, assign, ticket,
                   hostSeat, lease, reports, faults>>

\* An operator never drains the last Cell that still takes Hosts.
Drain(c) ==
    /\ ~draining[c]
    /\ \E other \in Cells \ {c} : ~draining[other]
    /\ draining' = [draining EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<cellUp, cellSeat, healthy, highWater, route, storeSeat, assign,
                   ticket, hostSeat, lease, reports, faults>>

Next ==
    \/ \E d \in Directors : AssignRead(d) \/ AssignFinish(d)
    \/ HostConnect
    \/ \E a \in Dialers : Resolve(a) \/ Splice(a)
    \/ \E c \in Cells : ReportSeat(c) \/ CloseFenced(c) \/ Crash(c) \/ Restart(c)
                            \/ DetectCrash(c) \/ Suspect(c) \/ DetectRecovery(c)
                            \/ PurgeDeadCell(c) \/ Drain(c)
    \/ \E m \in reports : DeliverReport(m)

Fairness ==
    /\ \A d \in Directors : WF_vars(AssignRead(d)) /\ WF_vars(AssignFinish(d))
    /\ WF_vars(HostConnect)
    /\ \A c \in Cells :
          /\ WF_vars(Restart(c)) /\ WF_vars(DetectCrash(c)) /\ WF_vars(DetectRecovery(c))
          /\ WF_vars(ReportSeat(c)) /\ WF_vars(CloseFenced(c))
    /\ \A m \in [cell : Cells, epoch : Epochs] : WF_vars(DeliverReport(m))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* The high-water mark never falls, a route is never replaced by one at a
\* lower epoch, and one on another Cell comes at a strictly higher epoch.
MonotonicEpoch ==
    [][/\ highWater' >= highWater
       /\ (route.cell # NoCell /\ route'.cell # NoCell) =>
              /\ route'.epoch >= route.epoch
              /\ route'.cell # route.cell => route'.epoch > route.epoch]_vars

\* The route never runs ahead of the epochs issued.
RouteWithinHighWater == route.epoch <= highWater

\* An epoch is issued for one Cell: no two tickets, leases, seats, reports
\* or reads anywhere name different Cells at the same epoch.
Named ==
    {route, ticket, hostSeat} \cup {lease[a] : a \in Dialers} \cup reports
        \cup {assign[d].seen : d \in Directors}
        \cup {[cell |-> c, epoch |-> cellSeat[c]] : c \in Cells}
        \cup {[cell |-> c, epoch |-> storeSeat[c].epoch] : c \in Cells}
EpochNamesOneCell ==
    \A p, q \in Named : (p.epoch = q.epoch /\ p.epoch # 0) => p.cell = q.cell

\* Whenever a splice can be admitted, it is by the (cell, epoch) the route
\* names at that moment: the Cell's own checks never suffice for a stale lease.
NoSplitBrainAdmission == \A a \in Dialers : Admissible(lease[a]) => lease[a] = route

(***************************************************************************)
(* Liveness.                                                               *)
(***************************************************************************)
Served == hostSeat # Nowhere /\ hostSeat = route /\ cellUp[route.cell] /\ Eligible(route.cell)

\* Whatever fails, the Host ends up seated where the route says, on a Cell
\* that is running, live and not draining.
HostEventuallyServed == <>[]Served

\* A draining Cell ends up with neither the route nor the Host. With
\* MonotonicEpoch and HostEventuallyServed: the Host is then seated on
\* another Cell at a strictly higher epoch.
EventualFailover ==
    <>[](\A c \in Cells : draining[c] => (route.cell # c /\ hostSeat.cell # c))
=============================================================================
