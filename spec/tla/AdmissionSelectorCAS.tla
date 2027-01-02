----------------------- MODULE AdmissionSelectorCAS -----------------------
(***************************************************************************)
(* The Cell admission selector: for every Cell, which Hosts it may be      *)
(* given ("general", "existing_only" or "migration_only").                 *)
(*                                                                         *)
(* Code this follows (crates/):                                            *)
(*   relay-store/src/admission.rs  decide_intent, decide_apply,            *)
(*                                  require_fingerprint, intent_state      *)
(*   relay-store/src/engine.rs     apply_admission_tx, set_admission_tx,   *)
(*                                  choose_cell, keeps_placement           *)
(*   relay-store/src/portable.rs   write_selector (WHERE generation = $5)  *)
(*   relay-core/src/director/admin.rs  apply_admission                     *)
(*                                                                         *)
(* Until the first operator change (generation 0) a Cell's state can be    *)
(* set directly and the generation does not move, so a change at           *)
(* generation 0 must also name the membership it read. From then on the    *)
(* membership changes only by compare-and-set on the generation, each      *)
(* change recorded under an attempt id, so a caller that lost the answer   *)
(* replays the same attempt.                                               *)
(*                                                                         *)
(* A placement is one transaction. A Host with no route goes to a general  *)
(* Cell. A Host whose Cell is not live or is draining is moved, to a       *)
(* general or a migration_only Cell. A Host whose Cell is live keeps it    *)
(* whatever its admission state.                                           *)
(*                                                                         *)
(* Abstractions: the set of Cells is fixed (no heartbeat of a new Cell, no *)
(* add_migration_cells); the membership is stored once, so there is no     *)
(* membership drift; a proposal changes one Cell of the membership it      *)
(* read; an answer is lost at most once per attempt; "fit" stands for live *)
(* and not draining; operators keep one general Cell.                      *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Directors,
    LegacyCells,                  \* Cells that start as "general"
    NewCells,                     \* Cells that start as "migration_only"
    Hosts,
    NoCell,                       \* model value: no Cell
    MaxAttempts,                  \* selector changes the Directors attempt in total
    MaxDirectSets,                \* direct per-Cell settings before the first change
    MaxFaults,                    \* times a Cell stops being fit
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    CheckGeneration,              \* write_selector only at the generation the change read
    FingerprintAtGenerationZero,  \* a change at generation 0 names the membership it read
    RefuseLegacyReenable,         \* past the first change, an existing_only Cell stays so
    MigrationOnlyNeedsMover,      \* choose_cell gives a migration_only Cell only a moving Host
    StickyIgnoresAdmission        \* keeps_placement does not look at the admission state

Cells == LegacyCells \cup NewCells

ASSUME
    /\ IsFiniteSet(Directors) /\ IsFiniteSet(Cells) /\ IsFiniteSet(Hosts)
    /\ LegacyCells # {} /\ LegacyCells \cap NewCells = {}
    /\ NoCell \notin Cells
    /\ {MaxAttempts, MaxDirectSets, MaxFaults} \subseteq Nat
    /\ {CheckGeneration, FingerprintAtGenerationZero, RefuseLegacyReenable,
        MigrationOnlyNeedsMover, StickyIgnoresAdmission} \subseteq BOOLEAN

VARIABLES
    admission,   \* Store: membership in force (cells.admission, admission_selector)
    generation,  \* Store: admission_selector.generation
    selAttempt,  \* Store: admission_selector.attempt_id
    sticky,      \* Store: the Cell each Host's route names
    fit,         \* Store: the Cell is live and not draining
    cas,         \* per Director: the selector change in flight, with what it read
    used,        \* attempts started so far; the next attempt id
    directSets,  \* direct settings made so far
    faults

vars == <<admission, generation, selAttempt, sticky, fit, cas, used, directSets, faults>>

States == {"general", "existing_only", "migration_only"}
Membership == [Cells -> States]
Generations == 0 .. MaxAttempts
NoAttempt == 0
Attempts == 0 .. MaxAttempts
InitialMembership == [c \in Cells |-> IF c \in NewCells THEN "migration_only" ELSE "general"]
Idle == [phase |-> "idle", expected |-> 0, read |-> InitialMembership,
         proposal |-> InitialMembership, attempt |-> NoAttempt]

TypeOK ==
    /\ admission \in Membership
    /\ generation \in Generations
    /\ selAttempt \in Attempts
    /\ sticky \in [Hosts -> Cells \cup {NoCell}]
    /\ fit \in [Cells -> BOOLEAN]
    /\ cas \in [Directors -> [phase : {"idle", "pending", "unknown"}, expected : Generations,
                              read : Membership, proposal : Membership, attempt : Attempts]]
    /\ used \in 0 .. MaxAttempts
    /\ directSets \in 0 .. MaxDirectSets
    /\ faults \in 0 .. MaxFaults

Init ==
    /\ admission = InitialMembership
    /\ generation = 0
    /\ selAttempt = NoAttempt
    /\ sticky = [h \in Hosts |-> NoCell]
    /\ fit = [c \in Cells |-> TRUE]
    /\ cas = [d \in Directors |-> Idle]
    /\ used = 0
    /\ directSets = 0
    /\ faults = 0

KeepsOneGeneral(m) == \E c \in Cells : m[c] = "general"

(***************************************************************************)
(* Selector changes.                                                       *)
(***************************************************************************)
\* set_admission_tx: allowed only while the generation is 0, and does not move it.
SetAdmission(c, s) ==
    LET m == [admission EXCEPT ![c] = s] IN
    /\ generation = 0 /\ directSets < MaxDirectSets
    /\ s # admission[c] /\ KeepsOneGeneral(m)
    /\ admission' = m
    /\ directSets' = directSets + 1
    /\ UNCHANGED <<generation, selAttempt, sticky, fit, cas, used, faults>>

\* An operator reads the selector and asks for one Cell to change.
Propose(d) ==
    /\ cas[d].phase = "idle" /\ used < MaxAttempts
    /\ \E c \in Cells : \E s \in States \ {admission[c]} :
          LET m == [admission EXCEPT ![c] = s] IN
          /\ KeepsOneGeneral(m)
          /\ cas' = [cas EXCEPT ![d] = [phase |-> "pending", expected |-> generation,
                                        read |-> IF generation = 0 THEN admission
                                                 ELSE InitialMembership,
                                        proposal |-> m, attempt |-> used + 1]]
    /\ used' = used + 1
    /\ UNCHANGED <<admission, generation, selAttempt, sticky, fit, directSets, faults>>

