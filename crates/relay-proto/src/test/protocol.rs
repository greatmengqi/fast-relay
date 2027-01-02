#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use crate::seat::{SeatChange, SeatChangeKind, SeatView};
use pretty_assertions::assert_eq;

fn seat(endpoint: &str) -> SeatView {
    SeatView {
        endpoint_id: endpoint.to_owned(),
        route_epoch: Some(3),
        generation: 1,
        state: SeatState::Active,
        joined_at_unix_ms: 10,
        host_public_key: "00".repeat(32),
    }
}

fn heartbeat() -> HeartbeatRequest {
    HeartbeatRequest {
        protocol_version: PROTOCOL_VERSION,
        cell_id: "cell-1".into(),
        advertise_url: "ws://127.0.0.1:9101".into(),
        internal_url: "http://127.0.0.1:9101".into(),
        capacity: 1024,
        max_hosts: 100,
        active_splices: 0,
        ready: true,
        seats: SeatFeed {
            incarnation: "inc-1".into(),
            seq: 0,
            full: Some(vec![seat("a@x")]),
            changes: vec![],
        },
        active_leases: vec![],
    }
}

#[test]
fn assign_and_resolve_requests_are_strict_and_default_to_no_reconnect() {
    let request: AssignRequest = serde_json::from_str(r#"{"endpoint_id":"a@x"}"#).unwrap();
    assert!(!request.reconnect);
    assert!(serde_json::from_str::<AssignRequest>(r#"{"endpoint_id":"a","cell_id":"c"}"#).is_err());
    assert!(serde_json::from_str::<ResolveRequest>(r#"{"endpoint_id":"a","x":1}"#).is_err());
    assert!(
        AssignRequest {
            endpoint_id: "bad id".into(),
            reconnect: false
        }
        .validate()
        .is_err()
    );
}

#[test]
fn assign_response_carries_the_contract_keys_only() {
    let response = AssignResponse {
        endpoint_id: "a@x".into(),
        cell_id: "cell-1".into(),
        cell_ws_url: "ws://127.0.0.1:1".into(),
        route_epoch: 1,
        token: "t".into(),
        expires_at_unix_ms: 5,
    };
    let value = serde_json::to_value(&response).unwrap();
    let mut keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "cell_id",
            "cell_ws_url",
            "endpoint_id",
            "expires_at_unix_ms",
            "route_epoch",
            "token"
        ]
    );
}

#[test]
fn heartbeat_validation_covers_version_ids_urls_capacity_and_bounds() {
    heartbeat().validate().unwrap();
    let invalid: [fn(&mut HeartbeatRequest); 8] = [
        |hb| hb.protocol_version = PROTOCOL_VERSION + 1,
        |hb| hb.cell_id = "bad cell".into(),
        |hb| hb.advertise_url = "http://x".into(),
        |hb| hb.internal_url = "ws://x".into(),
        |hb| hb.capacity = 0,
        |hb| hb.max_hosts = 0,
        |hb| hb.seats.full = Some(vec![seat("bad endpoint")]),
        |hb| {
            hb.active_leases = (0..=MAX_HEARTBEAT_ACTIVE_LEASES)
                .map(|i| ActiveLease {
                    lease_id: format!("l{i}"),
                    endpoint_id: "a@x".into(),
                    issued_at_unix_ms: 0,
                })
                .collect();
        },
    ];
    for mutate in invalid {
        let mut hb = heartbeat();
        mutate(&mut hb);
        assert!(hb.validate().is_err());
    }
    let mut oversized = heartbeat();
    oversized.seats.full = None;
    oversized.seats.changes = (0..=MAX_SEAT_FEED_ENTRIES as u64)
        .map(|seq| SeatChange {
            seq,
            kind: SeatChangeKind::Join,
            seat: seat("a@x"),
            close_code: None,
        })
        .collect();
    assert!(oversized.validate().is_err());
}

#[test]
fn revoke_requests_need_a_target() {
    let none = RevokeRequest {
        endpoint_id: None,
        lease_id: None,
        reason: "r".into(),
    };
    assert!(none.validate().is_err());
    let parsed: RevokeRequest = serde_json::from_str(r#"{"endpoint_id":"a@x"}"#).unwrap();
    assert_eq!(parsed.reason, "operator_requested");
    parsed.validate().unwrap();
    let push = CellRevokeRequest {
        endpoint_id: None,
        lease_id: Some("bad id".into()),
        reason: "r".into(),
    };
    assert!(push.validate().is_err());
}

#[test]
fn a_drain_push_states_the_whole_decision_and_which_one_it_is() {
    let drain: CellDrainRequest =
        serde_json::from_str(r#"{"draining":true,"deadline_unix_ms":5000,"generation":3}"#)
            .unwrap();
    assert_eq!(
        (drain.draining, drain.deadline_unix_ms, drain.generation),
        (true, Some(5_000), 3)
    );
    let lift: CellDrainRequest =
        serde_json::from_str(r#"{"draining":false,"generation":4}"#).unwrap();
    assert_eq!(
        (lift.draining, lift.deadline_unix_ms, lift.generation),
        (false, None, 4)
    );
    // A decision that does not say which one it is cannot be ordered against the others.
    for incomplete in [
        "{}",
        r#"{"draining":false}"#,
        r#"{"generation":4}"#,
        r#"{"draining":true,"generation":-1}"#,
        r#"{"draining":true,"generation":4,"extra":1}"#,
    ] {
        assert!(
            serde_json::from_str::<CellDrainRequest>(incomplete).is_err(),
            "{incomplete}"
        );
    }
    // A heartbeat answer carries the same ordering information.
    let answer = r#"{"ok":true,"draining":true,"server_time_unix_ms":1}"#;
    assert!(serde_json::from_str::<HeartbeatResponse>(answer).is_err());
}

#[test]
fn control_messages_round_trip_and_tag_by_type() {
    let open = ControlMessage::OpenSplice {
        splice_id: "splice_1".into(),
        endpoint_id: "a@x".into(),
        lease_id: "lease_1".into(),
        expires_at_unix_ms: 9,
        conn_ticket: ConnTicket::generate(),
        generation: 4,
    };
    let json = serde_json::to_string(&open).unwrap();
    assert!(json.contains(r#""type":"open_splice""#));
    assert_eq!(serde_json::from_str::<ControlMessage>(&json).unwrap(), open);
    let hello: ControlMessage = serde_json::from_str(
        r#"{"type":"hello","protocol_version":2,"endpoint_id":"a@x","host_public_key":"00"}"#,
    )
    .unwrap();
    assert!(matches!(
        hello,
        ControlMessage::Hello {
            previous_generation: None,
            ..
        }
    ));
    assert!(serde_json::from_str::<ControlMessage>(r#"{"type":"unknown"}"#).is_err());
}

#[test]
fn storage_encodings_round_trip() {
    for kind in [LeaseKind::Splice, LeaseKind::HostAssign] {
        assert_eq!(LeaseKind::parse(kind.as_str()), Some(kind));
    }
    for state in [
        CellAdmissionState::General,
        CellAdmissionState::ExistingOnly,
        CellAdmissionState::MigrationOnly,
    ] {
        assert_eq!(CellAdmissionState::parse(state.as_str()), Some(state));
    }
    for state in [SeatState::Active, SeatState::DrainOnly] {
        assert_eq!(SeatState::parse(state.as_str()), Some(state));
    }
    assert_eq!(LeaseKind::parse("other"), None);
}

#[test]
fn base_urls_need_the_right_scheme_and_a_plain_host() {
    validate_ws_url("ws://127.0.0.1:9000").unwrap();
    validate_ws_url("wss://cell.example.test/base").unwrap();
    validate_http_url("https://director.example.test").unwrap();
    for bad in [
        "http://x",
        "ws://",
        "ws:///path",
        "ws://user@host",
        "ws://a b",
        "cell.example",
    ] {
        assert!(validate_ws_url(bad).is_err(), "{bad:?}");
    }
    assert!(validate_http_url("ws://x").is_err());
}
