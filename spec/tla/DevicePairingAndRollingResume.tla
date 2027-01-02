------------------- MODULE DevicePairingAndRollingResume -------------------
(***************************************************************************)
(* Device pairing by one-time invite, and the rolling resume key that a    *)
(* paired device trades for short-lived JWTs. Stateless, active-active     *)
(* Directors answer from one authoritative Store and keep nothing.         *)
(*                                                                         *)
(* No code follows this model yet. It is written first and fixes the rules *)
(* the implementation of this front door has to keep; the README names the *)
(* rows and the statements those rules stand for.                          *)
(*                                                                         *)
(* An invite is redeemed once and inserts one device row at key version 1. *)
(* Redeeming a Host invite pins the endpoint's Host pubkey; a Client       *)
(* invite carries that pubkey from the moment it is issued.                *)
(*                                                                         *)
(* The Store holds only the hashes of two keys per device, current and     *)
(* grace, so a Director can hand out the plaintext of a key only in the    *)
(* transaction that mints it. A refresh on the current key rotates once    *)
(* per RotationInterval and the presented key becomes grace. A refresh on  *)
(* the grace key comes from a holder that never got the rotated key: the   *)
(* Director cannot send that key again, so it mints the next one and       *)
(* leaves the grace slot alone. The holder mirrors this: it keeps the key  *)
(* it presented next to the one it received.                               *)
(*                                                                         *)
(* A key is its version. Time is discrete and the Store only reads         *)
(* differences from now, so deadlines are countdowns and last_rotated_at   *)
(* is an age; Tick advances all of them. current_exp is last_rotated_at    *)
(* plus ResumeTTL and needs no variable.                                   *)
(*                                                                         *)
(* Abstractions: one endpoint; a device is named after the invite that     *)
(* pairs it; a request is read by a Director in one step and committed in  *)
(* another; only the holders in Rolling are followed, and invites are      *)
(* issued before the first of them has a key; a refusal changes nothing in *)
(* the Store, so the holder learns it in the step that decides it; a       *)
(* duplicated request is answered in one step and nobody waits for its     *)
(* reply; a JWT counts as valid from the delivery of its reply.            *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS
    Directors,
    HostInvites,                 \* one-time codes that pair a Host
    ClientInvites,               \* one-time codes that pair a Client
    Pubkeys,                     \* Host identity keys a redeemer may present
    NoKey,                       \* model value: no pubkey
    Rolling,                     \* devices whose holders are followed
    InviteTTL,                   \* ticks an invite can be redeemed for
    RotationInterval,            \* ticks between two scheduled rotations
    GraceWindow,                 \* ticks the key before the current one stays accepted
    ResumeTTL,                   \* ticks a current key lives without a rotation
    JwtTTL,                      \* ticks a JWT is valid for
    MaxScheduledVer,             \* last key version a scheduled rotation mints
    MaxLost, MaxDup,             \* lost replies and duplicated requests the environment injects
    \* Protocol rules: TRUE is the protocol, a *_Buggy_* configuration clears one.
    RedeemIsCAS,                 \* redeem commits only if the invite is still unused then
    PinHostPubkeyOnce,           \* a pinned Host pubkey is never replaced by a redeem
    RefreshChecksRevoked,        \* refresh commits only if the row is unrevoked then
    RefuseRetiredKey,            \* only the current and the grace key are accepted
    RetiredKeyKeepsDevice,       \* a refused key costs the device nothing
    GraceAdvancesOnlyOnCurrent,  \* only a refresh on the current key moves the grace slot
    RecoveryIgnoresRateLimit,    \* a refresh on the grace key rotates at once
    ClientKeepsNewestReply,      \* a holder never replaces its key by an older one
    ClientKeepsPresentedKey,     \* a holder keeps the key it presented next to the one it got
    MintRequiresResume           \* a JWT is minted only by a refresh the Store accepted

Invites == HostInvites \cup ClientInvites

ASSUME
    /\ IsFiniteSet(Directors) /\ IsFiniteSet(Invites) /\ IsFiniteSet(Pubkeys)
    /\ HostInvites \cap ClientInvites = {} /\ NoKey \notin Pubkeys
    /\ Rolling \subseteq Invites
    /\ {InviteTTL, RotationInterval, GraceWindow, ResumeTTL, JwtTTL} \subseteq Nat \ {0}
    /\ RotationInterval < ResumeTTL /\ GraceWindow <= ResumeTTL
    /\ MaxScheduledVer \in Nat \ {0} /\ {MaxLost, MaxDup} \subseteq Nat
    /\ {RedeemIsCAS, PinHostPubkeyOnce, RefreshChecksRevoked, RefuseRetiredKey,
        RetiredKeyKeepsDevice, GraceAdvancesOnlyOnCurrent, RecoveryIgnoresRateLimit,
        ClientKeepsNewestReply, ClientKeepsPresentedKey, MintRequiresResume}
          \subseteq BOOLEAN

VARIABLES
    hostPk,        \* Store: the endpoint's pinned Host pubkey
    invite,        \* Store, per invite: status, time left, pubkey it carries
    device,        \* Store, per device: the paired_devices row
    redeem,        \* per Director and invite: the redeem it read and has not committed
    serving,       \* per device: the holder's refresh, read by a Director and not committed
    client,        \* per device: what its legitimate holder keeps
    replies,       \* replies in flight; delivered in any order, or lost
    lost, duped,   \* faults injected so far
    rows,          \* history: device rows inserted per invite
    adminRevoked   \* history: devices an Admin revoked

vars == <<hostPk, invite, device, redeem, serving, client, replies, lost, duped, rows,
          adminRevoked>>

\* Past MaxScheduledVer a version is only minted to recover from a lost reply
\* or from a duplicated request, and a duplicate costs at most two recoveries.
MaxVer == MaxScheduledVer + MaxLost + 2 * MaxDup
Vers == 1 .. MaxVer
NoVer == 0
MaybePubkey == Pubkeys \cup {NoKey}

Redeem == [busy : BOOLEAN, pk : MaybePubkey]   \* pk: the Host pubkey supplied
NoRedeem == [busy |-> FALSE, pk |-> NoKey]
Request == [busy : BOOLEAN,
            key : 0 .. MaxVer,    \* the resume key presented
            seen : BOOLEAN]       \* the row was unrevoked when the Director read it
NoRequest == [busy |-> FALSE, key |-> NoVer, seen |-> FALSE]
Reply == [dev : Invites,
          pres : 0 .. MaxVer,     \* key the request presented; none for a redeem
          ver : 0 .. MaxVer,      \* key minted for the holder; none without a rotation
          main : BOOLEAN]         \* the holder waits for it; every reply carries a JWT
NoDevice == [state |-> "none", pin |-> NoKey, cur |-> NoVer, grace |-> NoVer,
             age |-> 0, graceTtl |-> 0]

Dec(n) == IF n > 0 THEN n - 1 ELSE 0
Redeemable(i) == invite[i].status = "unused" /\ invite[i].ttl > 0

\* With the compare-and-set a racer whose invite is no longer redeemable can
\* only be refused, so it is done.
Racing(inv, i, r) ==
    IF RedeemIsCAS /\ ~(inv[i].status = "unused" /\ inv[i].ttl > 0) THEN NoRedeem ELSE r

\* Ground truth for key k of device i at this instant.
Standing(i, k) ==
    IF k = device[i].cur /\ device[i].age < ResumeTTL THEN "current"
    ELSE IF k = device[i].grace /\ device[i].graceTtl > 0 THEN "grace"
    ELSE "retired"

\* The verdict a Director gives key k of device i at this instant.
Accepts(i, k) ==
    /\ device[i].state = "live"
    /\ Standing(i, k) # "retired" \/ (~RefuseRetiredKey /\ k <= device[i].cur)

\* A holder presents its newest key until the Store refuses it.
Held(i) == {client[i].new, client[i].prev} \ {NoVer}
Presents(i) == IF client[i].refused THEN client[i].prev ELSE client[i].new
Usable(i) == device[i].state = "live" /\ \E k \in Held(i) : Standing(i, k) # "retired"
Behind(i) == Usable(i) /\ client[i].new # device[i].cur

TypeOK ==
    /\ hostPk \in MaybePubkey
    /\ invite \in [Invites -> [status : {"none", "unused", "used"}, ttl : 0 .. InviteTTL,
                               pin : MaybePubkey]]
    /\ device \in [Invites -> [state : {"none", "live", "revoked"}, pin : MaybePubkey,
                               cur : 0 .. MaxVer, grace : 0 .. MaxVer,
                               age : 0 .. ResumeTTL, graceTtl : 0 .. GraceWindow]]
    /\ redeem \in [Directors -> [Invites -> Redeem]]
    /\ serving \in [Invites -> Request]
    /\ client \in [Invites -> [new : 0 .. MaxVer, prev : 0 .. MaxVer, refused : BOOLEAN,
                               waiting : BOOLEAN, jwt : 0 .. JwtTTL]]
    /\ replies \subseteq Reply
    /\ lost \in 0 .. MaxLost /\ duped \in 0 .. MaxDup
    /\ rows \in [Invites -> 0 .. Cardinality(Directors)]
    /\ adminRevoked \subseteq Invites

Init ==
    /\ hostPk = NoKey
    /\ invite = [i \in Invites |-> [status |-> "none", ttl |-> 0, pin |-> NoKey]]
    /\ device = [i \in Invites |-> NoDevice]
    /\ redeem = [d \in Directors |-> [i \in Invites |-> NoRedeem]]
    /\ serving = [i \in Invites |-> NoRequest]
    /\ client = [i \in Invites |-> [new |-> NoVer, prev |-> NoVer, refused |-> FALSE,
                                    waiting |-> FALSE, jwt |-> 0]]
    /\ replies = {}
    /\ lost = 0 /\ duped = 0
    /\ rows = [i \in Invites |-> 0]
    /\ adminRevoked = {}

(***************************************************************************)
(* Invites.                                                                *)
(***************************************************************************)
Issue(i, pin) ==
    /\ invite[i].status = "none"
    /\ \A r \in Rolling : client[r].new = NoVer
    /\ invite' = [invite EXCEPT ![i] = [status |-> "unused", ttl |-> InviteTTL, pin |-> pin]]
    /\ UNCHANGED <<hostPk, device, redeem, serving, client, replies, lost, duped, rows,
                   adminRevoked>>

\* The Host supplies its pubkey when it redeems. Codes are interchangeable,
\* so the Admin hands them out in a fixed order.
CreateHostInvite(i) ==
    /\ invite[i].status = "none"
    /\ i = CHOOSE j \in HostInvites : invite[j].status = "none"
    /\ Issue(i, NoKey)

\* A Client invite is bound to the pubkey the endpoint is pinned to. The Admin
\* issues it; so does a paired Host whose row is live, with its resume key.
CreateClientInvite(i) == hostPk # NoKey /\ Issue(i, hostPk)

HostCreatesClientInvite(h, i) == device[h].state = "live" /\ Issue(i, hostPk)

(***************************************************************************)
(* Redeem, in two steps so that Directors interleave.                      *)
(***************************************************************************)
\* Pubkeys are interchangeable, so the Host that pins the endpoint presents
\* a fixed one; a later Host presents the same one or another.
Supplied(i) ==
    IF i \in ClientInvites THEN {NoKey}
    ELSE IF hostPk = NoKey THEN {CHOOSE pk \in Pubkeys : TRUE} ELSE Pubkeys

RedeemStart(d, i, pk) ==
    /\ ~redeem[d][i].busy /\ Redeemable(i)
    /\ pk \in Supplied(i)
    /\ redeem' = [redeem EXCEPT ![d][i] = [busy |-> TRUE, pk |-> pk]]
    /\ UNCHANGED <<hostPk, invite, device, serving, client, replies, lost, duped, rows,
                   adminRevoked>>

\* One transaction: the invite goes from unused to used, the row is inserted
\* at version 1 and, for a Host, the endpoint is pinned. A Host pubkey other
\* than the pinned one is refused with 409 and the invite stays unused. The
\* first key travels in the reply; if that is lost the row is an orphan and
\* the device needs a new invite.
RedeemCommit(d, i) ==
    LET host == i \in HostInvites
        pin == IF host THEN redeem[d][i].pk ELSE invite[i].pin
        pinned == IF host THEN hostPk \in {NoKey, pin} \/ ~PinHostPubkeyOnce ELSE pin = hostPk
    IN
    /\ redeem[d][i].busy
    /\ IF (RedeemIsCAS => Redeemable(i)) /\ pinned
         THEN /\ invite' = [invite EXCEPT ![i].status = "used", ![i].ttl = 0]
              /\ device' = [device EXCEPT ![i] = [NoDevice EXCEPT !.state = "live",
                                                                  !.pin = pin, !.cur = 1]]
              /\ hostPk' = IF host THEN pin ELSE hostPk
              /\ rows' = [rows EXCEPT ![i] = @ + 1]
              /\ replies' = IF i \notin Rolling THEN replies
                             ELSE replies \cup {[dev |-> i, pres |-> NoVer, ver |-> 1,
                                                 main |-> TRUE]}
         ELSE UNCHANGED <<hostPk, invite, device, rows, replies>>
    /\ redeem' = [e \in Directors |->
                    [redeem[e] EXCEPT ![i] = IF e = d THEN NoRedeem ELSE Racing(invite', i, @)]]
    /\ UNCHANGED <<serving, client, lost, duped, adminRevoked>>

(***************************************************************************)
(* Refresh.                                                                *)
(***************************************************************************)
\* The holder sends one request at a time; a Director reads the row.
RefreshStart(i) ==
    /\ i \in Rolling
    /\ client[i].new # NoVer /\ ~client[i].waiting
    /\ client' = [client EXCEPT ![i].waiting = TRUE]
    /\ serving' = [serving EXCEPT ![i] = [busy |-> TRUE, key |-> Presents(i),
                                          seen |-> device[i].state = "live"]]
    /\ UNCHANGED <<hostPk, invite, device, redeem, replies, lost, duped, rows, adminRevoked>>

