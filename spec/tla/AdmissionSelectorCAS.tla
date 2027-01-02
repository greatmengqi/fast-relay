----------------------- MODULE AdmissionSelectorCAS -----------------------
(***************************************************************************)
(* The Cell admission selector: for every Cell, which Hosts it may be      *)
(* given ("general", "existing_only" or "migration_only"), changed only by *)
(* compare-and-set on a generation, each change recorded under an attempt  *)
(* id.                                                                     *)
(*                                                                         *)
(* Directors race on the compare-and-set; at the same time Hosts are       *)
(* placed, reconnect, are migrated onto migration-only Cells and leave.    *)
(* Placement reads the selector without a lock and commits later, so the   *)
(* Cell it chose may have been retired in between.                         *)
(*                                                                         *)
(* Abstractions: a proposal changes one Cell of the membership it read;    *)
(* an answer is lost at most once per attempt, after which the caller      *)
(* replays the same attempt; operators keep one general Cell.              *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Directors,
    LegacyCells,              \* Cells that start as "general"
    NewCells,                 \* Cells that start as "migration_only"
    Hosts,
    NoCell,                   \* model value: no Cell
    MaxAttempts,              \* selector changes the Directors attempt in total
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    CheckGeneration,          \* a change commits only at the generation it read
    RefuseLegacyReenable,     \* past the first change, an existing_only Cell stays so
    RecheckAdmissionOnPlace,  \* a placement commits only if its Cell is still general
    StickyOnAnyAdmission      \* a sticky Host keeps its Cell whatever the Cell's state

Cells == LegacyCells \cup NewCells

ASSUME
    /\ IsFiniteSet(Directors) /\ IsFiniteSet(Cells) /\ IsFiniteSet(Hosts)
    /\ LegacyCells # {} /\ LegacyCells \cap NewCells = {}
    /\ NoCell \notin Cells
    /\ MaxAttempts \in Nat
    /\ {CheckGeneration, RefuseLegacyReenable, RecheckAdmissionOnPlace,
        StickyOnAnyAdmission} \subseteq BOOLEAN

VARIABLES
    admission,      \* Store: membership in force
    generation,     \* Store: number of committed changes
    selAttempt,     \* Store: attempt that produced this generation
    sticky,         \* Store: the Cell each Host is assigned to
    cas,            \* per Director: the selector change in flight
    used,           \* attempts started so far; the next attempt id
    placing,        \* per new Host: the Cell a Director picked, not yet committed
    home,           \* per Host: the Cell it was last placed on or migrated to
    commits,        \* history: committed changes
    retired,        \* history: Cells that were existing_only past the first change
    newPlacements   \* history: admission state of every Cell a new Host was committed to

vars == <<admission, generation, selAttempt, sticky, cas, used, placing, home,
          commits, retired, newPlacements>>

States == {"general", "existing_only", "migration_only"}
Membership == [Cells -> States]
Generations == 0 .. MaxAttempts
NoAttempt == 0
Attempts == 0 .. MaxAttempts
InitialMembership == [c \in Cells |-> IF c \in NewCells THEN "migration_only" ELSE "general"]
Idle == [phase |-> "idle", expected |-> 0, proposal |-> InitialMembership, attempt |-> NoAttempt]

TypeOK ==
    /\ admission \in Membership
    /\ generation \in Generations
    /\ selAttempt \in Attempts
    /\ sticky \in [Hosts -> Cells \cup {NoCell}]
    /\ cas \in [Directors -> [phase : {"idle", "pending", "unknown"}, expected : Generations,
                              proposal : Membership, attempt : Attempts]]
    /\ used \in 0 .. MaxAttempts
    /\ placing \in [Hosts -> Cells \cup {NoCell}]
    /\ home \in [Hosts -> Cells \cup {NoCell}]
    /\ commits \subseteq [from : Generations, attempt : Attempts]
    /\ retired \subseteq Cells
    /\ newPlacements \subseteq States

Init ==
    /\ admission = InitialMembership
    /\ generation = 0
    /\ selAttempt = NoAttempt
    /\ sticky = [h \in Hosts |-> NoCell]
    /\ cas = [d \in Directors |-> Idle]
    /\ used = 0
    /\ placing = [h \in Hosts |-> NoCell]
    /\ home = [h \in Hosts |-> NoCell]
    /\ commits = {}
    /\ retired = {}
    /\ newPlacements = {}

(***************************************************************************)
(* Selector changes.                                                       *)
(***************************************************************************)
Propose(d) ==
    /\ cas[d].phase = "idle" /\ used < MaxAttempts
    /\ \E c \in Cells : \E s \in States \ {admission[c]} :
          LET m == [admission EXCEPT ![c] = s] IN
          /\ \E g \in Cells : m[g] = "general"
          /\ cas' = [cas EXCEPT ![d] = [phase |-> "pending", expected |-> generation,
                                        proposal |-> m, attempt |-> used + 1]]
    /\ used' = used + 1
    /\ UNCHANGED <<admission, generation, selAttempt, sticky, placing, home, commits,
                   retired, newPlacements>>

Reopens(m) ==
    generation > 0 /\ \E c \in Cells : admission[c] = "existing_only" /\ m[c] # "existing_only"

