//! TCP tunnels over splices: the pieces `expose` and `dial` are made of.

use std::net::SocketAddr;

use relay_proto::HandshakeMode;
use relay_proto::mux::ResetCode;
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::error::SdkError;
use crate::host::IncomingSplice;
use crate::mux::{MuxConfig, MuxSession, bridge_mux_stream_tcp};
use crate::transport::bridge_secure_tcp;

/// Serves one incoming splice by connecting it to `target`.
///
/// A raw splice becomes one TCP connection. A multiplexed splice becomes one
/// TCP connection per logical stream; a stream whose connection cannot be made
/// is reset on its own and the others carry on.
///
/// # Errors
/// Returns [`SdkError`] when the splice or the target connection fails.
pub async fn serve_splice_to_tcp(
    splice: IncomingSplice,
    target: SocketAddr,
    mux: MuxConfig,
    cancel: CancellationToken,
) -> Result<(), SdkError> {
    match splice.stream.mode() {
        HandshakeMode::Raw => {
            let tcp = TcpStream::connect(target).await?;
            tokio::select! {
                () = cancel.cancelled() => Ok(()),
                bridged = bridge_secure_tcp(splice.stream, tcp) => bridged,
            }
        }
        HandshakeMode::MuxV1 => {
            let mut session = MuxSession::host(splice.stream, mux)?;
            let streams = TaskTracker::new();
            loop {
                let accepted = tokio::select! {
                    () = cancel.cancelled() => None,
                    accepted = session.accept_stream() => accepted,
                };
                let Some(mut stream) = accepted else { break };
                let splice_id = splice.splice_id.clone();
                streams.spawn(async move {
                    let stream_id = stream.id();
                    match TcpStream::connect(target).await {
                        Ok(tcp) => {
                            if let Err(error) = bridge_mux_stream_tcp(stream, tcp).await {
                                tracing::debug!(splice_id, stream_id, error = %error, "mux stream ended with an error");
                            }
                        }
                        Err(error) => {
                            tracing::warn!(splice_id, stream_id, error = %error, "could not reach the target for a mux stream");
                            stream.reset(ResetCode::InternalError);
                        }
                    }
                });
            }
            session.close().await;
            streams.close();
            streams.wait().await;
            Ok(())
        }
    }
}

/// Accepts local TCP connections and carries each over its own logical stream of `session`.
///
/// Returns when the session ends or `cancel` fires.
///
/// # Errors
/// Returns [`SdkError`] when the listener fails.
pub async fn forward_tcp_over_mux(
    listener: &TcpListener,
    session: &MuxSession,
    cancel: &CancellationToken,
) -> Result<(), SdkError> {
    let streams = TaskTracker::new();
    let ended = loop {
        let accepted = tokio::select! {
            () = cancel.cancelled() => break Ok(()),
            accepted = listener.accept() => accepted,
        };
        let (tcp, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => break Err(error.into()),
        };
        match session.open_stream().await {
            Ok(stream) => {
                streams.spawn(async move {
                    if let Err(error) = bridge_mux_stream_tcp(stream, tcp).await {
                        tracing::debug!(%peer, error = %error, "mux stream ended with an error");
                    }
                });
            }
            // At the stream limit only this connection is turned away.
            Err(SdkError::StreamLimitExceeded { limit }) => {
                tracing::warn!(%peer, limit, "stream limit reached; connection refused")
            }
            Err(error) => break Err(error),
        }
    };
    streams.close();
    streams.wait().await;
    ended
}