\* What a holder makes of a refusal: its newest key is dead, so it falls back
\* on the key it presented to obtain that one.
Refused(c, k) ==
    [c EXCEPT !.waiting = FALSE, !.refused = @ \/ (k = c.new /\ c.prev # NoVer)]

\* One transaction. The current key rotates when a rotation is due; the grace
\* key always does, because the key its holder missed cannot be sent again.
\* With RefreshChecksRevoked off the row is written back as it was read.
Answer(i, k, main, seen) ==
    LET row == device[i]
        standing == Standing(i, k)
        unrevoked == IF RefreshChecksRevoked THEN row.state = "live" ELSE seen
        due == row.age >= RotationInterval
        rotate == \/ standing = "current" /\ due /\ row.cur < MaxScheduledVer
                  \/ standing = "grace" /\ (due \/ RecoveryIgnoresRateLimit)
        keep == standing = "grace" /\ GraceAdvancesOnlyOnCurrent
        rotated == [row EXCEPT !.state = "live", !.cur = @ + 1, !.age = 0,
                               !.grace = IF keep THEN @ ELSE row.cur,
                               !.graceTtl = IF keep THEN @ ELSE GraceWindow]
    IN
    IF unrevoked /\ (standing # "retired" \/ ~RefuseRetiredKey)
      THEN /\ replies' = replies \cup {[dev |-> i, pres |-> k, main |-> main,
                                        ver |-> IF rotate THEN row.cur + 1 ELSE NoVer]}
           /\ device' = IF rotate THEN [device EXCEPT ![i] = rotated] ELSE device
           /\ UNCHANGED client
      ELSE /\ device' = IF unrevoked /\ ~RetiredKeyKeepsDevice
                          THEN [device EXCEPT ![i].state = "revoked"]
                          ELSE device                                 \* 401, nothing else
           /\ client' = IF main THEN [client EXCEPT ![i] = Refused(@, k)] ELSE client
           /\ UNCHANGED replies

RefreshCommit(i) ==
    /\ serving[i].busy
    /\ serving' = [serving EXCEPT ![i] = NoRequest]
    /\ Answer(i, serving[i].key, TRUE, serving[i].seen)
    /\ UNCHANGED <<hostPk, invite, redeem, lost, duped, rows, adminRevoked>>

\* A second request with a key the holder has reaches a Director: a copy the
\* network made, or a retry that races the first. A key the holder dropped
\* is retired by then, and a copy of it could only be refused.
Replay(i, k) ==
    /\ i \in Rolling /\ k \in Held(i)
    /\ duped < MaxDup
    /\ duped' = duped + 1
    /\ Answer(i, k, FALSE, device[i].state = "live")
    /\ UNCHANGED <<hostPk, invite, redeem, serving, lost, rows, adminRevoked>>

\* A holder takes a key only if it is newer than the one it has, and keeps
\* the key it presented for it: right after the commit these two are exactly
\* what the Store holds.
ReplyDelivered(m) ==
    LET c == client[m.dev]
        adopt == m.ver # NoVer /\ (m.ver > c.new \/ (~ClientKeepsNewestReply /\ m.ver # c.new))
    IN
    /\ m \in replies
    /\ replies' = replies \ {m}
    /\ client' = [client EXCEPT ![m.dev] =
                    [new |-> IF adopt THEN m.ver ELSE c.new,
                     prev |-> IF ~adopt THEN c.prev
                              ELSE IF ClientKeepsPresentedKey THEN m.pres ELSE NoVer,
                     refused |-> c.refused /\ ~adopt,
                     waiting |-> c.waiting /\ ~m.main,
                     jwt |-> JwtTTL]]
    /\ UNCHANGED <<hostPk, invite, device, redeem, serving, lost, duped, rows, adminRevoked>>

