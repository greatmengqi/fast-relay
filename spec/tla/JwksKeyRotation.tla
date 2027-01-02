-------------------------- MODULE JwksKeyRotation --------------------------
(***************************************************************************)
(* Key rotation at the Directors and the Cell-side key follower that       *)
(* verifies tokens against /v1/jwks.json.                                  *)
(*                                                                         *)
(* Code this follows (crates/relay-core/src/):                             *)
(*   auth.rs    JwksState::{Unloaded, Loaded}, JwksVerifier::verify,       *)
(*              JwksVerifier::fetch, JwksVerifier::run_refresher,          *)
(*              JwksVerifier::is_ready, TokenAuthority::jwks               *)
(*   config.rs  ServerConfig::bounds (the jwks_* settings)                 *)
(*                                                                         *)
(* The Directors sign with one key and rotate in two steps: publish the    *)
(* new signing key next to the previous one, then stop publishing the      *)
(* previous one. The endpoint may answer 503 for a while.                  *)
(*                                                                         *)
(* A Cell is Unloaded until its first successful fetch and Loaded after.   *)
(* Unloaded retries after a short pause that doubles up to a ceiling       *)
(* (jwks_initial_backoff_min_ms, _max_ms). Loaded pauses for               *)
(* jwks_retry_cooldown_ms after a failed fetch and keeps using its cached  *)
(* keys, but only while they are younger than jwks_max_stale_ms. The       *)
(* background refresher fetches jwks_refresh_interval_ms after a success,  *)
(* and a token whose kid the cache cannot vouch for fetches once.          *)
(*                                                                         *)
(* Time is discrete. The verifier only ever reads differences from now, so *)
(* the model stores fetched_at as an age and retry_at and failed_at as a   *)
(* countdown; Tick advances them. Time does not pass a refresh that is     *)
(* due: the refresher is a task of its own and runs when its sleep ends.   *)
(*                                                                         *)
(* A token is its kid. Accepts(c, k) is the verdict a Cell gives a token   *)
(* with kid k, and the invariants hold for every kid in every state.       *)
(* Ground truth is kept apart from the verifier's own bookkeeping: what    *)
(* was really served to this incarnation, and how long ago.                *)
(*                                                                         *)
(* Abstractions: a fetch takes no time, so the deadline of one request     *)
(* (jwks_request_timeout_ms), which ServerConfig::validate adds to the     *)
(* refresh interval, does not appear; jwks_min_refetch_interval_ms is one  *)
(* tick; concurrent verifications sharing one fetch are one fetch.         *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Cells,
    NumKeys,                    \* signing keys k1 .. kN, used in this order
    InitialBackoffMin,          \* first retry pause while Unloaded
    InitialBackoffMax,          \* ceiling of that pause
    RefreshInterval,            \* background refresh period
    Cooldown,                   \* pause after a failed fetch once Loaded
    MaxStale,                   \* longest a fetched set is trusted without a newer one
    MaxOutages, MaxColdStarts,  \* environment budgets
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    ColdStartDropsKeys,         \* JwksVerifier::new starts Unloaded: nothing is carried over
    UnloadedUsesShortRetry,     \* a failed fetch while Unloaded never starts the cooldown
    FailedFetchKeepsFetchedAt,  \* a failed fetch leaves fetched_at alone
    FetchReplacesKeys,          \* a fetched set replaces the cached one
    PeriodicRefresh             \* run_refresher fetches without waiting for a token

\* RefreshInterval <= MaxStale is what ServerConfig::validate enforces. It is
\* not assumed here: the configuration that breaks it is one of the mutants.
ASSUME
    /\ IsFiniteSet(Cells) /\ NumKeys \in Nat \ {0}
    /\ {InitialBackoffMin, InitialBackoffMax, RefreshInterval, Cooldown, MaxStale,
        MaxOutages, MaxColdStarts} \subseteq Nat
    /\ 0 < InitialBackoffMin /\ InitialBackoffMin <= InitialBackoffMax
    /\ 0 < Cooldown /\ 0 < RefreshInterval /\ 0 < MaxStale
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
    backoff,      \* ticks until retry_at, or until failed_at + cooldown
    nextBackoff,  \* Unloaded: the pause the next failure will start
    \* Ground truth, per Cell
    served,       \* set returned by the last successful fetch of this incarnation
    trueAge,      \* ticks since that fetch
    \* Environment
    outages, coldStarts

vars == <<endpoint, active, overlap, loaded, keys, fetchedAgo, failed, backoff,
          nextBackoff, served, trueAge, outages, coldStarts>>

Kids == 1 .. NumKeys
UnknownKid == 0                 \* a kid no Director ever published
Tokens == Kids \cup {UnknownKid}
Old == MaxStale + 1             \* ages saturate here: "older than MaxStale"
Never == {}                     \* nothing was served to this incarnation
Pauses == 0 .. (IF Cooldown > InitialBackoffMax THEN Cooldown ELSE InitialBackoffMax)
Min(a, b) == IF a <= b THEN a ELSE b

\* The key set /v1/jwks.json serves: the signing key and, during the overlap,
\* the previous one. Every lower kid is rotated out.
Jwks == {active} \cup (IF overlap THEN {active - 1} ELSE {})

\* The verdict for a token with kid k (JwksVerifier::verify, "known && !stale").
Accepts(c, k) == loaded[c] /\ k \in keys[c] /\ fetchedAgo[c] <= MaxStale

\* When run_refresher's sleep ends.
RefreshDue(c) ==
    /\ backoff[c] = 0
    /\ ~loaded[c] \/ failed[c] \/ fetchedAgo[c] >= RefreshInterval

TypeOK ==
    /\ endpoint \in {"Up", "Outage503"}
    /\ active \in Kids /\ overlap \in BOOLEAN
    /\ loaded \in [Cells -> BOOLEAN]
    /\ keys \in [Cells -> SUBSET Kids]
    /\ fetchedAgo \in [Cells -> 0 .. Old]
    /\ failed \in [Cells -> BOOLEAN]
    /\ backoff \in [Cells -> Pauses]
    /\ nextBackoff \in [Cells -> InitialBackoffMin .. InitialBackoffMax]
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
    /\ nextBackoff = [c \in Cells |-> InitialBackoffMin]
    /\ served = [c \in Cells |-> Never]
    /\ trueAge = [c \in Cells |-> Old]
    /\ outages = 0 /\ coldStarts = 0

(***************************************************************************)
(* Directors.                                                              *)
(***************************************************************************)
Rotate ==
    /\ active < NumKeys /\ ~overlap
    /\ active' = active + 1 /\ overlap' = TRUE
    /\ UNCHANGED <<endpoint, loaded, keys, fetchedAgo, failed, backoff, nextBackoff,
                   served, trueAge, outages, coldStarts>>

RetirePrevious ==
    /\ overlap
    /\ overlap' = FALSE
    /\ UNCHANGED <<endpoint, active, loaded, keys, fetchedAgo, failed, backoff,
                   nextBackoff, served, trueAge, outages, coldStarts>>

Outage ==
    /\ endpoint = "Up" /\ outages < MaxOutages
    /\ endpoint' = "Outage503" /\ outages' = outages + 1
    /\ UNCHANGED <<active, overlap, loaded, keys, fetchedAgo, failed, backoff,
                   nextBackoff, served, trueAge, coldStarts>>

Recover ==
    /\ endpoint = "Outage503"
    /\ endpoint' = "Up"
    /\ UNCHANGED <<active, overlap, loaded, keys, fetchedAgo, failed, backoff,
                   nextBackoff, served, trueAge, outages, coldStarts>>

(***************************************************************************)
(* JwksVerifier.                                                           *)
(***************************************************************************)
\* JwksVerifier::fetch. A 503 never replaces the cached set.
Fetch(c) ==
    IF endpoint = "Up"
      THEN /\ loaded' = [loaded EXCEPT ![c] = TRUE]
           /\ keys' = [keys EXCEPT ![c] = IF FetchReplacesKeys THEN Jwks ELSE @ \cup Jwks]
           /\ fetchedAgo' = [fetchedAgo EXCEPT ![c] = 0]
           /\ failed' = [failed EXCEPT ![c] = FALSE]
           /\ backoff' = [backoff EXCEPT ![c] = 0]
           /\ nextBackoff' = [nextBackoff EXCEPT ![c] = InitialBackoffMin]
           /\ served' = [served EXCEPT ![c] = Jwks]
           /\ trueAge' = [trueAge EXCEPT ![c] = 0]
      ELSE /\ failed' = [failed EXCEPT ![c] = loaded[c]]
           /\ IF loaded[c] \/ ~UnloadedUsesShortRetry
                THEN /\ backoff' = [backoff EXCEPT ![c] = Cooldown]
                     /\ UNCHANGED nextBackoff
                ELSE \* Unloaded: this pause, and the next one twice as long up to the ceiling.
                     /\ backoff' = [backoff EXCEPT ![c] = nextBackoff[c]]
                     /\ nextBackoff' = [nextBackoff EXCEPT ![c] = Min(2 * @, InitialBackoffMax)]
           /\ fetchedAgo' = IF FailedFetchKeepsFetchedAt \/ ~loaded[c]
                              THEN fetchedAgo
                              ELSE [fetchedAgo EXCEPT ![c] = 0]
           /\ UNCHANGED <<loaded, keys, served, trueAge>>

Refresh(c) ==
    /\ PeriodicRefresh
    /\ RefreshDue(c)
    /\ Fetch(c)
    /\ UNCHANGED <<endpoint, active, overlap, outages, coldStarts>>

\* A token arrives whose kid the cache cannot vouch for: the Cell fetches
\* once if it may, and the token is then judged by Accepts in the new state.
VerifyToken(c, k) ==
    /\ ~Accepts(c, k)
    /\ backoff[c] = 0                   \* not cooling, or the retry is due
    /\ loaded[c] => fetchedAgo[c] > 0  \* not fetched this very tick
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
              /\ nextBackoff' = [nextBackoff EXCEPT ![c] = InitialBackoffMin]
         ELSE UNCHANGED <<loaded, keys, fetchedAgo, failed, backoff, nextBackoff>>
    /\ UNCHANGED <<endpoint, active, overlap, outages>>

Tick ==
    /\ PeriodicRefresh => \A c \in Cells : ~RefreshDue(c)
    /\ fetchedAgo' = [c \in Cells |-> IF fetchedAgo[c] < Old THEN fetchedAgo[c] + 1 ELSE Old]
    /\ trueAge' = [c \in Cells |-> IF trueAge[c] < Old THEN trueAge[c] + 1 ELSE Old]
    /\ backoff' = [c \in Cells |-> IF backoff[c] > 0 THEN backoff[c] - 1 ELSE 0]
    /\ UNCHANGED <<endpoint, active, overlap, loaded, keys, failed, nextBackoff, served,
                   outages, coldStarts>>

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
\* ceiling of the short pause, however the Director behaves.
UnloadedNeverEntersLongCooldown ==
    \A c \in Cells : served[c] = Never => backoff[c] <= InitialBackoffMax

\* Nothing is accepted on keys that were really fetched more than MaxStale ago.
BoundedStaleWindow ==
    \A c \in Cells, k \in Tokens : Accepts(c, k) => trueAge[c] <= MaxStale

\* Only a kid that was in the set most recently served to the Cell is
\* accepted: never an unknown kid, never one the fresh set dropped.
UnknownKidFailsClosed ==
    \A c \in Cells, k \in Tokens : Accepts(c, k) => k \in served[c]

\* A Cell whose last fetch was answered never holds a stale set, so a Cell
\* with a healthy Director stays ready (JwksVerifier::is_ready).
FreshWhileAnswered ==
    \A c \in Cells : (loaded[c] /\ ~failed[c]) => trueAge[c] <= MaxStale

(***************************************************************************)
(* Liveness: once the endpoint stays up, every Cell, cold-booted or        *)
(* already loaded, ends up holding exactly the published set: it has the   *)
(* rotated-in key and has dropped the rotated-out ones.                    *)
(***************************************************************************)
EventualKeyPickup ==
    <>[](endpoint = "Up") => <>[](\A c \in Cells : loaded[c] /\ keys[c] = Jwks)
=============================================================================
