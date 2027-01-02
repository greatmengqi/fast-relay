#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Pairing and rolling-resume store tests, including a randomized conformance
//! walk against `spec/tla/DevicePairingAndRollingResume.tla`.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use relay_proto::DeviceRole;
use relay_store::{
    PairedDeviceRecord, PairingError, PairingInviteInput, RedeemInput, RefreshInput, RefreshKind,
    RelayStore, StoreError, hash_secret,
};
use support::*;

const ROTATION_MS: u64 = 500;
const GRACE_MS: u64 = 3_000;
const RESUME_TTL_MS: u64 = 10_000;
const INVITE_TTL_MS: u64 = 2_000;
const HOST_KEY_A: &str = "aa00000000000000000000000000000000000000000000000000000000000001";
const HOST_KEY_B: &str = "bb00000000000000000000000000000000000000000000000000000000000002";
const HOST_KEY_C: &str = "cc00000000000000000000000000000000000000000000000000000000000003";

macro_rules! backends {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                super::$name(super::open(super::Backend::Sqlite).await).await;
            })*
        }
        mod postgres {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            #[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
            async fn $name() {
                super::$name(super::open(super::Backend::Postgres).await).await;
            })*
        }
    };
}

backends!(
    one_time_invites_pin_hosts_and_roll_resume_keys,
    host_pin_conflict_and_client_mismatch_leave_invites_unused,
    concurrent_redeem_accepts_one_device,
    retired_and_expired_keys_fail_without_mutation,
    revocation_dominates_refresh,
);

const WALK_SEEDS: [u64; 4] = [1, 0x5eed, 0xfa57_4e1a, 0x0123_4567_89ab_cdef];

macro_rules! seeded_walks {
    ($($name:ident),* $(,)?) => {
        mod sqlite_walk {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                for seed in super::WALK_SEEDS {
                    super::$name(super::open(super::Backend::Sqlite).await, seed).await;
                }
            })*
        }
        mod postgres_walk {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            #[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
            async fn $name() {
                for seed in super::WALK_SEEDS {
                    super::$name(super::open(super::Backend::Postgres).await, seed).await;
                }
            })*
        }
    };
}

seeded_walks!(randomized_walk_keeps_tla_invariants);

fn invite(
    invite_id: &str,
    code: &str,
    role: DeviceRole,
    endpoint: &str,
    pinned_pubkey: Option<&str>,
    now_ms: u64,
) -> PairingInviteInput {
    PairingInviteInput {
        invite_id: invite_id.to_owned(),
        code: code.to_owned(),
        role,
        endpoint_id: endpoint.to_owned(),
        pinned_pubkey: pinned_pubkey.map(str::to_owned),
        label: Some(format!("{invite_id}-label")),
        now_ms,
        ttl_ms: INVITE_TTL_MS,
    }
}

fn redeem_input(
    code: &str,
    device_id: &str,
    host_pubkey: Option<&str>,
    resume_secret: &str,
    now_ms: u64,
) -> RedeemInput {
    RedeemInput {
        code: code.to_owned(),
        device_id: device_id.to_owned(),
        host_pubkey: host_pubkey.map(str::to_owned),
        resume_secret: resume_secret.to_owned(),
        now_ms,
        resume_ttl_ms: RESUME_TTL_MS,
    }
}

fn refresh_input(
    device_id: &str,
    presented_secret: &str,
    candidate_secret: &str,
    now_ms: u64,
) -> RefreshInput {
    RefreshInput {
        device_id: device_id.to_owned(),
        presented_secret: presented_secret.to_owned(),
        candidate_secret: candidate_secret.to_owned(),
        now_ms,
        rotation_interval_ms: ROTATION_MS,
        grace_window_ms: GRACE_MS,
        resume_ttl_ms: RESUME_TTL_MS,
    }
}

fn pairing_error<T: std::fmt::Debug>(result: Result<T, StoreError>) -> PairingError {
    match result {
        Err(StoreError::Pairing(error)) => error,
        other => panic!("expected pairing error, got {other:?}"),
    }
}

