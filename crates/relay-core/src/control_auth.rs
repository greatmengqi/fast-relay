//! Authorization of a seated Control connection over time.
//!
//! A seat is authorized by the credential that opened it. While that credential
//! is valid the seat is *active*. Once it expires the seat only *drains*: its
//! splices keep flowing but no new work starts. Past a grace period the Control
//! connection is closed, unless the host's last refresh could not be judged
//! because no verification key was available. Such a seat is held, once per
//! credential and for a bounded time, so a key outage does not turn into every
//! host reconnecting at the same instant.

/// Limits that shape the life of an expired seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthLimits {
    /// How long existing splices continue after the credential expires.
    pub expired_grace_ms: u64,
    /// Longest a seat is held past that while keys are unavailable.
    pub keys_unavailable_grace_ms: u64,
}

/// What a seat is bound to. A refresh must preserve it exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatIdentity {
    /// Subject of the credential.
    pub subject: String,
    /// Endpoint the host exposes.
    pub endpoint_id: String,
    /// Route epoch of an assigned host; `None` for a directly attached one.
    pub route_epoch: Option<u64>,
}

/// How a presented refresh token was judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefreshVerdict {
    /// The token verified.
    Verified {
        /// Who and what the token is bound to.
        identity: SeatIdentity,
        /// When it expires.
        expires_at_ms: u64,
    },
    /// The token is bad.
    Invalid,
    /// No verification key could be obtained; nothing was decided.
    KeysUnavailable,
}

/// What a refresh did to the seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshEffect {
    /// The seat now runs on a later expiry.
    Extended,
    /// The token is good but no newer than the current one.
    Unextended,
    /// The token could not be judged; the seat is unchanged.
    Unjudged,
    /// The token is bad or bound to someone else: close the connection.
    Rejected,
}

/// A change in whether a seat is being held through a key outage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldEvent {
    /// The seat outlived its grace because its refresh went unjudged.
    Held,
    /// A verified, later credential ended the hold.
    Rescued,
    /// A verified but unextended credential ended the hold.
    Ended,
}

/// Why an expired seat is closed, as a bounded metric label.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryLabel {
    /// The host never refreshed.
    Never,
    /// The host refreshed before, but not this credential.
    Refreshed,
    /// The hold through a key outage ran out.
    KeysUnavailable,
}

impl ExpiryLabel {
    /// Stable label text.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::Refreshed => "refreshed",
            Self::KeysUnavailable => "keys_unavailable",
        }
    }
}

/// Where a seat stands at a point in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthPhase {
    /// Authorized: new splices may start.
    Active,
    /// Expired: existing splices continue, nothing new starts.
    DrainOnly,
    /// Expired past every allowance: close the Control connection.
    Expired(ExpiryLabel),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Hold {
    /// Expiry of the credential the hold was granted for.
    expires_at_ms: u64,
    until_ms: u64,
    ended: bool,
}

/// Authorization state of one seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlAuth {
    identity: SeatIdentity,
    expires_at_ms: u64,
    last_refresh_at_ms: Option<u64>,
    keys_unavailable_at_ms: Option<u64>,
    hold: Option<Hold>,
}

impl ControlAuth {
    /// A seat opened by a credential that expires at `expires_at_ms`.
    #[must_use]
    pub const fn new(identity: SeatIdentity, expires_at_ms: u64) -> Self {
        Self {
            identity,
            expires_at_ms,
            last_refresh_at_ms: None,
            keys_unavailable_at_ms: None,
            hold: None,
        }
    }

    /// Who the seat belongs to.
    #[must_use]
    pub const fn identity(&self) -> &SeatIdentity {
        &self.identity
    }

    /// When the current credential expires.
    #[must_use]
    pub const fn expires_at_ms(&self) -> u64 {
        self.expires_at_ms
    }

