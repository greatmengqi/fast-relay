//! When a host dials again after it lost its Control connection, and whether
//! it dials again at all.
//!
//! Everything here is a pure function of the failure, the clock and a jitter
//! value the caller draws, so the rules can be tested without a network.

use std::time::Duration;

use relay_proto::close_codes;
use tokio::time::Instant;

use crate::error::SdkError;

/// First step of the backoff ladder.
const RETRY_BASE_MS: u64 = 1_000;
/// Ceiling of the backoff ladder.
const RETRY_MAX_MS: u64 = 5 * 60_000;
/// A Cell restart drops every host on it in the same instant. Each waits a
/// random part of this before asking the Director, so they do not arrive together.
const RECONNECT_SPREAD_MS: u64 = 3_000;
/// A drain moves every host of a Cell; they are spread wider.
const DRAIN_SPREAD_MS: u64 = 10_000;
/// A refused credential: spread the re-assign that replaces it.
const AUTH_SPREAD_MS: u64 = 2_000;
/// Another host holds the seat. Dialing back quickly would make the two evict each other forever.
const SUPERSEDED_WAIT_MS: u64 = 30_000;
/// Only a connection that lived this long earns a fresh backoff.
const STABLE_CONNECTION: Duration = Duration::from_secs(60);
/// A flapping connection backs off from at most this ladder step.
const SHORT_LIVED_MAX_STEP: u32 = 6;
/// Ceiling of the first wait of an episode.
const FIRST_RECONNECT_MAX_MS: u64 = 60_000;

/// A uniformly random fraction in `[0, 1)`, as sixteen random bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Jitter(pub u16);

impl Jitter {
    pub(crate) fn draw() -> Self {
        Self(u16::from_be_bytes(relay_proto::ids::random_bytes()))
    }

    /// A random whole number in `[0, cap_ms]`.
    fn within(self, cap_ms: u64) -> u64 {
        cap_ms.saturating_add(1).saturating_mul(u64::from(self.0)) >> 16
    }
}

/// Who refused, which decides whether asking again can help.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Peer {
    /// The Director, answering `/v1/assign` with the host's long-lived credential.
    Director,
    /// A Cell the Director sent the host to, shown a ticket the Director issued.
    AssignedCell,
    /// A Cell the host was configured with, shown the host's own credential.
    ConfiguredCell,
}

/// Why a Control connection was lost or could not be made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Loss {
    /// The Cell is draining.
    Draining,
    /// A Cell refused a ticket; a new one may be accepted.
    TicketRefused,
    /// Another Control connection took this endpoint's seat.
    Superseded,
    /// Silence, a transport failure, a restart, a stale placement.
    Dropped,
}

impl Loss {
    const fn spread_ms(self) -> u64 {
        match self {
            Self::Draining => DRAIN_SPREAD_MS,
            Self::TicketRefused => AUTH_SPREAD_MS,
            Self::Superseded | Self::Dropped => RECONNECT_SPREAD_MS,
        }
    }
}

/// Why a host agent stopped for good.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminationReason {
    /// The agent was shut down by its owner.
    Shutdown,
    /// The host's own credential was refused, so no retry can succeed.
    CredentialRefused {
        /// What the relay answered.
        detail: String,
    },
    /// The relay does not accept what this host is configured to do.
    Rejected {
        /// What the relay answered.
        detail: String,
    },
    /// The agent itself failed.
    Failed {
        /// What went wrong.
        detail: String,
    },
}

impl std::fmt::Display for TerminationReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shutdown => f.write_str("shut down"),
            Self::CredentialRefused { detail } => write!(f, "credential refused: {detail}"),
            Self::Rejected { detail } => write!(f, "rejected by the relay: {detail}"),
            Self::Failed { detail } => write!(f, "agent failure: {detail}"),
        }
    }
}

/// What a failure means for the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Try again after a wait.
    Retry {
        loss: Loss,
        /// Wait the server asked for.
        retry_after: Option<Duration>,
    },
    /// Stop: trying again cannot succeed.
    Stop(TerminationReason),
}

const fn retry(loss: Loss) -> Verdict {
    Verdict::Retry {
        loss,
        retry_after: None,
    }
}

