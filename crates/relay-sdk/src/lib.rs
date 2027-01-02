//! Client and host SDK for fast-relay.
//!
//! A host ([`HostAgent`]) holds a Control seat on a Cell and accepts the
//! splices dialers open to it. A dialer ([`ClientDialer`]) resolves the host
//! at a Director and opens a splice. Everything carried on a splice is
//! encrypted end to end between the two with Noise `XX`; the relay forwards
//! frames it cannot read.

pub mod client;
pub mod e2ee;
pub mod error;
pub mod host;
pub mod mux;
pub mod profile;
mod proof;
mod reconnect;
pub mod transport;
pub mod tunnel;

#[cfg(test)]
#[path = "test/support.rs"]
mod test_support;

pub use client::{ClientConfig, ClientDialer, DEFAULT_CONNECT_TIMEOUT, DEFAULT_HANDSHAKE_TIMEOUT};
pub use e2ee::{HostIdentity, HostIdentityPin};
pub use error::SdkError;
pub use host::{HostAgent, HostConfig, HostHandle, HostStatus, HostTarget, IncomingSplice};
pub use mux::{
    MuxConfig, MuxSession, MuxStream, MuxStreamReader, MuxStreamWriter, bridge_mux_stream_tcp,
};
pub use profile::{
    DeviceProfile, PROFILE_DIR, ProfileSession, ProfileStore, ResumeKey, redeem_pairing_invite,
    with_profile_token,
};
pub use reconnect::TerminationReason;
pub use relay_proto::HandshakeMode;
pub use transport::{
    SecureReceiver, SecureSender, SecureStream, bridge_secure_tcp, init_crypto_provider,
};
pub use tunnel::{forward_tcp_over_mux, serve_splice_to_tcp};