\* The holder of a refresh times out. The reply to a duplicate, and the one
\* that carries a device's first key, may vanish too; the budget ignores them.
ReplyLost(m) ==
    /\ m \in replies
    /\ replies' = replies \ {m}
    /\ IF m.main /\ m.pres # NoVer
         THEN /\ lost < MaxLost
              /\ lost' = lost + 1
              /\ client' = [client EXCEPT ![m.dev].waiting = FALSE]
         ELSE UNCHANGED <<lost, client>>
    /\ UNCHANGED <<hostPk, invite, device, redeem, serving, duped, rows, adminRevoked>>

(***************************************************************************)
(* Admin and clock.                                                        *)
(***************************************************************************)
RevokeDevice(i) ==
    /\ device[i].state = "live"
    /\ device' = [device EXCEPT ![i].state = "revoked"]
    /\ adminRevoked' = adminRevoked \cup {i}
    /\ UNCHANGED <<hostPk, invite, redeem, serving, client, replies, lost, duped, rows>>

\* Only a live row whose holder is followed has clocks anybody reads. With
\* MintRequiresResume off a holder trades a JWT that is still valid for a
\* fresh one, and no Director looks at the Store.
Tick ==
    /\ invite' = [i \in Invites |-> [invite[i] EXCEPT !.ttl = Dec(@)]]
    /\ device' = [i \in Invites |->
                    IF device[i].state # "live" \/ i \notin Rolling THEN device[i]
                    ELSE [device[i] EXCEPT !.age = IF @ < ResumeTTL THEN @ + 1 ELSE @,
                                           !.graceTtl = Dec(@)]]
    /\ client' = [i \in Invites |->
                    [client[i] EXCEPT !.jwt = IF MintRequiresResume THEN Dec(@) ELSE @]]
    /\ redeem' = [d \in Directors |-> [i \in Invites |-> Racing(invite', i, redeem[d][i])]]
    /\ UNCHANGED <<hostPk, serving, replies, lost, duped, rows, adminRevoked>>