/// Reads a failure by who produced it.
///
/// A refusal is final only when the party that issued the credential refuses
/// it. A Cell that refuses a ticket may simply not have the Director's newest
/// key yet, so the host asks the Director again instead of stopping. A timeout
/// or a dropped connection is never a refusal, whatever was in flight.
pub(crate) fn judge(error: &SdkError, peer: Peer) -> Verdict {
    let refused = |detail: String| match peer {
        Peer::AssignedCell => retry(Loss::TicketRefused),
        Peer::Director | Peer::ConfiguredCell => {
            Verdict::Stop(TerminationReason::CredentialRefused { detail })
        }
    };
    match error {
        SdkError::HttpStatus {
            status: 401 | 403, ..
        } => refused(error.to_string()),
        SdkError::HttpStatus {
            status: 400 | 404 | 422,
            ..
        } if peer == Peer::Director => Verdict::Stop(TerminationReason::Rejected {
            detail: error.to_string(),
        }),
        SdkError::HttpStatus {
            status: 503,
            body,
            retry_after,
        } if body.starts_with("cell_draining") => Verdict::Retry {
            loss: Loss::Draining,
            retry_after: *retry_after,
        },
        SdkError::HttpStatus { retry_after, .. } => Verdict::Retry {
            loss: Loss::Dropped,
            retry_after: *retry_after,
        },
        SdkError::Closed { code, .. } => match *code {
            close_codes::UNAUTHORIZED | close_codes::FORBIDDEN => refused(error.to_string()),
            close_codes::DRAINING => retry(Loss::Draining),
            close_codes::SUPERSEDED => retry(Loss::Superseded),
            _ => retry(Loss::Dropped),
        },
        SdkError::Proto(_)
        | SdkError::Ws(_)
        | SdkError::Http(_)
        | SdkError::Json(_)
        | SdkError::Io(_)
        | SdkError::Crypto(_)
        | SdkError::Handshake(_)
        | SdkError::HostKeyMismatch { .. }
        | SdkError::Timeout(_)
        | SdkError::UnexpectedFrame(_)
        | SdkError::Remote { .. }
        | SdkError::Join(_)
        | SdkError::Mux(_)
        | SdkError::StreamLimitExceeded { .. }
        | SdkError::Config(_) => retry(Loss::Dropped),
    }
}

/// How long a host waits before each attempt of a recovery episode.
#[derive(Debug)]
pub(crate) struct Pacing {
    attempt: u32,
    connected_at: Option<Instant>,
    spread_ms: u64,
    /// No attempt may start before this, whatever else happens: a server asked for it.
    not_before: Option<Instant>,
}

impl Pacing {
    pub(crate) const fn new() -> Self {
        Self {
            attempt: 0,
            connected_at: None,
            spread_ms: 0,
            not_before: None,
        }
    }

    /// A Control connection was seated.
    pub(crate) const fn connected(&mut self, now: Instant) {
        self.connected_at = Some(now);
    }

    /// Draws the next step of the ladder. Jitter covers the whole step, and the
    /// step is at least as wide as the spread the episode started from.
    fn draw(&mut self, max_ms: u64, min_cap_ms: u64, jitter: Jitter) -> u64 {
        let ladder_ms = RETRY_BASE_MS
            .saturating_mul(1_u64 << self.attempt.min(20))
            .min(RETRY_MAX_MS)
            .min(max_ms);
        self.attempt = self.attempt.saturating_add(1);
        jitter.within(ladder_ms.max(min_cap_ms.min(max_ms)))
    }

    /// A wait never ends before a deadline a server set, even one set by an earlier failure.
    fn held(&self, now: Instant, wait_ms: u64) -> Duration {
        let wait = Duration::from_millis(wait_ms);
        self.not_before
            .map_or(wait, |at| wait.max(at.saturating_duration_since(now)))
    }

    /// Starts a recovery episode after a seated connection was lost and returns its first wait.
    pub(crate) fn begin(&mut self, loss: Loss, now: Instant, jitter: Jitter) -> Duration {
        let stable = self
            .connected_at
            .is_some_and(|at| now.saturating_duration_since(at) >= STABLE_CONNECTION);
        self.attempt = if stable {
            0
        } else {
            self.attempt.min(SHORT_LIVED_MAX_STEP)
        };
        self.connected_at = None;
        self.spread_ms = loss.spread_ms();
        let wait_ms = self.draw(FIRST_RECONNECT_MAX_MS, self.spread_ms, jitter);
        self.held(now, Self::floor_for(loss).saturating_add(wait_ms))
    }

    /// The wait after a failed attempt within an episode.
    pub(crate) fn retry(
        &mut self,
        loss: Loss,
        retry_after: Option<Duration>,
        now: Instant,
        jitter: Jitter,
    ) -> Duration {
        let asked_ms = retry_after.map_or(0, |wait| {
            u64::try_from(wait.as_millis()).unwrap_or(u64::MAX)
        });
        if let Some(wait) = retry_after {
            let until = now + wait;
            self.not_before = Some(self.not_before.map_or(until, |at| at.max(until)));
        }
        // A shared Retry-After brings back together the hosts the first spread
        // separated, so the jitter on top of it is at least that spread.
        let min_cap_ms = if asked_ms > 0 {
            self.spread_ms.max(loss.spread_ms())
        } else {
            0
        };
        let wait_ms = self.draw(RETRY_MAX_MS, min_cap_ms, jitter);
        self.held(
            now,
            asked_ms.max(Self::floor_for(loss)).saturating_add(wait_ms),
        )
    }

    const fn floor_for(loss: Loss) -> u64 {
        match loss {
            Loss::Superseded => SUPERSEDED_WAIT_MS,
            Loss::Draining | Loss::TicketRefused | Loss::Dropped => 0,
        }
    }
}

#[cfg(test)]
#[path = "test/reconnect.rs"]
mod tests;
