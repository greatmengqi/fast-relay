//! One-time splice join tickets and bounded header decoding.
//!
//! A Cell mints one [`ConnTicket`] per splice and hands it to the host over the
//! live Control connection. The host presents it when it opens the data-plane
//! socket, so joining a splice never depends on the lifetime of a JWT.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};

/// Raw length of a splice join ticket.
pub const CONN_TICKET_BYTES: usize = 32;

/// Decodes unpadded base64url whose decoded size is between 1 and `max_bytes`.
///
/// Returns `None` for an absent, empty, malformed or oversized value, so a
/// caller can treat every failure as "no header".
#[must_use]
pub fn decode_base64url_bounded(input: Option<&str>, max_bytes: usize) -> Option<Vec<u8>> {
    let input = input?;
    let max_encoded = max_bytes.saturating_mul(4).div_ceil(3).saturating_add(4);
    if input.is_empty() || input.len() > max_encoded {
        return None;
    }
    if !input
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(input).ok()?;
    (!decoded.is_empty() && decoded.len() <= max_bytes).then_some(decoded)
}

/// Extracts the token from an `Authorization: Bearer <token>` header value.
///
/// The scheme is matched case-insensitively; a missing scheme, an empty token or
/// embedded whitespace yields `None`.
#[must_use]
pub fn bearer_token(header: Option<&str>) -> Option<&str> {
    let (scheme, token) = header?.trim().split_once(char::is_whitespace)?;
    let token = token.trim_start();
    (scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && !token.contains(char::is_whitespace))
    .then_some(token)
}

/// Cryptographically random one-time ticket that lets a host join one splice.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ConnTicket([u8; CONN_TICKET_BYTES]);

impl ConnTicket {
    /// Mints a fresh ticket from the OS CSPRNG.
    #[must_use]
    pub fn generate() -> Self {
        Self(crate::ids::random_bytes())
    }

    /// Parses the unpadded base64url wire form.
    #[must_use]
    pub fn parse(encoded: &str) -> Option<Self> {
        decode_base64url_bounded(Some(encoded), CONN_TICKET_BYTES)?
            .try_into()
            .ok()
            .map(Self)
    }

    /// Unpadded base64url wire form (43 characters).
    #[must_use]
    pub fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    /// Raw ticket bytes, for constant-time comparison by the Cell.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; CONN_TICKET_BYTES] {
        &self.0
    }
}

impl std::fmt::Debug for ConnTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnTicket(..)")
    }
}

impl TryFrom<String> for ConnTicket {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value).ok_or_else(|| "invalid splice join ticket".to_owned())
    }
}

impl From<ConnTicket> for String {
    fn from(ticket: ConnTicket) -> Self {
        ticket.encode()
    }
}

#[cfg(test)]
#[path = "test/ticket.rs"]
mod tests;