    /// Whether new work may start. Dialers see the seat as expired from the
    /// credential's own expiry, even while a hold keeps the connection open.
    #[must_use]
    pub const fn is_active(&self, now_ms: u64) -> bool {
        now_ms <= self.expires_at_ms
    }

    fn hold_in_force(&self) -> Option<Hold> {
        self.hold
            .filter(|hold| hold.expires_at_ms == self.expires_at_ms && !hold.ended)
    }

    /// When the Control connection is closed for expiry.
    #[must_use]
    pub fn close_at_ms(&self, limits: AuthLimits) -> u64 {
        self.hold_in_force().map_or_else(
            || self.expires_at_ms.saturating_add(limits.expired_grace_ms),
            |hold| hold.until_ms,
        )
    }

    /// Applies the verdict on an in-band refresh.
    pub fn refresh(
        &mut self,
        verdict: RefreshVerdict,
        now_ms: u64,
    ) -> (RefreshEffect, Option<HoldEvent>) {
        match verdict {
            RefreshVerdict::KeysUnavailable => {
                self.keys_unavailable_at_ms = Some(now_ms);
                (RefreshEffect::Unjudged, None)
            }
            RefreshVerdict::Verified {
                identity,
                expires_at_ms,
            } if identity == self.identity => {
                let held = self.hold_in_force().is_some();
                self.keys_unavailable_at_ms = None;
                if expires_at_ms > self.expires_at_ms {
                    self.expires_at_ms = expires_at_ms;
                    self.last_refresh_at_ms = Some(now_ms);
                    self.hold = None;
                    (RefreshEffect::Extended, held.then_some(HoldEvent::Rescued))
                } else {
                    // The spent hold is kept, marked ended, so the same expiry is never held twice.
                    if let Some(hold) = &mut self.hold {
                        hold.ended = true;
                    }
                    (RefreshEffect::Unextended, held.then_some(HoldEvent::Ended))
                }
            }
            RefreshVerdict::Verified { .. } | RefreshVerdict::Invalid => {
                self.keys_unavailable_at_ms = None;
                self.hold = None;
                (RefreshEffect::Rejected, None)
            }
        }
    }

    /// Judges the seat at `now_ms`. `jitter_ms` shortens a newly granted hold so
    /// seats held by one outage do not all close in the same instant.
    pub fn check(
        &mut self,
        now_ms: u64,
        limits: AuthLimits,
        jitter_ms: u64,
    ) -> (AuthPhase, Option<HoldEvent>) {
        if now_ms <= self.expires_at_ms {
            return (AuthPhase::Active, None);
        }
        let close_at = self.close_at_ms(limits);
        if now_ms <= close_at {
            return (AuthPhase::DrainOnly, None);
        }
        let unjudged = self
            .keys_unavailable_at_ms
            .is_some_and(|at| at > self.last_refresh_at_ms.unwrap_or(0));
        let never_held = self
            .hold
            .is_none_or(|hold| hold.expires_at_ms != self.expires_at_ms);
        if unjudged && never_held {
            let until_ms = close_at
                .saturating_add(limits.keys_unavailable_grace_ms)
                .saturating_sub(jitter_ms.min(limits.keys_unavailable_grace_ms));
            self.hold = Some(Hold {
                expires_at_ms: self.expires_at_ms,
                until_ms,
                ended: false,
            });
            return if now_ms <= until_ms {
                (AuthPhase::DrainOnly, Some(HoldEvent::Held))
            } else {
                (AuthPhase::Expired(ExpiryLabel::KeysUnavailable), None)
            };
        }
        let label = if self.hold_in_force().is_some() {
            ExpiryLabel::KeysUnavailable
        } else if self.last_refresh_at_ms.is_some() {
            ExpiryLabel::Refreshed
        } else {
            ExpiryLabel::Never
        };
        (AuthPhase::Expired(label), None)
    }
}

#[cfg(test)]
#[path = "test/control_auth.rs"]
mod tests;