Reopens(m) ==
    generation > 0 /\ \E c \in Cells : admission[c] = "existing_only" /\ m[c] # "existing_only"

\* decide_apply and write_selector. The answer arrives, or is lost once and
\* the caller replays the attempt.
Submit(d) ==
    LET a == cas[d] IN
    /\ a.phase # "idle"
    /\ \/ cas' = [cas EXCEPT ![d] = Idle]
       \/ a.phase = "pending" /\ cas' = [cas EXCEPT ![d].phase = "unknown"]
    /\ IF generation = a.expected + 1 /\ selAttempt = a.attempt
         THEN UNCHANGED <<admission, generation, selAttempt>>            \* already in force
         ELSE IF \/ CheckGeneration /\ generation # a.expected              \* generation_mismatch
                 \/ /\ FingerprintAtGenerationZero /\ a.expected = 0
                    /\ admission # a.read                                   \* membership_mismatch
                 \/ RefuseLegacyReenable /\ Reopens(a.proposal)              \* legacy_reenable
           THEN UNCHANGED <<admission, generation, selAttempt>>
           ELSE /\ admission' = a.proposal
                /\ generation' = a.expected + 1
                /\ selAttempt' = a.attempt
    /\ UNCHANGED <<sticky, fit, used, directSets, faults>>

(***************************************************************************)
(* Hosts (assign_tx).                                                      *)
(***************************************************************************)
\* A Host with no route: choose_cell with migrating_from = None.
Place(h) ==
    /\ sticky[h] = NoCell
    /\ \E t \in Cells :
          /\ fit[t]
          /\ \/ admission[t] = "general"
             \/ ~MigrationOnlyNeedsMover /\ admission[t] = "migration_only"
          /\ sticky' = [sticky EXCEPT ![h] = t]
    /\ UNCHANGED <<admission, generation, selAttempt, fit, cas, used, directSets,
                   faults>>