async fn one_time_invites_pin_hosts_and_roll_resume_keys(test: TestStore) {
    let store = &*test.store;
    let now = 10_000;
    store
        .create_pairing_invite(&invite(
            "inv-host",
            "code-host",
            DeviceRole::Host,
            "ep-1",
            None,
            now,
        ))
        .await
        .unwrap();
    let host_invite = store.list_pairing_invites().await.unwrap();
    assert_eq!(host_invite.len(), 1);
    assert_eq!(host_invite[0].code_hash, hash_secret("code-host"));
    assert_ne!(host_invite[0].code_hash, "code-host");

    let missing_pubkey = pairing_error(
        store
            .redeem_pairing_invite(&redeem_input(
                "code-host",
                "dev-host",
                None,
                "resume-host-1",
                now + 1,
            ))
            .await,
    );
    assert_eq!(
        missing_pubkey,
        PairingError::InvalidRequest("host invite requires host_pubkey".into())
    );
    assert!(
        store
            .list_pairing_invites()
            .await
            .unwrap()
            .iter()
            .all(|invite| invite.used_at_ms.is_none()),
        "a refused host redeem must leave the invite unused"
    );

    let host = store
        .redeem_pairing_invite(&redeem_input(
            "code-host",
            "dev-host",
            Some(HOST_KEY_A),
            "resume-host-1",
            now + 2,
        ))
        .await
        .unwrap();
    assert_eq!(host.current_ver, 1);
    assert_eq!(host.current_key_hash, hash_secret("resume-host-1"));
    assert_ne!(host.current_key_hash, "resume-host-1");
    assert_eq!(host.grace_ver, 0);
    assert_eq!(host.revoked_at_ms, None);
    assert_eq!(
        store
            .get_endpoint_host_pin("ep-1")
            .await
            .unwrap()
            .as_deref(),
        Some(HOST_KEY_A)
    );

    let reused = pairing_error(
        store
            .redeem_pairing_invite(&redeem_input(
                "code-host",
                "dev-host-2",
                Some(HOST_KEY_A),
                "resume-host-2",
                now + 3,
            ))
            .await,
    );
    assert_eq!(reused, PairingError::InviteUnavailable);

    store
        .create_pairing_invite(&invite(
            "inv-client",
            "code-client",
            DeviceRole::Client,
            "ep-1",
            Some(HOST_KEY_A),
            now + 4,
        ))
        .await
        .unwrap();
    let client = store
        .redeem_pairing_invite(&redeem_input(
            "code-client",
            "dev-client",
            Some(HOST_KEY_A),
            "resume-client-1",
            now + 5,
        ))
        .await
        .unwrap();
    assert_eq!(client.role, DeviceRole::Client);
    assert_eq!(client.pinned_host_pubkey.as_deref(), Some(HOST_KEY_A));
    assert_eq!(client.current_key_hash, hash_secret("resume-client-1"));

    // No rotation before the interval: token-only refresh keeps key and version.
    let token_only = store
        .refresh_pairing(&refresh_input(
            "dev-host",
            "resume-host-1",
            "resume-host-2",
            now + 2 + ROTATION_MS - 1,
        ))
        .await
        .unwrap();
    assert_eq!(token_only.kind, RefreshKind::TokenOnly);
    assert_eq!(token_only.resume_ver, None);
    assert_eq!(token_only.device.current_ver, 1);
    assert_eq!(
        token_only.device.current_key_hash,
        hash_secret("resume-host-1")
    );
    assert_eq!(token_only.device.last_seen_at_ms, now + 2 + ROTATION_MS - 1);
    assert_eq!(
        token_only.device.last_rotated_at_ms,
        now + 2,
        "token-only refresh does not move the rotation clock"
    );

    // Scheduled rotation: old current moves to grace, version increments.
    let rotate_at = now + 2 + ROTATION_MS;
    let rotated = store
        .refresh_pairing(&refresh_input(
            "dev-host",
            "resume-host-1",
            "resume-host-2",
            rotate_at,
        ))
        .await
        .unwrap();
    assert_eq!(rotated.kind, RefreshKind::Rotated);
    assert_eq!(rotated.resume_ver, Some(2));
    assert_eq!(rotated.device.current_ver, 2);
    assert_eq!(
        rotated.device.current_key_hash,
        hash_secret("resume-host-2")
    );
    assert_eq!(rotated.device.current_exp_ms, rotate_at + RESUME_TTL_MS);
    assert_eq!(rotated.device.grace_ver, 1);
    assert_eq!(
        rotated.device.grace_key_hash.as_deref(),
        Some(hash_secret("resume-host-1").as_str())
    );
    assert_eq!(rotated.device.grace_exp_ms, rotate_at + GRACE_MS);
    assert_eq!(rotated.device.last_rotated_at_ms, rotate_at);

    // Recovery on the grace key installs a new current without touching grace.
    let grace_before = (
        rotated.device.grace_ver,
        rotated.device.grace_key_hash.clone(),
        rotated.device.grace_exp_ms,
    );
    let recovered = store
        .refresh_pairing(&refresh_input(
            "dev-host",
            "resume-host-1",
            "resume-host-3",
            rotate_at + 10,
        ))
        .await
        .unwrap();
    assert_eq!(recovered.kind, RefreshKind::Recovered);
    assert_eq!(recovered.resume_ver, Some(3));
    assert_eq!(recovered.device.current_ver, 3);
    assert_eq!(
        recovered.device.current_key_hash,
        hash_secret("resume-host-3")
    );
    assert_eq!(
        (
            recovered.device.grace_ver,
            recovered.device.grace_key_hash.clone(),
            recovered.device.grace_exp_ms,
        ),
        grace_before
    );
    assert_eq!(
        recovered.device.current_exp_ms,
        rotate_at + 10 + RESUME_TTL_MS
    );

    // Recovery is not rate-limited by the rotation interval.
    let recovered_again = store
        .refresh_pairing(&refresh_input(
            "dev-host",
            "resume-host-1",
            "resume-host-4",
            rotate_at + 20,
        ))
        .await
        .unwrap();
    assert_eq!(recovered_again.kind, RefreshKind::Recovered);
    assert_eq!(recovered_again.device.current_ver, 4);
    assert_eq!(recovered_again.device.grace_ver, 1);
    assert_eq!(recovered_again.device.grace_exp_ms, rotate_at + GRACE_MS);

    // Expired invite is refused and stays unused.
    store
        .create_pairing_invite(&invite(
            "inv-expired",
            "code-expired",
            DeviceRole::Host,
            "ep-2",
            None,
            now,
        ))
        .await
        .unwrap();
    let expired = pairing_error(
        store
            .redeem_pairing_invite(&redeem_input(
                "code-expired",
                "dev-late",
                Some(HOST_KEY_B),
                "resume-late",
                now + INVITE_TTL_MS,
            ))
            .await,
    );
    assert_eq!(expired, PairingError::InviteUnavailable);
    let expired_invite = store
        .list_pairing_invites()
        .await
        .unwrap()
        .into_iter()
        .find(|record| record.invite_id == "inv-expired")
        .unwrap();
    assert_eq!(expired_invite.used_at_ms, None);
    assert_eq!(store.get_paired_device("dev-late").await.unwrap(), None);
}