Submit(d) ==
    LET a == cas[d] IN
    /\ a.phase # "idle"
    /\ \/ cas' = [cas EXCEPT ![d] = Idle]                                  \* answered
       \/ a.phase = "pending" /\ cas' = [cas EXCEPT ![d].phase = "unknown"]  \* answer lost
    /\ IF generation = a.expected + 1 /\ selAttempt = a.attempt
         THEN UNCHANGED <<admission, generation, selAttempt, commits, retired>>  \* already in force
         ELSE IF \/ CheckGeneration /\ generation # a.expected      \* generation_mismatch
                 \/ RefuseLegacyReenable /\ Reopens(a.proposal)      \* legacy_reenable
           THEN UNCHANGED <<admission, generation, selAttempt, commits, retired>>
           ELSE /\ admission' = a.proposal
                /\ generation' = a.expected + 1
                /\ selAttempt' = a.attempt
                /\ commits' = commits \cup {[from |-> a.expected, attempt |-> a.attempt]}
                /\ retired' = retired \cup {c \in Cells : a.proposal[c] = "existing_only"}
    /\ UNCHANGED <<sticky, used, placing, home, newPlacements>>

(***************************************************************************)
(* Hosts.                                                                  *)
(***************************************************************************)
\* A Director reads the selector and picks a general Cell for a new Host.
PlaceRead(h) ==
    /\ sticky[h] = NoCell /\ placing[h] = NoCell
    /\ \E c \in Cells : admission[c] = "general" /\ placing' = [placing EXCEPT ![h] = c]
    /\ UNCHANGED <<admission, generation, selAttempt, sticky, cas, used, home, commits,
                   retired, newPlacements>>

PlaceCommit(h) ==
    LET c == placing[h] IN
    /\ c # NoCell
    /\ placing' = [placing EXCEPT ![h] = NoCell]
    /\ IF RecheckAdmissionOnPlace => admission[c] = "general"
         THEN /\ sticky' = [sticky EXCEPT ![h] = c]
              /\ home' = [home EXCEPT ![h] = c]
              /\ newPlacements' = newPlacements \cup {admission[c]}
         ELSE UNCHANGED <<sticky, home, newPlacements>>  \* retired meanwhile; the Host asks again
    /\ UNCHANGED <<admission, generation, selAttempt, cas, used, commits, retired>>

\* A Host that already has a Cell reconnects. With the rule off it is treated
\* as new whenever its Cell stopped being general.
Reconnect(h) ==
    /\ sticky[h] # NoCell
    /\ IF StickyOnAnyAdmission \/ admission[sticky[h]] = "general"
         THEN UNCHANGED sticky
         ELSE \E n \in Cells : admission[n] = "general" /\ sticky' = [sticky EXCEPT ![h] = n]
    /\ UNCHANGED <<admission, generation, selAttempt, cas, used, placing, home, commits,
                   retired, newPlacements>>

\* An operator moves a Host onto a migration-only Cell.
Migrate(h, c) ==
    /\ sticky[h] # NoCell /\ sticky[h] # c
    /\ admission[c] = "migration_only"
    /\ sticky' = [sticky EXCEPT ![h] = c]
    /\ home' = [home EXCEPT ![h] = c]
    /\ UNCHANGED <<admission, generation, selAttempt, cas, used, placing, commits,
                   retired, newPlacements>>

Leave(h) ==
    /\ sticky[h] # NoCell
    /\ sticky' = [sticky EXCEPT ![h] = NoCell]
    /\ home' = [home EXCEPT ![h] = NoCell]
    /\ UNCHANGED <<admission, generation, selAttempt, cas, used, placing, commits,
                   retired, newPlacements>>

Next ==
    \/ \E d \in Directors : Propose(d) \/ Submit(d)
    \/ \E h \in Hosts : PlaceRead(h) \/ PlaceCommit(h) \/ Reconnect(h) \/ Leave(h)
    \/ \E h \in Hosts, c \in Cells : Migrate(h, c)

Fairness == \A d \in Directors : WF_vars(Submit(d))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* At most one attempt commits generation g -> g + 1.
SingleWinnerPerGeneration ==
    \A x, y \in commits : x.from = y.from => x.attempt = y.attempt

\* A Host's assignment changes only when it is placed, migrated or leaves,
\* never because the selector moved to another generation.
StickyPreservedAcrossUpdates ==
    \A h \in Hosts : home[h] # NoCell => sticky[h] = home[h]

\* A brand-new Host is only ever committed to a Cell that is general then.
NewPlacementOnlyOnGeneral == newPlacements \subseteq {"general"}

\* A Cell retired past the first change is never opened again.
NoLegacyCellReEnable == \A c \in retired : admission[c] = "existing_only"

(***************************************************************************)
(* Liveness: every attempt is answered, and a generation contended by an   *)
(* admissible attempt is left behind.                                      *)
(***************************************************************************)
EveryAttemptDecided ==
    \A d \in Directors : (cas[d].phase # "idle") ~> (cas[d].phase = "idle")

ContendedGenerationAdvances ==
    \A g \in Generations :
        (/\ generation = g
         /\ \E d \in Directors :
               cas[d].phase = "pending" /\ cas[d].expected = g /\ ~Reopens(cas[d].proposal))
            ~> (generation > g)
=============================================================================