Next ==
    \/ Tick
    \/ \E i \in HostInvites : CreateHostInvite(i)
    \/ \E i \in ClientInvites :
          CreateClientInvite(i) \/ \E h \in HostInvites : HostCreatesClientInvite(h, i)
    \/ \E d \in Directors, i \in Invites :
          RedeemCommit(d, i) \/ \E pk \in MaybePubkey : RedeemStart(d, i, pk)
    \/ \E i \in Invites :
          \/ RefreshStart(i) \/ RefreshCommit(i) \/ RevokeDevice(i)
          \/ \E k \in Vers : Replay(i, k)
    \/ \E m \in replies : ReplyDelivered(m) \/ ReplyLost(m)

\* No fairness on the clock, on redeem or on faults. A holder keeps refreshing.
Fairness ==
    \A i \in Rolling :
        /\ WF_vars(RefreshStart(i)) /\ WF_vars(RefreshCommit(i))
        /\ WF_vars(\E m \in replies : m.dev = i /\ ReplyDelivered(m))

Spec == Init /\ [][Next]_vars /\ Fairness

(***************************************************************************)
(* Safety.                                                                 *)
(***************************************************************************)
\* An invite inserts at most one device row, however many Directors and
\* retries race on it.
InviteAtMostOnce == \A i \in Invites : rows[i] <= 1