async fn host_pin_conflict_and_client_mismatch_leave_invites_unused(test: TestStore) {
    let store = &*test.store;
    let now = 20_000;
    for (id, code) in [("inv-a", "code-a"), ("inv-b", "code-b")] {
        store
            .create_pairing_invite(&invite(id, code, DeviceRole::Host, "ep-pin", None, now))
            .await
            .unwrap();
    }
    store
        .redeem_pairing_invite(&redeem_input(
            "code-a",
            "dev-a",
            Some(HOST_KEY_A),
            "resume-a",
            now + 1,
        ))
        .await
        .unwrap();
    let conflict = pairing_error(
        store
            .redeem_pairing_invite(&redeem_input(
                "code-b",
                "dev-b",
                Some(HOST_KEY_B),
                "resume-b",
                now + 2,
            ))
            .await,
    );
    assert_eq!(conflict, PairingError::HostPubkeyConflict);
    assert_eq!(
        store
            .get_endpoint_host_pin("ep-pin")
            .await
            .unwrap()
            .as_deref(),
        Some(HOST_KEY_A)
    );
    assert_eq!(store.get_paired_device("dev-b").await.unwrap(), None);
    let invite_b = store
        .list_pairing_invites()
        .await
        .unwrap()
        .into_iter()
        .find(|record| record.invite_id == "inv-b")
        .unwrap();
    assert_eq!(
        invite_b.used_at_ms, None,
        "conflict must roll back invite use"
    );

    // The rolled-back invite is still usable once the host key matches.
    let redeemed = store
        .redeem_pairing_invite(&redeem_input(
            "code-b",
            "dev-b",
            Some(HOST_KEY_A),
            "resume-b",
            now + 3,
        ))
        .await
        .unwrap();
    assert_eq!(redeemed.pinned_host_pubkey.as_deref(), Some(HOST_KEY_A));

    // A client invite whose pinned key differs from the endpoint pin is refused
    // and stays unused.
    store
        .create_pairing_invite(&invite(
            "inv-client-bad",
            "code-client-bad",
            DeviceRole::Client,
            "ep-pin",
            Some(HOST_KEY_B),
            now + 4,
        ))
        .await
        .unwrap();
    let mismatch = pairing_error(
        store
            .redeem_pairing_invite(&redeem_input(
                "code-client-bad",
                "dev-client-bad",
                None,
                "resume-client-bad",
                now + 5,
            ))
            .await,
    );
    assert_eq!(mismatch, PairingError::HostPubkeyMismatch);
    assert_eq!(
        store.get_paired_device("dev-client-bad").await.unwrap(),
        None
    );
    let bad_invite = store
        .list_pairing_invites()
        .await
        .unwrap()
        .into_iter()
        .find(|record| record.invite_id == "inv-client-bad")
        .unwrap();
    assert_eq!(bad_invite.used_at_ms, None);

    // Correct pin succeeds.
    store
        .create_pairing_invite(&invite(
            "inv-client-ok",
            "code-client-ok",
            DeviceRole::Client,
            "ep-pin",
            Some(HOST_KEY_A),
            now + 6,
        ))
        .await
        .unwrap();
    let client = store
        .redeem_pairing_invite(&redeem_input(
            "code-client-ok",
            "dev-client-ok",
            None,
            "resume-client-ok",
            now + 7,
        ))
        .await
        .unwrap();
    assert_eq!(client.pinned_host_pubkey.as_deref(), Some(HOST_KEY_A));
}

async fn concurrent_redeem_accepts_one_device(test: TestStore) {
    let store: Arc<dyn RelayStore> = test.store.clone();
    let now = 30_000;
    store
        .create_pairing_invite(&invite(
            "inv-race",
            "code-race",
            DeviceRole::Host,
            "ep-race",
            None,
            now,
        ))
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for index in 0..8_u64 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            store
                .redeem_pairing_invite(&redeem_input(
                    "code-race",
                    &format!("dev-race-{index}"),
                    Some(HOST_KEY_A),
                    &format!("resume-race-{index}"),
                    now + 1 + index,
                ))
                .await
        }));
    }
    let mut winners = 0;
    let mut refusals = 0;
    for task in tasks {
        match task.await.unwrap() {
            Ok(device) => {
                winners += 1;
                assert!(device.device_id.starts_with("dev-race-"));
                assert!(
                    store
                        .get_paired_device(&device.device_id)
                        .await
                        .unwrap()
                        .is_some()
                );
            }
            Err(StoreError::Pairing(PairingError::InviteUnavailable)) => refusals += 1,
            other => panic!("unexpected concurrent redeem result: {other:?}"),
        }
    }
    assert_eq!(winners, 1);
    assert_eq!(refusals, 7);
    let devices = store.list_paired_devices().await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].current_ver, 1);
}

