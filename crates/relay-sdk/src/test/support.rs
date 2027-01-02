#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::time::Duration;

use relay_proto::HandshakeMode;
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::MaybeTlsStream;

use crate::e2ee::{HostIdentity, HostIdentityPin};
use crate::transport::{
    SecureStream, WsRequest, WsStream, client_handshake, connect_ws, host_handshake,
};

pub(crate) const SPLICE_ID: &str = "sp-test";
const TIMEOUT: Duration = Duration::from_secs(5);

/// Two ends of one WebSocket over loopback, with nothing in between.
pub(crate) async fn ws_pair() -> (WsStream, WsStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let accept = async {
        let (tcp, _) = listener.accept().await.unwrap();
        tokio_tungstenite::accept_async(MaybeTlsStream::Plain(tcp))
            .await
            .unwrap()
    };
    let request = WsRequest {
        url: &url,
        bearer: None,
        headers: &[],
        ca_cert_pem: None,
    };
    let (accepted, connected) = tokio::join!(accept, connect_ws(request, TIMEOUT));
    (connected.unwrap(), accepted)
}

/// A dialer and a host that finished the end-to-end handshake.
pub(crate) async fn secure_pair(mode: HandshakeMode) -> (SecureStream, SecureStream) {
    let identity = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::Pinned(identity.public_key_bytes());
    let (dialer, host) = ws_pair().await;
    let (dialer, host) = tokio::join!(
        client_handshake(dialer, SPLICE_ID, TIMEOUT, mode, &pin),
        host_handshake(host, SPLICE_ID, TIMEOUT, &identity),
    );
    (dialer.unwrap(), host.unwrap())
}

/// A listener that accepts connections and never says anything.
pub(crate) async fn silent_listener() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut held: Vec<TcpStream> = Vec::new();
        loop {
            if let Ok((stream, _)) = listener.accept().await {
                held.push(stream);
            }
        }
    });
    (addr, task)
}
