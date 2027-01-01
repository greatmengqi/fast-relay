#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::path::{Path, PathBuf};
use std::time::Duration;

use pretty_assertions::assert_eq;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use relay_core::{ServerConfig, start_combined};
use relay_proto::{HealthResponse, RevokeRequest, RevokeResponse, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity};
use support::{ENDPOINT, loopback_ephemeral, spawn_echo_server, temp_dir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct TlsMaterial {
    cert_path: PathBuf,
    key_path: PathBuf,
    ca_pem: Vec<u8>,
}

fn write_tls_material(dir: &Path) -> TlsMaterial {
    let ca_key = KeyPair::generate().expect("generate CA key");
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).expect("CA params");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(DnType::CommonName, "fast-relay test CA");
    let ca_cert = ca_params.self_signed(&ca_key).expect("self-signed CA");
    let ca_pem = ca_cert.pem();
    let issuer = Issuer::new(ca_params, ca_key);

    let leaf_key = KeyPair::generate().expect("generate leaf key");
    let mut leaf_params =
        CertificateParams::new(vec!["localhost".to_owned(), "127.0.0.1".to_owned()])
            .expect("leaf params");
    leaf_params
        .distinguished_name
        .push(DnType::CommonName, "localhost");
    let leaf_cert = leaf_params
        .signed_by(&leaf_key, &issuer)
        .expect("signed leaf cert");
    let leaf_pem = leaf_cert.pem();

    let cert_path = dir.join("tls-cert.pem");
    let key_path = dir.join("tls-key.pem");
    let chain_pem = format!("{leaf_pem}{ca_pem}");
    std::fs::write(&cert_path, chain_pem).expect("write cert chain");
    std::fs::write(&key_path, leaf_key.serialize_pem()).expect("write key");
    TlsMaterial {
        cert_path,
        key_path,
        ca_pem: ca_pem.into_bytes(),
    }
}

fn https_client(ca_pem: &[u8]) -> reqwest::Client {
    reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(ca_pem).expect("root cert"))
        .timeout(Duration::from_secs(5))
        .build()
        .expect("https client")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_tls_serves_https_resolve_and_wss_mux_roundtrip() {
    let dir = temp_dir();
    let material = write_tls_material(dir.path());
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_tls(&material.cert_path, &material.key_path),
    )
    .await
    .expect("start TLS combined");
    assert!(server.http_url.starts_with("https://"));
    assert!(server.ws_url.starts_with("wss://"));

    let https = https_client(&material.ca_pem);
    let health: HealthResponse = https
        .get(format!("{}/healthz", server.http_url))
        .send()
        .await
        .expect("https healthz")
        .error_for_status()
        .expect("https healthz status")
        .json()
        .await
        .expect("healthz json");
    assert_eq!(health.status, "ok");
    assert_eq!(health.role, "combined");

    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-tls", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-tls", Some(ENDPOINT), 120)
        .expect("client token")
        .0;
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops-tls", None, 120)
        .expect("admin token")
        .0;

    let identity = HostIdentity::generate().expect("identity");
    let host = HostAgent::start(
        HostConfig::new(
            server.ws_url.clone(),
            host_token,
            ENDPOINT,
            echo.to_string(),
        )
        .with_identity(identity.clone())
        .with_ca_cert_pem(material.ca_pem.clone()),
    )
    .await
    .expect("start TLS host");

    let dialer = ClientDialer::new(
        ClientConfig::new(server.http_url.clone(), client_token, ENDPOINT)
            .with_host_public_key(identity.public_key_bytes())
            .with_ca_cert_pem(material.ca_pem.clone()),
    )
    .expect("TLS dialer");
    let resolved = dialer.resolve().await.expect("https resolve");
    assert!(resolved.cell_url.starts_with("wss://"));
    let session = dialer.connect_mux().await.expect("wss mux connect");
    let mut stream = session.open_stream().await.expect("open mux stream");
    stream
        .write_all(b"tls-mux-roundtrip")
        .await
        .expect("tls mux write");
    let mut echoed = vec![0_u8; 17];
    stream.read_exact(&mut echoed).await.expect("tls mux read");
    assert_eq!(&echoed, b"tls-mux-roundtrip");

    // Admin revoke over HTTPS also exercises the combined Director's internal
    // HTTPS client when it pushes to the local Cell.
    let revoke: RevokeResponse = https
        .post(format!("{}/v1/admin/revoke", server.http_url))
        .bearer_auth(&admin_token)
        .json(&RevokeRequest {
            endpoint_id: Some(ENDPOINT.to_owned()),
            lease_id: None,
            reason: "tls_e2e_revoke".to_owned(),
        })
        .send()
        .await
        .expect("https revoke")
        .error_for_status()
        .expect("revoke status")
        .json()
        .await
        .expect("revoke json");
    assert!(revoke.revoked);
    assert!(revoke.notified_cells >= 1, "revoke={revoke:?}");
    assert!(revoke.kicked_splices >= 1, "revoke={revoke:?}");

    let mut probe = [0_u8; 8];
    let kicked = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut probe))
        .await
        .expect("kicked stream timeout")
        .expect_err("mux stream should close after revoke");
    assert!(
        kicked.to_string().contains("4001") || kicked.to_string().contains("closed"),
        "unexpected mux close error: {kicked}"
    );

    drop(stream);
    session.close().await;
    host.shutdown().await;
    server.shutdown().await;
}
