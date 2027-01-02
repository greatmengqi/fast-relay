#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

fn claims(scope: TokenScope) -> CapabilityClaims {
    CapabilityClaims {
        iss: TOKEN_ISSUER.to_owned(),
        sub: "host-1".to_owned(),
        iat: 100,
        exp: 200,
        jti: "jti-1".to_owned(),
        scope,
    }
}

#[test]
fn every_scope_round_trips_with_its_bindings() {
    for scope in [
        TokenScope::ClientConnect {
            endpoint: "e".into(),
        },
        TokenScope::HostBase {
            endpoint: "e".into(),
        },
        TokenScope::HostAssigned {
            endpoint: "e".into(),
            cell_id: "c".into(),
            route_epoch: 7,
        },
        TokenScope::DialerLease {
            lease_id: "l".into(),
            endpoint: "e".into(),
            cell_id: "c".into(),
            route_epoch: 7,
        },
        TokenScope::Admin,
    ] {
        let json = serde_json::to_string(&claims(scope.clone())).unwrap();
        let parsed: CapabilityClaims = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.scope, scope);
    }
}

#[test]
fn an_assigned_ticket_is_a_distinct_wire_kind_from_a_base_credential() {
    let ticket = TokenScope::HostAssigned {
        endpoint: "e".into(),
        cell_id: "c".into(),
        route_epoch: 1,
    };
    let json = serde_json::to_value(&ticket).unwrap();
    assert_eq!(json["kind"], "host_assigned");
    assert_eq!(ticket.kind(), ScopeKind::HostAssigned);
    assert_ne!(ticket.kind(), ScopeKind::HostBase);
    // A ticket stripped of its Cell binding is not a ticket at all.
    let stripped = serde_json::json!({ "kind": "host_assigned", "endpoint": "e" });
    assert!(serde_json::from_value::<TokenScope>(stripped).is_err());
}

#[test]
fn only_admin_has_no_endpoint() {
    assert_eq!(TokenScope::Admin.endpoint(), None);
    assert_eq!(
        TokenScope::HostBase {
            endpoint: "e".into()
        }
        .endpoint(),
        Some("e")
    );
}

#[test]
fn expiry_is_inclusive_of_the_exp_second() {
    let claims = claims(TokenScope::Admin);
    assert!(!claims.is_expired_at(199_999));
    assert!(claims.is_expired_at(200_000));
    assert_eq!(claims.expires_at_unix_ms(), 200_000);
}

#[test]
fn a_holder_can_read_its_own_token_but_not_a_malformed_one() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let expected = claims(TokenScope::HostAssigned {
        endpoint: "ep-1".into(),
        cell_id: "cell-1".into(),
        route_epoch: 7,
    });
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&expected).unwrap());
    assert_eq!(
        CapabilityClaims::peek_unverified(&format!("h.{payload}.s")),
        Some(expected)
    );

    for malformed in [
        "",
        "h.s",
        &format!("h.{payload}"),
        &format!("h.{payload}.s.extra"),
        "h.!!.s",
        "h.e30.s",
    ] {
        assert_eq!(
            CapabilityClaims::peek_unverified(malformed),
            None,
            "{malformed}"
        );
    }
}