async fn retired_and_expired_keys_fail_without_mutation(test: TestStore) {
    let store = &*test.store;
    let now = 40_000;
    store
        .create_pairing_invite(&invite(
            "inv-retire",
            "code-retire",
            DeviceRole::Host,
            "ep-retire",
            None,
            now,
        ))
        .await
        .unwrap();
    let _ = store
        .redeem_pairing_invite(&redeem_input(
            "code-retire",
            "dev-retire",
            Some(HOST_KEY_A),
            "resume-v1",
            now,
        ))
        .await
        .unwrap();
    // Rotate twice to retire v1 (grace) and replace it with v3.
    let _ = store
        .refresh_pairing(&refresh_input(
            "dev-retire",
            "resume-v1",
            "resume-v2",
            now + ROTATION_MS,
        ))
        .await
        .unwrap();
    let second_at = now + 2 * ROTATION_MS;
    let second = store
        .refresh_pairing(&refresh_input(
            "dev-retire",
            "resume-v2",
            "resume-v3",
            second_at,
        ))
        .await
        .unwrap();
    let device = second.device;
    assert_eq!(device.current_ver, 3);
    assert_eq!(device.grace_ver, 2);
    assert_eq!(
        store
            .get_endpoint_host_pin("ep-retire")
            .await
            .unwrap()
            .as_deref(),
        Some(HOST_KEY_A)
    );

    // Strategy A: v1 is retired and older than grace; rejected with 401-level
    // Unauthorized, and the row including revocation stays untouched.
    let before = device.clone();
    let retired = pairing_error(
        store
            .refresh_pairing(&refresh_input(
                "dev-retire",
                "resume-v1",
                "resume-x",
                second_at + 10,
            ))
            .await,
    );
    assert_eq!(retired, PairingError::Unauthorized);
    assert_eq!(
        store.get_paired_device("dev-retire").await.unwrap(),
        Some(before.clone())
    );

    // Grace key accepted only while grace_exp has not passed.
    let grace_at = second_at + 10;
    let recovered = store
        .refresh_pairing(&refresh_input(
            "dev-retire",
            "resume-v2",
            "resume-v4",
            grace_at,
        ))
        .await
        .unwrap();
    assert_eq!(recovered.kind, RefreshKind::Recovered);
    assert_eq!(
        recovered.device.grace_ver, 2,
        "grace slot is not overwritten"
    );
    assert_eq!(recovered.device.grace_exp_ms, second_at + GRACE_MS);
    let before_expired = recovered.device.clone();
    let after_grace = second_at + GRACE_MS;
    let expired = pairing_error(
        store
            .refresh_pairing(&refresh_input(
                "dev-retire",
                "resume-v2",
                "resume-x",
                after_grace,
            ))
            .await,
    );
    assert_eq!(expired, PairingError::Unauthorized);
    assert_eq!(
        store.get_paired_device("dev-retire").await.unwrap(),
        Some(before_expired)
    );

    // Unknown device gets the same refusal and creates no row.
    let unknown = pairing_error(
        store
            .refresh_pairing(&refresh_input(
                "dev-missing",
                "resume-v4",
                "resume-x",
                after_grace,
            ))
            .await,
    );
    assert_eq!(unknown, PairingError::Unauthorized);
    assert_eq!(store.get_paired_device("dev-missing").await.unwrap(), None);
}