\* Every paired device, and every Client invite, carries the pubkey the
\* endpoint is pinned to.
HostPubkeyPinned ==
    /\ \A i \in Invites : device[i].state # "none" => device[i].pin = hostPk
    /\ \A i \in ClientInvites : invite[i].status # "none" => invite[i].pin = hostPk

\* Neither the Store's current version nor a holder's newest key goes back.
VersionMonotonic ==
    [][\A i \in Invites : /\ device'[i].cur >= device[i].cur
                          /\ client'[i].new >= client[i].new]_vars

\* The grace key is older than the current one and no holder is ahead of the
\* Store.
VersionOrder ==
    \A i \in Invites :
        /\ device[i].state # "none" => device[i].grace < device[i].cur
        /\ client[i].new <= device[i].cur

\* At most two keys of a device pass verification at any instant.
AtMostTwoLiveKeys ==
    \A i \in Invites : Cardinality({k \in Vers : Accepts(i, k)}) <= 2

\* A refresh is only ever answered on a key that is current or grace, and
\* unexpired, at that moment; and presenting any other key never revokes the
\* device: only an Admin does.
RetiredKeyNeverAccepted ==
    [][\A i \in Invites :
          /\ \A m \in replies' \ replies :
                m.dev = i /\ m.pres # NoVer => Standing(i, m.pres) # "retired"
          /\ device[i].state = "live" /\ device'[i].state = "revoked"
                => i \in adminRevoked']_vars

\* A revoked row is never written again and nothing is minted for it.
RevokeDominatesRefresh ==
    [][\A i \in Invites :
          device[i].state = "revoked" =>
              /\ device'[i] = device[i]
              /\ \A m \in replies' \ replies : m.dev # i]_vars

\* The Store never retires every key a holder has. Only the clock can leave
\* a holder without an accepted key, whatever is lost, duplicated or late.
NoSelfLockoutUnderLostReply ==
    \A i \in Invites :
        device[i].state = "live" /\ Held(i) # {}
            => Held(i) \cap {device[i].cur, device[i].grace} # {}

(***************************************************************************)
(* Liveness. There is no fairness on the clock. A holder that can still    *)
(* refresh but does not have the current key is behind the Store. It       *)
(* catches up however slowly time passes, unless it is revoked or the      *)
(* clock closes its window first. And once the clock does move, a revoked  *)
(* device is left without a valid JWT for good.                            *)
(***************************************************************************)
LostReplyEventuallyRecovers == \A i \in Rolling : []<>~Behind(i)

RevokedDeviceConvergesUnauthorized ==
    WF_vars(Tick) =>
        \A i \in Rolling : <>[](device[i].state = "revoked" => client[i].jwt = 0)
=============================================================================
