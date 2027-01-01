//! fast-relay SDK: host and dialer building blocks for zero-inbound, E2EE blind
//! relay splices.
//!
//! * [`HostAgent`] maintains an outbound Control WebSocket to a Cell and bridges
//!   `OpenSplice` leases to a local TCP target.
//! * [`ClientDialer`] resolves an endpoint through the Director, connects to the
//!   assigned Cell and returns a [`SecureStream`] carrying E2EE records.
//! * The [`e2ee`] module implements the `Noise_XX_25519_ChaChaPoly_SHA256`
//!   handshake and record layer (`snow`) with a persistent host static
//!   [`HostIdentity`] and optional [`HostIdentityPin`] verification; the Cell
//!   never holds any of these keys or plaintext.

pub mod client;
pub mod e2ee;
pub mod error;
pub mod host;
pub mod mux;
pub mod mux_tunnel;
pub mod transport;

pub use client::{ClientConfig, ClientDialer};
pub use e2ee::{E2eeRole, E2eeSession, HostIdentity, HostIdentityPin};
pub use error::SdkError;
pub use host::{HostAgent, HostConfig, HostHandle, HostRegistration};
pub use mux::{
    MuxConfig, MuxSession, MuxStream, MuxStreamReader, MuxStreamWriter, bridge_mux_stream_tcp,
};
pub use mux_tunnel::MuxTunnel;
pub use relay_proto::mux::ResetCode;
pub use transport::{
    SecureReceiver, SecureSender, SecureStream, bridge_secure_tcp, init_crypto_provider,
};
