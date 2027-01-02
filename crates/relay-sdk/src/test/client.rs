#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::*;

/// Answers every request on a fresh listener with `response`, counting requests.
async fn canned(response: String) -> (std::net::SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            let mut request = [0_u8; 4096];
            let _read = tcp.read(&mut request).await;
            let _written = tcp.write_all(response.as_bytes()).await;
        }
    });
    (addr, hits)
}

fn dialer(director: std::net::SocketAddr) -> ClientDialer {
    let config = ClientConfig::new(
        format!("http://{director}"),
        "ep-1",
        "client-token",
        HostIdentityPin::Unpinned,
    )
    .with_timeouts(Duration::from_secs(2), Duration::from_secs(2));
    ClientDialer::new(config).unwrap()
}

#[tokio::test]
async fn a_redirect_from_the_director_is_never_followed_with_the_credential() {
    let (elsewhere, elsewhere_hits) =
        canned("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}".to_owned()).await;
    for status in [
        "301 Moved Permanently",
        "307 Temporary Redirect",
        "308 Permanent Redirect",
    ] {
        let redirect = format!(
            "HTTP/1.1 {status}\r\nlocation: http://{elsewhere}/v1/resolve\r\ncontent-length: 0\r\n\r\n"
        );
        let (director, director_hits) = canned(redirect).await;
        let error = dialer(director).resolve().await.unwrap_err();
        assert!(
            matches!(error.http_status(), Some(301 | 307 | 308)),
            "{status}: {error}"
        );
        assert_eq!(director_hits.load(Ordering::SeqCst), 1);
    }
    assert_eq!(
        elsewhere_hits.load(Ordering::SeqCst),
        0,
        "the token was sent to the redirect target"
    );
}

#[tokio::test]
async fn a_refusal_from_the_director_keeps_its_status_code_and_retry_after() {
    let body = r#"{"error":"endpoint_offline","message":"the host is not connected right now"}"#;
    let response = format!(
        "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\nretry-after: 2\r\ncontent-length: {}\r\n\r\n{body}",
        body.len()
    );
    let (director, _) = canned(response).await;
    let error = dialer(director).connect().await.unwrap_err();
    let SdkError::HttpStatus {
        status,
        body,
        retry_after,
    } = &error
    else {
        panic!("unexpected error: {error}");
    };
    assert_eq!((*status, *retry_after), (503, Some(Duration::from_secs(2))));
    assert_eq!(
        body,
        "endpoint_offline: the host is not connected right now"
    );
}

#[test]
fn a_dialer_refuses_a_configuration_that_names_no_usable_director_or_endpoint() {
    let new = |director: &str, endpoint: &str| {
        ClientDialer::new(ClientConfig::new(
            director,
            endpoint,
            "token",
            HostIdentityPin::Unpinned,
        ))
    };
    assert!(new("http://director.example", "ep-1").is_ok());
    assert!(new("ws://director.example", "ep-1").is_err());
    assert!(new("director.example", "ep-1").is_err());
    assert!(new("http://director.example", "bad id").is_err());
    let bad_ca = ClientConfig::new(
        "http://director.example",
        "ep-1",
        "token",
        HostIdentityPin::Unpinned,
    )
    .with_ca_cert_pem(b"not a pem".to_vec());
    assert!(ClientDialer::new(bad_ca).is_err());
}
