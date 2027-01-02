-------------------------- MODULE JwksKeyRotation --------------------------
(***************************************************************************)
(* Key rotation at the Directors and the Cell-side key follower            *)
(* (JwksVerifier) that verifies tokens against /v1/jwks.json.              *)
(*                                                                         *)
(* The Directors sign with one key and rotate in two steps: publish the    *)
(* new signing key next to the previous one, then stop publishing the      *)
(* previous one. The endpoint may answer 503 for a while.                  *)
(*                                                                         *)
(* A Cell is Unloaded until its first successful fetch and Loaded after.   *)
(* Unloaded retries soon. Loaded backs off for a long cooldown after a     *)
(* failed fetch and keeps using its cached keys, but only while they are   *)
(* younger than MaxStale.                                                  *)
(*                                                                         *)
(* Time is discrete. The verifier only ever reads differences from now, so *)
(* the model stores fetched_at and failed_at as ages and the retry time as *)
(* a countdown; Tick advances all of them.                                 *)
(*                                                                         *)
(* A token is its kid. Accepts(c, k) is the verdict a Cell gives a token   *)
(* with kid k, and the invariants hold for every kid in every state.       *)
(* Ground truth is kept apart from the verifier's own bookkeeping: what    *)
(* was really served to this incarnation, and how long ago.                *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Cells,
    NumKeys,                    \* signing keys k1 .. kN, used in this order
    ShortRetry,                 \* retry delay while Unloaded
    RefreshInterval,            \* background refresh period
    Cooldown,                   \* pause after a failed fetch once Loaded
    MaxStale,                   \* longest a fetched set is trusted without a newer one
    MaxOutages, MaxColdStarts,  \* environment budgets
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    ColdStartDropsKeys,         \* a restarted Cell trusts nothing it held before
    UnloadedUsesShortRetry,     \* a failed fetch while Unloaded never starts the cooldown
    FailedFetchKeepsFetchedAt,  \* a failed fetch does not renew the age of the cached set
    FetchReplacesKeys,          \* a fetched set replaces the cached one
    PeriodicRefresh             \* the Cell refreshes without waiting for a token

ASSUME
    /\ IsFiniteSet(Cells) /\ NumKeys \in Nat \ {0}
    /\ {ShortRetry, RefreshInterval, Cooldown, MaxStale, MaxOutages, MaxColdStarts} \subseteq Nat
    /\ 0 < ShortRetry /\ ShortRetry < Cooldown /\ Cooldown <= MaxStale
    /\ 0 < RefreshInterval /\ RefreshInterval <= MaxStale
    /\ {ColdStartDropsKeys, UnloadedUsesShortRetry, FailedFetchKeepsFetchedAt,
        FetchReplacesKeys, PeriodicRefresh} \subseteq BOOLEAN

VARIABLES
    \* Directors
    endpoint,     \* "Up" or "Outage503"
    active,       \* kid of the signing key
    overlap,      \* the previous key is still published
    \* JwksVerifier, per Cell
    loaded,       \* Loaded, as opposed to Unloaded
    keys,         \* cached key set
    fetchedAgo,   \* now - fetched_at, as the verifier records it
    failed,       \* failed_at is set
    backoff,      \* ticks until the next fetch is allowed
    \* Ground truth, per Cell
    served,       \* set returned by the last successful fetch of this incarnation
    trueAge,      \* ticks since that fetch
    \* Environment
    outages, coldStarts

vars == <<endpoint, active, overlap, loaded, keys, fetchedAgo, failed, backoff,
          served, trueAge, outages, coldStarts>>

Kids == 1 .. NumKeys
UnknownKid == 0                 \* a kid no Director ever published
Tokens == Kids \cup {UnknownKid}
Old == MaxStale + 1             \* ages saturate here: "older than MaxStale"
Never == {}                     \* nothing was served to this incarnation

\* The key set /v1/jwks.json serves: the signing key and, during the overlap,
\* the previous one. Every lower kid is rotated out.
Jwks == {active} \cup (IF overlap THEN {active - 1} ELSE {})

\* The verdict for a token with kid k.
Accepts(c, k) == loaded[c] /\ k \in keys[c] /\ fetchedAgo[c] <= MaxStale

TypeOK ==
    /\ endpoint \in {"Up", "Outage503"}
    /\ active \in Kids /\ overlap \in BOOLEAN
    /\ loaded \in [Cells -> BOOLEAN]
    /\ keys \in [Cells -> SUBSET Kids]
    /\ fetchedAgo \in [Cells -> 0 .. Old]
    /\ failed \in [Cells -> BOOLEAN]
    /\ backoff \in [Cells -> 0 .. Cooldown]
    /\ served \in [Cells -> SUBSET Kids]
    /\ trueAge \in [Cells -> 0 .. Old]
    /\ outages \in 0 .. MaxOutages /\ coldStarts \in 0 .. MaxColdStarts

\* A Cell may boot before any Director answers.
Init ==
    /\ endpoint \in {"Up", "Outage503"}
    /\ active = 1 /\ overlap = FALSE
    /\ loaded = [c \in Cells |-> FALSE]
    /\ keys = [c \in Cells |-> {}]
    /\ fetchedAgo = [c \in Cells |-> Old]
    /\ failed = [c \in Cells |-> FALSE]
    /\ backoff = [c \in Cells |-> 0]
    /\ served = [c \in Cells |-> Never]
    /\ trueAge = [c \in Cells |-> Old]
    /\ outages = 0 /\ coldStarts = 0

(***************************************************************************)
(* Directors.                                                              *)
(***************************************************************************)
Rotate ==
    /\ active < NumKeys /\ ~overlap
    /\ active' = active + 1 /\ overlap' = TRUE
    /\ UNCHANGED <<endpoint, loaded, keys, fetchedAgo, failed, backoff, served,
                   trueAge, outages, coldStarts>>

RetirePrevious ==
    /\ overlap
    /\ overlap' = FALSE
    /\ UNCHANGED <<endpoint, active, loaded, keys, fetchedAgo, failed, backoff,
                   served, trueAge, outages, coldStarts>>

Outage ==
    /\ endpoint = "Up" /\ outages < MaxOutages
    /\ endpoint' = "Outage503" /\ outages' = outages + 1
    /\ UNCHANGED <<active, overlap, loaded, keys, fetchedAgo, failed, backoff,
                   served, trueAge, coldStarts>>

Recover ==
    /\ endpoint = "Outage503"
    /\ endpoint' = "Up"
    /\ UNCHANGED <<active, overlap, loaded, keys, fetchedAgo, failed, backoff,
                   served, trueAge, outages, coldStarts>>

(***************************************************************************)
(* JwksVerifier.                                                           *)
(***************************************************************************)
\* One fetch. A 503 never replaces the cached set.
Fetch(c) ==
    IF endpoint = "Up"
      THEN /\ loaded' = [loaded EXCEPT ![c] = TRUE]
           /\ keys' = [keys EXCEPT ![c] = IF FetchReplacesKeys THEN Jwks ELSE @ \cup Jwks]
           /\ fetchedAgo' = [fetchedAgo EXCEPT ![c] = 0]
           /\ failed' = [failed EXCEPT ![c] = FALSE]
           /\ backoff' = [backoff EXCEPT ![c] = 0]
           /\ served' = [served EXCEPT ![c] = Jwks]
           /\ trueAge' = [trueAge EXCEPT ![c] = 0]
      ELSE /\ failed' = [failed EXCEPT ![c] = loaded[c]]
           /\ backoff' = [backoff EXCEPT ![c] =
                            IF loaded[c] \/ ~UnloadedUsesShortRetry THEN Cooldown ELSE ShortRetry]
           /\ fetchedAgo' = IF FailedFetchKeepsFetchedAt \/ ~loaded[c]
                              THEN fetchedAgo
                              ELSE [fetchedAgo EXCEPT ![c] = 0]
           /\ UNCHANGED <<loaded, keys, served, trueAge>>

\* Background refresher: at once while Unloaded or after a failure, as soon
\* as the backoff allows; otherwise every RefreshInterval.
Refresh(c) ==
    /\ PeriodicRefresh
    /\ backoff[c] = 0
    /\ ~loaded[c] \/ failed[c] \/ fetchedAgo[c] >= RefreshInterval
    /\ Fetch(c)
    /\ UNCHANGED <<endpoint, active, overlap, outages, coldStarts>>

\* A token arrives whose kid the cache cannot vouch for: the Cell fetches
\* once if it may, and the token is then judged by Accepts in the new state.
VerifyToken(c, k) ==
    /\ ~Accepts(c, k)
    /\ backoff[c] = 0
    /\ loaded[c] => fetchedAgo[c] > 0
    /\ Fetch(c)
    /\ UNCHANGED <<endpoint, active, overlap, outages, coldStarts>>

\* The Cell process restarts and is Unloaded again.
ColdStart(c) ==
    /\ coldStarts < MaxColdStarts
    /\ coldStarts' = coldStarts + 1
    /\ served' = [served EXCEPT ![c] = Never]
    /\ trueAge' = [trueAge EXCEPT ![c] = Old]
    /\ IF ColdStartDropsKeys
         THEN /\ loaded' = [loaded EXCEPT ![c] = FALSE]
              /\ keys' = [keys EXCEPT ![c] = {}]
              /\ fetchedAgo' = [fetchedAgo EXCEPT ![c] = Old]
              /\ failed' = [failed EXCEPT ![c] = FALSE]
              /\ backoff' = [backoff EXCEPT ![c] = 0]
         ELSE UNCHANGED <<loaded, keys, fetchedAgo, failed, backoff>>
    /\ UNCHANGED <<endpoint, active, overlap, outages>>

Tick ==
    /\ fetchedAgo' = [c \in Cells |-> IF fetchedAgo[c] < Old THEN fetchedAgo[c] + 1 ELSE Old]
    /\ trueAge' = [c \in Cells |-> IF trueAge[c] < Old THEN trueAge[c] + 1 ELSE Old]
    /\ backoff' = [c \in Cells |-> IF backoff[c] > 0 THEN backoff[c] - 1 ELSE 0]
    /\ UNCHANGED <<endpoint, active, overlap, loaded, keys, failed, served, outages,
                   coldStarts>>

Next ==
    \/ Rotate \/ RetirePrevious \/ Outage \/ Recover \/ Tick
    \/ \E c \in Cells : Refresh(c) \/ ColdStart(c)
    \/ \E c \in Cells, k \in Tokens : VerifyToken(c, k)

\* No fairness on VerifyToken: a Cell may see no token for as long as it likes.
Fairness ==
    /\ WF_vars(Tick) /\ WF_vars(Recover)
    /\ \A c \in Cells : WF_vars(Refresh(c))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety, for every Cell and every kid a token can carry.                 *)
