#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Pairing, rolling recovery and revocation across two Directors sharing one
//! PostgreSQL database. Ignored unless `FAST_RELAY_TEST_POSTGRES_URL` is set.

mod support;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use relay_proto::{AdminCreatePairInviteRequest, DeviceRole, headers, now_unix_ms};
use serde_json::Value;
use support::*;

const POSTGRES_URL_VAR: &str = "FAST_RELAY_TEST_POSTGRES_URL";
const HOST_KEY: &str = "aa00000000000000000000000000000000000000000000000000000000000001";
static DATABASE_SEQ: AtomicU64 = AtomicU64::new(0);

async fn fresh_database() -> String {
    use sqlx::Connection as _;
    let admin = std::env::var(POSTGRES_URL_VAR).unwrap_or_else(|_| {
        panic!("{POSTGRES_URL_VAR} must point at a PostgreSQL server for the ignored tests")
    });
    let name = format!(
        "fr_pair_{}_{}_{}",
        std::process::id(),
        now_unix_ms(),
        DATABASE_SEQ.fetch_add(1, Ordering::SeqCst)
    );
    let mut connection = sqlx::PgConnection::connect(&admin)
        .await
        .expect("connect to the test server");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut connection)
        .await
        .expect("create the test database");
    connection.close().await.unwrap();
    let (base, _) = admin.rsplit_once('/').expect("admin url names a database");
    format!("{base}/{name}")
}

async fn two_directors(
    fixture: &Fixture,
) -> (relay_core::RunningServer, relay_core::RunningServer) {
    let database_url = fresh_database().await;
    let director = |name: &str| {
        let mut config = fixture.director();
        config.data_dir = fixture.dir.path().join(name);
        config.database_url = Some(database_url.clone());
        config.pair_invite_ttl_secs = 5;
        config.pair_token_ttl_secs = 5;
        config.pair_rotation_interval_ms = 150;
        config.pair_grace_window_ms = 5_000;
        config.pair_resume_ttl_ms = 60_000;
        config
    };
    let a = start(director("pair-director-a")).await;
    let b = start(director("pair-director-b")).await;
    (a, b)
}

async fn json_response(response: reqwest::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {text}"));
    (status, value)
}

async fn create_host_invite(base: &str) -> String {
    let response = admin_post(
        base,
        "/v1/admin/pair/invites",
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Host,
            endpoint_id: ENDPOINT.to_owned(),
            pinned_host_pubkey: None,
            label: Some("pg-host".into()),
            ttl_secs: None,
        },
    )
    .await;
    let (status, body) = json_response(response).await;
    assert_eq!(status, 200, "{body}");
    body["code"].as_str().unwrap().to_owned()
}

async fn redeem(base: &str, code: &str) -> reqwest::Response {
    http()
        .post(format!("{base}/v1/pair/redeem"))
        .json(&serde_json::json!({"code": code, "host_pubkey": HOST_KEY}))
        .send()
        .await
        .unwrap()
}