\* A Host that lost its Control connection asks again. It keeps a Cell that is
\* fit; otherwise it is moved, and may then be given a migration_only Cell.
Reconnect(h) ==
    LET c == sticky[h]
        keeps == fit[c] /\ (StickyIgnoresAdmission \/ admission[c] = "general")
    IN
    /\ c # NoCell /\ ~keeps
    /\ \E t \in Cells \ {c} :
          /\ fit[t] /\ admission[t] \in {"general", "migration_only"}
          /\ sticky' = [sticky EXCEPT ![h] = t]
    /\ UNCHANGED <<admission, generation, selAttempt, fit, cas, used, directSets,
                   faults>>

Leave(h) ==
    /\ sticky[h] # NoCell
    /\ sticky' = [sticky EXCEPT ![h] = NoCell]
    /\ UNCHANGED <<admission, generation, selAttempt, fit, cas, used, directSets,
                   faults>>

\* A Cell dies or is drained, and comes back.
Fail(c) ==
    /\ fit[c] /\ faults < MaxFaults
    /\ fit' = [fit EXCEPT ![c] = FALSE]
    /\ faults' = faults + 1
    /\ UNCHANGED <<admission, generation, selAttempt, sticky, cas, used, directSets>>

Heal(c) ==
    /\ ~fit[c]
    /\ fit' = [fit EXCEPT ![c] = TRUE]
    /\ UNCHANGED <<admission, generation, selAttempt, sticky, cas, used, directSets,
                   faults>>

Next ==
    \/ \E d \in Directors : Propose(d) \/ Submit(d)
    \/ \E c \in Cells, s \in States : SetAdmission(c, s)
    \/ \E h \in Hosts : Place(h) \/ Reconnect(h) \/ Leave(h)
    \/ \E c \in Cells : Fail(c) \/ Heal(c)

Fairness == \A d \in Directors : WF_vars(Submit(d))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* At most one attempt commits generation g -> g + 1: a step that installs an
\* attempt raises the generation by exactly one.
SingleWinnerPerGeneration ==
    [][selAttempt' # selAttempt => generation' = generation + 1]_vars

\* A committed change replaces exactly the membership its author read, also
\* at generation 0, where the membership can change without the generation.
ChangeReplacesWhatItRead ==
    [][generation' # generation =>
          \E d \in Directors :
              /\ cas'[d] # cas[d]
              /\ cas[d].expected = 0 => cas[d].read = admission]_vars

\* Past the first change, a Cell retired to existing_only is never opened again.
NoLegacyCellReEnable ==
    [][\A c \in Cells :
          (generation > 0 /\ admission[c] = "existing_only") => admission'[c] = "existing_only"]_vars

\* A Host that has a Cell is given another one only when its own is not fit:
\* no admission state and no selector change takes a Host off its Cell.
StickyPreservedAcrossUpdates ==
    [][\A h \in Hosts :
          (sticky[h] # NoCell /\ sticky'[h] # NoCell /\ sticky'[h] # sticky[h])
              => ~fit[sticky[h]]]_vars

\* A Host that had no Cell is put on one that is general in that transaction.
NewPlacementOnlyOnGeneral ==
    [][\A h \in Hosts :
          (sticky[h] = NoCell /\ sticky'[h] # NoCell) => admission[sticky'[h]] = "general"]_vars

(***************************************************************************)
(* Liveness: every attempt is answered, and a generation contended by an   *)
(* admissible attempt is left behind.                                      *)
(***************************************************************************)
EveryAttemptDecided == <>[](\A d \in Directors : cas[d].phase = "idle")

\* Past the first change only a commit can refuse an admissible attempt.
ContendedGenerationAdvances ==
    \A g \in Generations \ {0} :
        (/\ generation = g
         /\ \E d \in Directors :
               /\ cas[d].phase = "pending" /\ cas[d].expected = g
               /\ ~Reopens(cas[d].proposal))
            ~> (generation > g)
=============================================================================
