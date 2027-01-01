#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use relay_proto::{AdminStatusResponse, RevokeRequest, RevokeResponse};
use tempfile::TempDir;
use tokio::net::TcpListener;

pub const ENDPOINT: &str = "echo@test";
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(8);

pub fn temp_dir() -> TempDir {
    tempfile::tempdir().expect("tempdir")
}

pub fn loopback_ephemeral() -> SocketAddr {
    "127.0.0.1:0".parse().expect("loopback addr")
}

pub async fn spawn_echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let addr = listener.local_addr().expect("echo addr");
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (mut reader, mut writer) = socket.into_split();
                if let Err(err) = tokio::io::copy(&mut reader, &mut writer).await {
                    eprintln!("echo copy failed: {err}");
                }
            });
        }
    });
    addr
}

pub async fn wait_for<F, Fut>(mut check: F, label: &str)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while Instant::now() < deadline {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {label}");
}

pub async fn fetch_status(http_url: &str, admin_token: &str) -> AdminStatusResponse {
    reqwest::Client::new()
        .get(format!("{http_url}/v1/admin/status"))
        .bearer_auth(admin_token)
        .send()
        .await
        .expect("status request")
        .error_for_status()
        .expect("status 2xx")
        .json::<AdminStatusResponse>()
        .await
        .expect("status json")
}

pub async fn post_revoke(http_url: &str, admin_token: &str, endpoint_id: &str) -> RevokeResponse {
    reqwest::Client::new()
        .post(format!("{http_url}/v1/admin/revoke"))
        .bearer_auth(admin_token)
        .json(&RevokeRequest {
            endpoint_id: Some(endpoint_id.to_owned()),
            lease_id: None,
            reason: "integration_test_revoke".to_owned(),
        })
        .send()
        .await
        .expect("revoke request")
        .error_for_status()
        .expect("revoke 2xx")
        .json::<RevokeResponse>()
        .await
        .expect("revoke json")
}

pub async fn roundtrip(stream: &mut relay_sdk::SecureStream, payload: &[u8]) -> Vec<u8> {
    stream.send(payload).await.expect("send plaintext");
    tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("echo timeout")
        .expect("echo error")
        .expect("echo closed unexpectedly")
}

pub fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

pub trait ResultExt<T, E> {
    fn expect_error(self, msg: &str) -> E;
}

impl<T, E> ResultExt<T, E> for Result<T, E> {
    fn expect_error(self, msg: &str) -> E {
        match self {
            Ok(_) => panic!("{msg}"),
            Err(err) => err,
        }
    }
}

pub async fn fetch_metrics(http_url: &str) -> String {
    reqwest::Client::new()
        .get(format!("{http_url}/metrics"))
        .send()
        .await
        .expect("metrics request")
        .error_for_status()
        .expect("metrics 2xx")
        .text()
        .await
        .expect("metrics text")
}

pub fn parse_metric(metrics: &str, name: &str) -> Option<u64> {
    let prefix = format!("{name} ");
    metrics
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .and_then(|value| value.trim().parse::<u64>().ok())
}