async fn refresh(base: &str, device_id: &str, resume: &str) -> reqwest::Response {
    http()
        .post(format!("{base}/v1/pair/refresh"))
        .json(&serde_json::json!({"device_id": device_id, "resume": resume}))
        .send()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn two_directors_redeem_once_refresh_concurrently_and_revoke_globally() {
    let fixture = Fixture::new();
    let (a, b) = two_directors(&fixture).await;
    let code = create_host_invite(&a.http_url).await;

    // Racing redemption across both Directors: one device wins, all others get
    // the same invalid_invite refusal, and the invite stays single-use.
    let mut attempts = Vec::new();
    for index in 0..16 {
        let base = if index % 2 == 0 {
            a.http_url.clone()
        } else {
            b.http_url.clone()
        };
        let code = code.clone();
        attempts.push(tokio::spawn(async move {
            json_response(redeem(&base, &code).await).await
        }));
    }
    let mut winner: Option<(String, String)> = None;
    let mut winners = 0;
    for attempt in attempts {
        let (status, body) = attempt.await.unwrap();
        if status == 200 {
            winners += 1;
            winner = Some((
                body["device_id"].as_str().unwrap().to_owned(),
                body["resume"].as_str().unwrap().to_owned(),
            ));
        } else {
            assert_eq!(status, 401, "{body}");
            assert_eq!(body["error"], "invalid_invite");
        }
    }
    assert_eq!(winners, 1);
    let (device_id, first_resume) = winner.expect("one winner");
    for base in [&a.http_url, &b.http_url] {
        let response = http()
            .get(format!("{base}/v1/admin/devices"))
            .header(headers::ADMIN_SECRET, ADMIN_SECRET)
            .send()
            .await
            .unwrap();
        let (status, body) = json_response(response).await;
        assert_eq!(status, 200);
        let devices = body["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["device_id"], device_id);
        assert_eq!(devices[0]["current_ver"], 1);
    }

    // Let the rotation interval pass, then race refreshes with the same key
    // across both Directors. One rotates into grace, the rest recover through
    // the grace key, so every request succeeds with a strictly higher version.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut refreshes = Vec::new();
    for index in 0..12 {
        let base = if index % 2 == 0 {
            a.http_url.clone()
        } else {
            b.http_url.clone()
        };
        let device_id = device_id.clone();
        let resume = first_resume.clone();
        refreshes.push(tokio::spawn(async move {
            json_response(refresh(&base, &device_id, &resume).await).await
        }));
    }
    let mut versions = BTreeSet::new();
    let mut best: Option<(u64, String)> = None;
    for task in refreshes {
        let (status, body) = task.await.unwrap();
        assert_eq!(status, 200, "{body}");
        let ver = body["resume_ver"].as_u64().expect("rotation version");
        let secret = body["resume"].as_str().unwrap().to_owned();
        assert!(versions.insert(ver), "duplicate version {ver}");
        if best.as_ref().is_none_or(|(top, _)| ver > *top) {
            best = Some((ver, secret));
        }
    }
    assert_eq!(versions, (2..=13).collect::<BTreeSet<_>>());
    let (max_ver, max_secret) = best.unwrap();

    // Both Directors agree on the latest version and on the untouched grace slot.
    for base in [&a.http_url, &b.http_url] {
        let response = http()
            .get(format!("{base}/v1/admin/devices"))
            .header(headers::ADMIN_SECRET, ADMIN_SECRET)
            .send()
            .await
            .unwrap();
        let (_, body) = json_response(response).await;
        let device = &body["devices"][0];
        assert_eq!(device["device_id"], device_id);
        assert_eq!(device["current_ver"], max_ver);
        assert_eq!(device["grace_ver"], 1);
        assert!(device["revoked_at_unix_ms"].is_null());
    }

    // Revoke through A; B refuses both keys immediately and keeps the timestamp.
    let revoke = http()
        .post(format!(
            "{}/v1/admin/devices/{device_id}/revoke",
            a.http_url
        ))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    let (status, body) = json_response(revoke).await;
    assert_eq!(status, 200);
    assert_eq!(body["revoked"], true);
    for secret in [&first_resume, &max_secret] {
        let response = refresh(&b.http_url, &device_id, secret).await;
        let (status, body) = json_response(response).await;
        assert_eq!(status, 401, "{body}");
        assert_eq!(body["error"], "invalid_resume");
    }
    let response = http()
        .get(format!("{}/v1/admin/devices", b.http_url))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    let (_, body) = json_response(response).await;
    assert!(body["devices"][0]["revoked_at_unix_ms"].is_u64());
    let again = http()
        .post(format!(
            "{}/v1/admin/devices/{device_id}/revoke",
            b.http_url
        ))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    let (status, body) = json_response(again).await;
    assert_eq!(status, 200);
    assert_eq!(body["revoked"], false);
}