(***************************************************************************)
\* Nothing is accepted before this incarnation's first successful fetch.
ColdBootFailsClosed ==
    \A c \in Cells, k \in Tokens : Accepts(c, k) => served[c] # Never

\* Until that first fetch, the next attempt is never further away than the
\* short retry, however the Director behaves.
UnloadedNeverEntersLongCooldown ==
    \A c \in Cells : served[c] = Never => backoff[c] <= ShortRetry

\* Nothing is accepted on keys that were really fetched more than MaxStale ago.
BoundedStaleWindow ==
    \A c \in Cells, k \in Tokens : Accepts(c, k) => trueAge[c] <= MaxStale

\* Only a kid that was in the set most recently served to the Cell is
\* accepted: never an unknown kid, never one the fresh set dropped.
UnknownKidFailsClosed ==
    \A c \in Cells, k \in Tokens : Accepts(c, k) => k \in served[c]

(***************************************************************************)
(* Liveness: once the endpoint stays up, every Cell, cold-booted or        *)
(* already loaded, ends up holding exactly the published set: it has the   *)
(* rotated-in key and has dropped the rotated-out ones.                    *)
(***************************************************************************)
EventualKeyPickup ==
    <>[](endpoint = "Up") => <>[](\A c \in Cells : loaded[c] /\ keys[c] = Jwks)
=============================================================================