async fn revocation_dominates_refresh(test: TestStore) {
    let store = &*test.store;
    let now = 50_000;
    store
        .create_pairing_invite(&invite(
            "inv-revoke",
            "code-revoke",
            DeviceRole::Client,
            "ep-revoke",
            Some(HOST_KEY_C),
            now,
        ))
        .await
        .unwrap();
    store
        .create_pairing_invite(&invite(
            "inv-host-r",
            "code-host-r",
            DeviceRole::Host,
            "ep-revoke",
            None,
            now,
        ))
        .await
        .unwrap();
    store
        .redeem_pairing_invite(&redeem_input(
            "code-host-r",
            "dev-host-r",
            Some(HOST_KEY_C),
            "host-r",
            now,
        ))
        .await
        .unwrap();
    let _ = store
        .redeem_pairing_invite(&redeem_input(
            "code-revoke",
            "dev-revoke",
            None,
            "revoke-v1",
            now,
        ))
        .await
        .unwrap();
    let device = store
        .refresh_pairing(&refresh_input(
            "dev-revoke",
            "revoke-v1",
            "revoke-v2",
            now + ROTATION_MS,
        ))
        .await
        .unwrap()
        .device;
    assert_eq!(device.grace_ver, 1);

    assert_eq!(
        store
            .revoke_paired_device("dev-revoke", now + ROTATION_MS + 5)
            .await
            .unwrap(),
        Some(true)
    );
    let revoked = store
        .get_paired_device("dev-revoke")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(revoked.revoked_at_ms, Some(now + ROTATION_MS + 5));
    assert_eq!(
        store
            .revoke_paired_device("dev-revoke", now + ROTATION_MS + 99)
            .await
            .unwrap(),
        Some(false),
        "revocation is idempotent and keeps the original timestamp"
    );
    assert_eq!(
        store
            .get_paired_device("dev-revoke")
            .await
            .unwrap()
            .unwrap()
            .revoked_at_ms,
        Some(now + ROTATION_MS + 5)
    );
    assert_eq!(
        store.revoke_paired_device("dev-nope", now).await.unwrap(),
        None
    );

    // Neither current nor grace key can refresh or recover after revocation.
    for secret in ["revoke-v2", "revoke-v1"] {
        let refused = pairing_error(
            store
                .refresh_pairing(&refresh_input(
                    "dev-revoke",
                    secret,
                    "revoke-new",
                    now + ROTATION_MS + 10,
                ))
                .await,
        );
        assert_eq!(refused, PairingError::Unauthorized);
        assert_eq!(
            store.get_paired_device("dev-revoke").await.unwrap(),
            Some(revoked.clone())
        );
    }
}

/// xorshift64*: reproducible, and no dependency for the tests to carry.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn index(&mut self, len: usize) -> usize {
        usize::try_from(self.below(len as u64)).unwrap()
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

#[derive(Clone)]
struct ModelInvite {
    code: String,
    role: DeviceRole,
    endpoint: String,
    pinned: Option<String>,
    expires_at_ms: u64,
    used_at_ms: Option<u64>,
}

struct ModelDevice {
    record: PairedDeviceRecord,
    current_secret: String,
    grace_secret: Option<String>,
    /// Secrets retired or expired in earlier rotations: `RetiredKeyNeverAccepted`.
    historical: Vec<String>,
    /// What the client currently persists (`resume` slot).
    client_resume: (String, u64),
    /// What the client persisted before its last rotation (`fallback` slot).
    client_fallback: Option<(String, u64)>,
    lost_rotations: u32,
    recoveries: u32,
}

struct PairingWalk {
    now: u64,
    next_code: u64,
    next_device: u64,
    next_secret: u64,
    invites: Vec<ModelInvite>,
    pins: BTreeMap<String, String>,
    devices: Vec<ModelDevice>,
    redeemed_codes: BTreeSet<String>,
    max_version: BTreeMap<String, u64>,
}

impl PairingWalk {
    fn new() -> Self {
        Self {
            now: 100_000,
            next_code: 1,
            next_device: 1,
            next_secret: 1,
            invites: Vec::new(),
            pins: BTreeMap::new(),
            devices: Vec::new(),
            redeemed_codes: BTreeSet::new(),
            max_version: BTreeMap::new(),
        }
    }

    fn fresh_secret(&mut self) -> String {
        self.next_secret += 1;
        format!("s-walk-{}", self.next_secret)
    }

    fn fresh_device_id(&mut self) -> String {
        self.next_device += 1;
        format!("dev-walk-{}", self.next_device)
    }

