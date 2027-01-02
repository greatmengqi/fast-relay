#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

#[test]
fn resolve_roundtrip() {
    let request = ResolveRequest {
        endpoint_id: "echo@dev".into(),
    };
    let json = serde_json::to_string(&request).unwrap();
    assert_eq!(json, r#"{"endpoint_id":"echo@dev"}"#);
    assert_eq!(
        serde_json::from_str::<ResolveRequest>(&json).unwrap(),
        request
    );
    request.validate().unwrap();

    let response = ResolveResponse {
        endpoint_id: "echo@dev".into(),
        cell_id: "cell-1".into(),
        cell_url: "ws://127.0.0.1:9101".into(),
        lease_id: "lease_1".into(),
        lease_token: "header.payload.sig".into(),
        expires_at_unix_ms: 1_700_000_000_000,
        epoch: 3,
    };
    let roundtrip: ResolveResponse =
        serde_json::from_str(&serde_json::to_string(&response).unwrap()).unwrap();
    assert_eq!(roundtrip, response);
}

#[test]
fn heartbeat_roundtrip_and_validation() {
    let heartbeat = HeartbeatRequest {
        protocol_version: PROTOCOL_VERSION,
        cell_id: "cell-1".into(),
        advertise_url: "ws://127.0.0.1:9101".into(),
        internal_url: "http://127.0.0.1:9101".into(),
        capacity: 64,
        active_splices: 2,
        endpoints: vec!["echo@dev".into()],
        draining: false,
        cell_incarnation: "inc-1".into(),
        ready: true,
        active_lease_ids: vec!["lease-1".into()],
    };
    let encoded = serde_json::to_vec(&heartbeat).unwrap();
    let decoded: HeartbeatRequest = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded, heartbeat);
    decoded.validate().unwrap();

    let mut bad = heartbeat.clone();
    bad.protocol_version = 99;
    assert!(bad.validate().is_err());

    let response = HeartbeatResponse {
        ok: true,
        draining: true,
        server_time_unix_ms: 42,
        drain_deadline_ms: Some(4200),
    };
    let decoded: HeartbeatResponse =
        serde_json::from_str(&serde_json::to_string(&response).unwrap()).unwrap();
    assert_eq!(decoded, response);
}

#[test]
fn revoke_and_drain_roundtrip() {
    let revoke = RevokeRequest {
        endpoint_id: Some("echo@dev".into()),
        lease_id: None,
        reason: "compromised".into(),
    };
    revoke.validate().unwrap();
    let decoded: RevokeRequest =
        serde_json::from_str(&serde_json::to_string(&revoke).unwrap()).unwrap();
    assert_eq!(decoded, revoke);

    let empty = RevokeRequest {
        endpoint_id: None,
        lease_id: None,
        reason: "x".into(),
    };
    assert!(empty.validate().is_err());

    let drain: DrainRequest = serde_json::from_str(r#"{"deadline_ms":500}"#).unwrap();
    assert_eq!(drain.deadline_ms, Some(500));
    let drain_none: DrainRequest = serde_json::from_str("{}").unwrap();
    assert_eq!(drain_none.deadline_ms, None);

    let push = CellRevokeRequest {
        endpoint_id: None,
        lease_id: Some("lease_1".into()),
        reason: "revoked".into(),
    };
    push.validate().unwrap();
    let decoded: CellRevokeRequest =
        serde_json::from_str(&serde_json::to_string(&push).unwrap()).unwrap();
    assert_eq!(decoded, push);
}

#[test]
fn control_messages_roundtrip() {
    let messages = [
        ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            endpoint_id: "echo@dev".into(),
        },
        ControlMessage::HelloAck {
            protocol_version: PROTOCOL_VERSION,
            cell_id: "cell-1".into(),
            endpoint_id: "echo@dev".into(),
            heartbeat_interval_ms: 10_000,
        },
        ControlMessage::OpenSplice {
            splice_id: "splice_1".into(),
            endpoint_id: "echo@dev".into(),
            lease_id: "lease_1".into(),
            expires_at_unix_ms: 1_700_000_000_000,
        },
        ControlMessage::Revoke {
            endpoint_id: Some("echo@dev".into()),
            lease_id: None,
            reason: "compromised".into(),
        },
        ControlMessage::Error {
            code: "forbidden".into(),
            message: "bad scope".into(),
        },
    ];
    for message in messages {
        let json = serde_json::to_string(&message).unwrap();
        let decoded: ControlMessage = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, message);
    }
    let open = serde_json::to_value(ControlMessage::OpenSplice {
        splice_id: "s".into(),
        endpoint_id: "e".into(),
        lease_id: "l".into(),
        expires_at_unix_ms: 1,
    })
    .unwrap();
    assert_eq!(open["type"], "open_splice");
}

#[test]
fn lease_verify_and_status_roundtrip() {
    let verify = LeaseVerifyRequest {
        lease_id: "lease_1".into(),
        endpoint_id: "echo@dev".into(),
        cell_id: "cell-1".into(),
        route_epoch: Some(1),
    };
    let decoded: LeaseVerifyRequest =
        serde_json::from_str(&serde_json::to_string(&verify).unwrap()).unwrap();
    assert_eq!(decoded, verify);

    let status = AdminStatusResponse {
        role: "director".into(),
        version: "0.1.0".into(),
        server_time_unix_ms: 1,
        cells: vec![CellView {
            cell_id: "cell-1".into(),
            advertise_url: "ws://127.0.0.1:9101".into(),
            internal_url: "http://127.0.0.1:9101".into(),
            capacity: 10,
            active_splices: 1,
            epoch: 1,
            draining: false,
            healthy: true,
            last_heartbeat_unix_ms: 1,
            endpoints: vec!["echo@dev".into()],
            cell_incarnation: "inc-1".into(),
            ready: true,
            drain_deadline_ms: Some(1234),
            active_lease_ids: vec!["lease-1".into()],
        }],
        routes: vec![RouteView {
            endpoint_id: "echo@dev".into(),
            cell_id: "cell-1".into(),
            epoch: 1,
        }],
        active_leases: 1,
        revocations_total: 0,
        leases: vec![LeaseView {
            lease_id: "lease-1".into(),
            endpoint_id: "echo@dev".into(),
            cell_id: "cell-1".into(),
            subject: "client@test".into(),
            epoch: 1,
            issued_at_unix_ms: 1,
            expires_at_unix_ms: 2,
            active_splices: Some(1),
        }],
    };
    let decoded: AdminStatusResponse =
        serde_json::from_str(&serde_json::to_string(&status).unwrap()).unwrap();
    assert_eq!(decoded, status);
}

#[test]
fn validates_ws_urls() {
    validate_ws_url("ws://127.0.0.1:9000").unwrap();
    validate_ws_url("wss://relay.example.com").unwrap();
    assert!(validate_ws_url("http://127.0.0.1:9000").is_err());
    assert!(validate_ws_url("ws://").is_err());
}
