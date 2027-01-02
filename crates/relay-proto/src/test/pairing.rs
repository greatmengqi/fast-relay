#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;

fn pubkey() -> String {
    "AB".repeat(32)
}

#[test]
fn role_round_trips_and_unknown_values_fail() {
    for role in [DeviceRole::Host, DeviceRole::Client] {
        assert_eq!(DeviceRole::parse(role.as_str()), Some(role));
    }
    assert_eq!(DeviceRole::parse("operator"), None);
}

#[test]
fn normalizes_pubkeys_to_lowercase() {
    let normalized = normalize_host_pubkey(&pubkey()).unwrap();
    assert_eq!(normalized, "ab".repeat(32));
    assert!(normalize_host_pubkey("ab").is_err());
    assert!(normalize_host_pubkey(&"zz".repeat(32)).is_err());
}

#[test]
fn redeem_request_validates_code_and_pubkey() {
    let ok = PairRedeemRequest {
        code: "code-1".into(),
        host_pubkey: Some(pubkey()),
    };
    ok.validate().unwrap();
    assert!(
        PairRedeemRequest {
            code: String::new(),
            host_pubkey: None,
        }
        .validate()
        .is_err()
    );
    assert!(
        PairRedeemRequest {
            code: "a b".into(),
            host_pubkey: None,
        }
        .validate()
        .is_err()
    );
    assert!(
        PairRedeemRequest {
            code: "code".into(),
            host_pubkey: Some("00".into()),
        }
        .validate()
        .is_err()
    );
}

#[test]
fn refresh_request_validates_device_id_and_secret() {
    PairRefreshRequest {
        device_id: "dev_1".into(),
        resume: "resume_secret".into(),
    }
    .validate()
    .unwrap();
    assert!(
        PairRefreshRequest {
            device_id: "bad id".into(),
            resume: "secret".into(),
        }
        .validate()
        .is_err()
    );
    assert!(
        PairRefreshRequest {
            device_id: "dev_1".into(),
            resume: "has\nnewline".into(),
        }
        .validate()
        .is_err()
    );
}

#[test]
fn admin_invite_validation_enforces_host_pin_rules() {
    let client = AdminCreatePairInviteRequest {
        role: DeviceRole::Client,
        endpoint_id: "ep-1".into(),
        pinned_host_pubkey: Some(pubkey()),
        label: Some("laptop".into()),
        ttl_secs: None,
    };
    client.validate().unwrap();
    let host_with_pin = AdminCreatePairInviteRequest {
        role: DeviceRole::Host,
        pinned_host_pubkey: Some(pubkey()),
        ..client.clone()
    };
    assert!(host_with_pin.validate().is_err());
    let bad_label = AdminCreatePairInviteRequest {
        label: Some("bad\nlabel".into()),
        ttl_secs: None,
        ..client
    };
    assert!(bad_label.validate().is_err());
    let with_ttl = AdminCreatePairInviteRequest {
        role: DeviceRole::Host,
        endpoint_id: "ep-1".into(),
        pinned_host_pubkey: None,
        label: None,
        ttl_secs: Some(60),
    };
    with_ttl.validate().unwrap();
    for ttl_secs in [0, 86_401] {
        let bad_ttl = AdminCreatePairInviteRequest {
            ttl_secs: Some(ttl_secs),
            ..with_ttl.clone()
        };
        assert!(bad_ttl.validate().is_err());
    }
    assert!(
        HostCreatePairInviteRequest {
            endpoint_id: "ep-1".into(),
            label: None,
        }
        .validate()
        .is_ok()
    );
}

#[test]
fn unknown_json_fields_are_rejected() {
    let json = r#"{"code":"c","host_pubkey":null,"extra":1}"#;
    assert!(serde_json::from_str::<PairRedeemRequest>(json).is_err());
}