    async fn check_all(&mut self, store: &dyn RelayStore, seed: u64, step: usize, at: &str) {
        let listed: BTreeMap<String, PairedDeviceRecord> = store
            .list_paired_devices()
            .await
            .unwrap()
            .into_iter()
            .map(|device| (device.device_id.clone(), device))
            .collect();
        assert_eq!(
            listed.len(),
            self.devices.len(),
            "seed {seed} step {step} {at}: unexpected device count"
        );
        for model in &self.devices {
            let actual = listed.get(&model.record.device_id).unwrap_or_else(|| {
                panic!(
                    "seed {seed} step {step} {at}: device {} missing",
                    model.record.device_id
                )
            });
            assert_eq!(
                actual, &model.record,
                "seed {seed} step {step} {at}: device {} drifted",
                model.record.device_id
            );
            let fetched = store
                .get_paired_device(&model.record.device_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(&fetched, actual);
            // VersionOrder and VersionMonotonic.
            if actual.grace_ver > 0 {
                assert!(
                    actual.current_ver > actual.grace_ver,
                    "seed {seed} step {step} {at}: VersionOrder violated"
                );
                assert_ne!(actual.grace_key_hash, Some(actual.current_key_hash.clone()));
            }
            let seen = self
                .max_version
                .entry(actual.device_id.clone())
                .or_insert(0);
            assert!(
                actual.current_ver >= *seen,
                "seed {seed} step {step} {at}: version went backwards"
            );
            *seen = actual.current_ver.max(*seen);
            // AtMostTwoLiveKeys: exactly current and optional grace hashes.
            let live_hashes: BTreeSet<String> = [
                Some(actual.current_key_hash.clone()),
                actual.grace_key_hash.clone(),
            ]
            .into_iter()
            .flatten()
            .collect();
            assert!(live_hashes.len() <= 2);
            assert_eq!(actual.current_key_hash, hash_secret(&model.current_secret));
            if let Some(secret) = &model.grace_secret {
                assert_eq!(
                    actual.grace_key_hash.as_deref(),
                    Some(hash_secret(secret).as_str())
                );
            } else {
                assert_eq!(actual.grace_key_hash, None);
                assert_eq!(actual.grace_ver, 0);
            }
            for secret in &model.historical {
                let hash = hash_secret(secret);
                assert!(
                    !live_hashes.contains(&hash),
                    "seed {seed} step {step} {at}: historical key still live"
                );
                assert!(
                    hash != model.current_secret && hash != *secret,
                    "seed {seed} step {step} {at}: plaintext secret stored"
                );
            }
            if let Some(fallback) = &model.client_fallback {
                assert!(
                    fallback.1 < model.client_resume.1,
                    "seed {seed} step {step} {at}: fallback version must precede resume"
                );
            }
        }
        // InviteAtMostOnce and invite state mirror.
        let actual_invites: BTreeMap<String, Option<u64>> = store
            .list_pairing_invites()
            .await
            .unwrap()
            .into_iter()
            .map(|invite| (invite.code_hash, invite.used_at_ms))
            .collect();
        assert_eq!(actual_invites.len(), self.invites.len());
        for invite in &self.invites {
            let hash = hash_secret(&invite.code);
            assert_ne!(hash, invite.code);
            assert_eq!(
                actual_invites.get(&hash).copied().flatten(),
                invite.used_at_ms,
                "seed {seed} step {step} {at}: invite {} drifted",
                invite.code
            );
        }
        // HostPubkeyPinned.
        for endpoint in ["ep-a", "ep-b"] {
            assert_eq!(
                store.get_endpoint_host_pin(endpoint).await.unwrap(),
                self.pins.get(endpoint).cloned(),
                "seed {seed} step {step} {at}: endpoint pin drifted"
            );
        }
    }

    async fn create_invite(&mut self, store: &dyn RelayStore, rng: &mut Rng) {
        let endpoint = if rng.chance(50) { "ep-a" } else { "ep-b" };
        let role = if rng.chance(50) {
            DeviceRole::Host
        } else {
            DeviceRole::Client
        };
        let pinned = match role {
            DeviceRole::Host => None,
            DeviceRole::Client => {
                let pick = rng.below(3);
                let key = match pick {
                    0 => HOST_KEY_A,
                    1 => HOST_KEY_B,
                    _ => HOST_KEY_C,
                };
                Some(key.to_owned())
            }
        };
        let code = format!("walk-code-{}", self.next_code);
        self.next_code += 1;
        let input = PairingInviteInput {
            invite_id: format!("walk-inv-{code}"),
            code: code.clone(),
            role,
            endpoint_id: endpoint.to_owned(),
            pinned_pubkey: pinned.clone(),
            label: Some("walk".into()),
            now_ms: self.now,
            ttl_ms: INVITE_TTL_MS,
        };
        let created = store.create_pairing_invite(&input).await.unwrap();
        assert_eq!(created.code_hash, hash_secret(&code));
        self.invites.push(ModelInvite {
            code,
            role,
            endpoint: endpoint.to_owned(),
            pinned,
            expires_at_ms: self.now + INVITE_TTL_MS,
            used_at_ms: None,
        });
    }

    async fn redeem(&mut self, store: &dyn RelayStore, rng: &mut Rng) {
        if self.invites.is_empty() {
            return;
        }
        let index = rng.index(self.invites.len());
        let (code, role, endpoint, pinned, used_at_ms, expires_at_ms) = {
            let invite = &self.invites[index];
            (
                invite.code.clone(),
                invite.role,
                invite.endpoint.clone(),
                invite.pinned.clone(),
                invite.used_at_ms,
                invite.expires_at_ms,
            )
        };
        let supplied = if rng.chance(80) {
            let key = match rng.below(3) {
                0 => HOST_KEY_A,
                1 => HOST_KEY_B,
                _ => HOST_KEY_C,
            };
            Some(key.to_owned())
        } else {
            None
        };
        let device_id = self.fresh_device_id();
        let secret = self.fresh_secret();
        let input = RedeemInput {
            code: code.clone(),
            device_id: device_id.clone(),
            host_pubkey: supplied.clone(),
            resume_secret: secret.clone(),
            now_ms: self.now,
            resume_ttl_ms: RESUME_TTL_MS,
        };
        let result = store.redeem_pairing_invite(&input).await;
        let invite_available = used_at_ms.is_none() && self.now < expires_at_ms;
        let expected_pin = match role {
            DeviceRole::Host => match (&supplied, self.pins.get(&endpoint)) {
                (None, _) => Err(PairingError::InvalidRequest(
                    "host invite requires host_pubkey".into(),
                )),
                (Some(key), Some(existing)) if existing != key => {
                    Err(PairingError::HostPubkeyConflict)
                }
                (Some(key), _) => Ok(key.clone()),
            },
            DeviceRole::Client => {
                let current = self.pins.get(&endpoint);
                match (&pinned, current) {
                    (Some(pin), Some(existing)) if pin == existing => {
                        if supplied.as_ref().is_some_and(|key| key != pin) {
                            Err(PairingError::HostPubkeyMismatch)
                        } else {
                            Ok(pin.clone())
                        }
                    }
                    _ => Err(PairingError::HostPubkeyMismatch),
                }
            }
        };
        if !invite_available {
            assert_eq!(
                pairing_error(result),
                PairingError::InviteUnavailable,
                "unavailable invite must be refused"
            );
            return;
        }
        match expected_pin {
            Err(expected) => {
                assert_eq!(pairing_error(result), expected, "unexpected redeem refusal");
            }
            Ok(pin) => {
                let device = result.unwrap();
                assert!(
                    self.redeemed_codes.insert(code.clone()),
                    "InviteAtMostOnce violated"
                );
                self.invites[index].used_at_ms = Some(self.now);
                if role == DeviceRole::Host {
                    self.pins.insert(endpoint.clone(), pin.clone());
                }
                let record = PairedDeviceRecord {
                    device_id: device_id.clone(),
                    role,
                    endpoint_id: endpoint.clone(),
                    label: Some("walk".into()),
                    pinned_host_pubkey: Some(pin),
                    current_ver: 1,
                    current_key_hash: hash_secret(&secret),
                    current_exp_ms: self.now + RESUME_TTL_MS,
                    grace_ver: 0,
                    grace_key_hash: None,
                    grace_exp_ms: 0,
                    last_rotated_at_ms: self.now,
                    created_at_ms: self.now,
                    last_seen_at_ms: self.now,
                    revoked_at_ms: None,
                };
                assert_eq!(device, record);
                self.devices.push(ModelDevice {
                    record,
                    current_secret: secret.clone(),
                    grace_secret: None,
                    historical: Vec::new(),
                    client_resume: (secret, 1),
                    client_fallback: None,
                    lost_rotations: 0,
                    recoveries: 0,
                });
            }
        }
    }

    fn pick_presented(&self, rng: &mut Rng, device: &ModelDevice) -> String {
        let options = if rng.chance(50) {
            // Client-like: present its persisted resume, occasionally fallback.
            match (&device.client_fallback, rng.chance(70)) {
                (Some(fallback), true) => vec![fallback.0.clone()],
                _ => vec![device.client_resume.0.clone()],
            }
        } else {
            let mut values = vec![
                device.current_secret.clone(),
                "never-issued-secret".to_owned(),
            ];
            if let Some(secret) = &device.grace_secret {
                values.push(secret.clone());
            }
            if !device.historical.is_empty() {
                let pick = rng.index(device.historical.len());
                values.push(device.historical[pick].clone());
            }
            values
        };
        let index = rng.index(options.len());
        options[index].clone()
    }

    async fn refresh(&mut self, store: &dyn RelayStore, rng: &mut Rng) -> bool {
        if self.devices.is_empty() {
            return false;
        }
        let index = rng.index(self.devices.len());
        let presented = self.pick_presented(rng, &self.devices[index]);
        let candidate = self.fresh_secret();
        let input = RefreshInput {
            device_id: self.devices[index].record.device_id.clone(),
            presented_secret: presented.clone(),
            candidate_secret: candidate.clone(),
            now_ms: self.now,
            rotation_interval_ms: ROTATION_MS,
            grace_window_ms: GRACE_MS,
            resume_ttl_ms: RESUME_TTL_MS,
        };
        let before = self.devices[index].record.clone();
        let result = store.refresh_pairing(&input).await;
        // Compute the model's expected answer before mutating it.
        enum Expected {
            Refused,
            TokenOnly,
            Rotated,
            Recovered,
        }
        let present_hash = hash_secret(&presented);
        let expected_kind = if before.revoked_at_ms.is_some() {
            Expected::Refused
        } else if before.current_key_hash == present_hash && before.current_exp_ms > self.now {
            if before.last_rotated_at_ms <= self.now.saturating_sub(ROTATION_MS) {
                Expected::Rotated
            } else {
                Expected::TokenOnly
            }
        } else if before.grace_ver > 0
            && before.grace_key_hash.as_deref() == Some(present_hash.as_str())
            && before.grace_exp_ms > self.now
        {
            Expected::Recovered
        } else {
            Expected::Refused
        };
        match expected_kind {
            Expected::Refused => {
                assert_eq!(
                    pairing_error(result),
                    PairingError::Unauthorized,
                    "unexpected refresh result"
                );
                // Strategy A and RevokeDominatesRefresh: a refused refresh writes nothing.
                assert_eq!(
                    store
                        .get_paired_device(&before.device_id)
                        .await
                        .unwrap()
                        .unwrap(),
                    before,
                    "refused refresh mutated the device row"
                );
                // A refused presentation on a live device must not have been
                // its current or valid grace key.
                if before.revoked_at_ms.is_none() {
                    assert!(
                        !(before.current_key_hash == present_hash
                            && before.current_exp_ms > self.now)
                    );
                    assert!(
                        !(before.grace_key_hash.as_deref() == Some(present_hash.as_str())
                            && before.grace_exp_ms > self.now)
                    );
                }
                false
            }
            Expected::TokenOnly | Expected::Rotated | Expected::Recovered => {
                let outcome = result.unwrap();
                let mut record = before.clone();
                let kind = match expected_kind {
                    Expected::Refused => unreachable!(),
                    Expected::TokenOnly => {
                        record.last_seen_at_ms = self.now;
                        RefreshKind::TokenOnly
                    }
                    Expected::Rotated => {
                        record.grace_ver = before.current_ver;
                        record.grace_key_hash = Some(before.current_key_hash.clone());
                        record.grace_exp_ms = self.now + GRACE_MS;
                        record.current_ver = before.current_ver + 1;
                        record.current_key_hash = hash_secret(&candidate);
                        record.current_exp_ms = self.now + RESUME_TTL_MS;
                        record.last_rotated_at_ms = self.now;
                        record.last_seen_at_ms = self.now;
                        RefreshKind::Rotated
                    }
                    Expected::Recovered => {
                        record.current_ver = before.current_ver + 1;
                        record.current_key_hash = hash_secret(&candidate);
                        record.current_exp_ms = self.now + RESUME_TTL_MS;
                        record.last_rotated_at_ms = self.now;
                        record.last_seen_at_ms = self.now;
                        RefreshKind::Recovered
                    }
                };
                assert_eq!(outcome.kind, kind, "refresh kind mismatch");
                assert_eq!(outcome.device, record, "refresh device mismatch");
                let expected_ver = match kind {
                    RefreshKind::TokenOnly => None,
                    RefreshKind::Rotated | RefreshKind::Recovered => Some(record.current_ver),
                };
                assert_eq!(outcome.resume_ver, expected_ver);
                let model = &mut self.devices[index];
                match kind {
                    RefreshKind::TokenOnly => {}
                    RefreshKind::Rotated => {
                        // The previous grace key retires now.
                        if let Some(old_grace) = model.grace_secret.take() {
                            model.historical.push(old_grace);
                        }
                        model.grace_secret = Some(model.current_secret.clone());
                        model.current_secret = candidate.clone();
                        model.lost_rotations += 1;
                    }
                    RefreshKind::Recovered => {
                        let old_current =
                            std::mem::replace(&mut model.current_secret, candidate.clone());
                        model.historical.push(old_current);
                        model.recoveries += 1;
                    }
                }
                let grace_exp_ms = record.grace_exp_ms;
                let new_ver = record.current_ver;
                model.record = record;
                // Dual-slot client update. Losing the reply on a rotation leaves
                // the old key in the client's resume slot; the next refresh
                // presents it as the Director's grace key (NoSelfLockoutUnderLostReply).
                let reply_lost = kind == RefreshKind::Rotated
                    && presented == model.client_resume.0
                    && rng.chance(25);
                if !reply_lost && kind != RefreshKind::TokenOnly && new_ver > model.client_resume.1
                {
                    model.client_fallback = Some(model.client_resume.clone());
                    model.client_resume = (candidate, new_ver);
                }
                if reply_lost {
                    // While grace is valid the client still holds a live key.
                    assert_eq!(model.grace_secret.as_deref(), Some(presented.as_str()));
                    assert!(grace_exp_ms > self.now);
                    assert_eq!(model.client_resume.0, presented);
                }
                true
            }
        }
    }

    async fn revoke(&mut self, store: &dyn RelayStore, rng: &mut Rng) {
        if self.devices.is_empty() {
            return;
        }
        let index = rng.index(self.devices.len());
        let device_id = self.devices[index].record.device_id.clone();
        let was_revoked = self.devices[index].record.revoked_at_ms;
        let result = store
            .revoke_paired_device(&device_id, self.now)
            .await
            .unwrap();
        match was_revoked {
            None => {
                assert_eq!(result, Some(true));
                self.devices[index].record.revoked_at_ms = Some(self.now);
            }
            Some(_) => {
                assert_eq!(result, Some(false));
            }
        }
    }
}

async fn randomized_walk_keeps_tla_invariants(test: TestStore, seed: u64) {
    let store = &*test.store;
    let mut rng = Rng::new(seed);
    let mut walk = PairingWalk::new();
    for step in 0..250_usize {
        // Advance time by a bounded amount so walks cover interval, grace and
        // expiry regimes without making every key permanently expired.
        walk.now += rng.below(130);
        match rng.below(100) {
            0..=22 => walk.create_invite(store, &mut rng).await,
            23..=47 => walk.redeem(store, &mut rng).await,
            48..=86 => {
                walk.refresh(store, &mut rng).await;
            }
            87..=94 => walk.revoke(store, &mut rng).await,
            _ => {
                // Attempt a duplicate redemption of an already used code.
                if let Some(invite) = walk
                    .invites
                    .iter()
                    .find(|invite| invite.used_at_ms.is_some())
                    .cloned()
                {
                    let device_id = walk.fresh_device_id();
                    let secret = walk.fresh_secret();
                    let refused = store
                        .redeem_pairing_invite(&RedeemInput {
                            code: invite.code.clone(),
                            device_id,
                            host_pubkey: Some(HOST_KEY_A.to_owned()),
                            resume_secret: secret,
                            now_ms: walk.now,
                            resume_ttl_ms: RESUME_TTL_MS,
                        })
                        .await;
                    assert_eq!(pairing_error(refused), PairingError::InviteUnavailable);
                }
            }
        }
        walk.check_all(store, seed, step, "after action").await;
    }
}
