#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

const SECRET: &str = "current-ingress-secret-0123456789abcdef";
const OLD_SECRET: &str = "previous-ingress-secret-0123456789abcde";
const NOW: u64 = 1_800_000_000_000;

fn claim() -> IngressClaim {
    IngressClaim {
        name: "cn-1".into(),
        origin: "https://cn.relay.example".into(),
        client_ip: "198.51.100.7".parse().unwrap(),
    }
}

fn secrets(list: &[&str]) -> Vec<String> {
    list.iter().map(|secret| (*secret).to_owned()).collect()
}

fn verify(header: &str, accepted: &[&str], now: u64) -> Option<IngressClaim> {
    verify_ingress_header(Some(header), &secrets(accepted), now)
}

#[test]
fn a_signed_header_verifies_under_the_current_secret_or_one_being_rotated_out() {
    let header = sign_ingress_header(SECRET, &claim(), NOW);
    assert_eq!(verify(&header, &[SECRET], NOW), Some(claim()));
    assert_eq!(verify(&header, &[OLD_SECRET, SECRET], NOW), Some(claim()));
    let old = sign_ingress_header(OLD_SECRET, &claim(), NOW);
    assert_eq!(verify(&old, &[SECRET, OLD_SECRET], NOW), Some(claim()));

    let v6 = IngressClaim {
        client_ip: "2001:db8::7".parse().unwrap(),
        ..claim()
    };
    assert_eq!(
        verify(&sign_ingress_header(SECRET, &v6, NOW), &[SECRET], NOW),
        Some(v6)
    );
}

#[test]
fn refuses_a_wrong_secret_any_edited_field_skew_past_the_window_and_junk() {
    let header = sign_ingress_header(SECRET, &claim(), NOW);
    assert_eq!(verify(&header, &[OLD_SECRET], NOW), None);
    assert_eq!(verify(&header, &[], NOW), None);
    assert_eq!(
        verify(
            &header.replace("198.51.100.7", "198.51.100.8"),
            &[SECRET],
            NOW
        ),
        None
    );
    assert_eq!(
        verify(
            &header.replace("https://cn.", "https://xx."),
            &[SECRET],
            NOW
        ),
        None
    );
    assert_eq!(
        verify(&header.replace("cn-1", "cn-2"), &[SECRET], NOW),
        None
    );
    assert_eq!(verify(&header, &[SECRET], NOW + 121_000), None);
    assert_eq!(verify(&header, &[SECRET], NOW - 121_000), None);
    assert_eq!(verify(&header, &[SECRET], NOW + 119_000), Some(claim()));
    assert_eq!(verify(&header, &[SECRET], NOW - 119_000), Some(claim()));

    let mut truncated = header.clone();
    truncated.pop();
    for junk in [
        "",
        "v1",
        &format!("{header} extra"),
        &header.replace("v1", "v2"),
        &truncated,
        &header.replace(' ', "  "),
    ] {
        assert_eq!(verify(junk, &[SECRET], NOW), None, "{junk:?}");
    }
    assert_eq!(verify_ingress_header(None, &secrets(&[SECRET]), NOW), None);
}

#[test]
fn a_correctly_signed_header_with_a_field_outside_its_grammar_is_still_refused() {
    let signed = |claim: &IngressClaim| sign_ingress_header(SECRET, claim, NOW);
    let bad_origins = [
        "https://cn.relay.example/x",
        "https://",
        "ftp://cn.relay.example",
        "https://user@cn.relay.example",
        "https://a?b",
    ];
    for origin in bad_origins {
        let header = signed(&IngressClaim {
            origin: origin.into(),
            ..claim()
        });
        assert_eq!(verify(&header, &[SECRET], NOW), None, "{origin}");
    }
    for name in ["", "CN-1", "cn_1", &"a".repeat(33)] {
        let header = signed(&IngressClaim {
            name: name.into(),
            ..claim()
        });
        assert_eq!(verify(&header, &[SECRET], NOW), None, "{name:?}");
    }
    // The timestamp is digits only: no sign, no padding that a parser might accept.
    let header = signed(&claim());
    let seconds = (NOW / 1_000).to_string();
    for edited in [
        format!("+{seconds}"),
        format!("0000{seconds}"),
        format!("{seconds}.0"),
    ] {
        assert_eq!(
            verify(&header.replace(&seconds, &edited), &[SECRET], NOW),
            None,
            "{edited}"
        );
    }
}
