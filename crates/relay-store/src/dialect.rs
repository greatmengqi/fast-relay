//! SQL primitives a backend provides; the engine composes them identically for
//! every backend.

use std::future::Future;

use relay_proto::{
    ActiveLease, CellAdmissionState, FencedSeat, LeaseGrant, LeaseKind, SeatState, SeatView,
};

use crate::admission::{Intent, Selector};
use crate::models::{
    CellHeartbeat, CellRecord, LeaseRecord, MaintenancePolicy, MaintenanceReport, RouteRecord,
};
use crate::pairing::{PairedDeviceRecord, PairingInviteRecord};
use crate::seat::SeatCursor;
use crate::txn::{DbError, TxBackend};

/// Result of a primitive.
pub(crate) type Sql<T> = Result<T, DbError>;

/// The part of a Cell row a heartbeat needs back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CellPulse {
    pub draining: bool,
    pub drain_deadline_ms: Option<u64>,
    pub drain_generation: u64,
    pub seat_cursor: Option<SeatCursor>,
}

/// A route joined with the health of its Cell and the seat reported there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlacementRow {
    pub cell_id: String,
    pub epoch: u64,
    /// `None` when the Cell row is gone.
    pub cell: Option<PlacementCell>,
    /// State of the unfenced seat on the route's Cell.
    pub seat_state: Option<SeatState>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PlacementCell {
    pub advertise_url: String,
    pub ready: bool,
    pub draining: bool,
    pub last_heartbeat_ms: u64,
}

/// A Cell that could take a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub cell_id: String,
    pub advertise_url: String,
    pub admission: CellAdmissionState,
    pub capacity: u32,
    pub max_hosts: u32,
    pub active_splices: u32,
    pub assigned_routes: u32,
}

/// A stored selector attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredIntent {
    pub intent: Intent,
    pub committed: bool,
}

pub(crate) trait Dialect: TxBackend + 'static {
    fn ping(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<()>> + Send;

    // Cells. `touch_cell` takes the Cell row lock that serializes its heartbeats.
    fn touch_cell(
        &self,
        c: &mut Self::Conn,
        hb: &CellHeartbeat,
    ) -> impl Future<Output = Sql<Option<CellPulse>>> + Send;
    fn insert_cell(
        &self,
        c: &mut Self::Conn,
        hb: &CellHeartbeat,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn insert_placeholder_cells(
        &self,
        c: &mut Self::Conn,
        cell_ids: &[String],
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn cells(
        &self,
        c: &mut Self::Conn,
        only: Option<&str>,
    ) -> impl Future<Output = Sql<Vec<CellRecord>>> + Send;
    fn cell_admissions(
        &self,
        c: &mut Self::Conn,
        lock: bool,
    ) -> impl Future<Output = Sql<Vec<(String, CellAdmissionState)>>> + Send;
    fn set_admissions(
        &self,
        c: &mut Self::Conn,
        states: &[(String, CellAdmissionState)],
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn set_drain(
        &self,
        c: &mut Self::Conn,
        cell_id: &str,
        draining: bool,
        deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> impl Future<Output = Sql<Option<u64>>> + Send;
    fn set_seat_cursor(
        &self,
        c: &mut Self::Conn,
        cell_id: &str,
        cursor: &SeatCursor,
    ) -> impl Future<Output = Sql<()>> + Send;

    // Per-endpoint mutex: every writer of an endpoint's seats or route takes it
    // first, in primary-key order. Returns each endpoint's epoch high-water mark.
    fn lock_endpoints(
        &self,
        c: &mut Self::Conn,
        endpoints: &[String],
    ) -> impl Future<Output = Sql<Vec<(String, u64)>>> + Send;
    fn raise_epochs(
        &self,
        c: &mut Self::Conn,
        epochs: &[(String, u64)],
    ) -> impl Future<Output = Sql<()>> + Send;

    // Seats.
    fn seats_of_cell(
        &self,
        c: &mut Self::Conn,
        cell_id: &str,
        endpoints: Option<&[String]>,
    ) -> impl Future<Output = Sql<Vec<SeatView>>> + Send;
    fn seats_of_endpoints(
        &self,
        c: &mut Self::Conn,
        endpoints: &[String],
    ) -> impl Future<Output = Sql<Vec<(String, SeatView)>>> + Send;
    fn write_seats(
        &self,
        c: &mut Self::Conn,
        cell_id: &str,
        upserts: &[SeatView],
        removals: &[String],
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn fence_seats(
        &self,
        c: &mut Self::Conn,
        targets: &[(String, String)],
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn fenced_seats(
        &self,
        c: &mut Self::Conn,
        cell_id: &str,
    ) -> impl Future<Output = Sql<Vec<FencedSeat>>> + Send;

    // Routes.
    fn routes(
        &self,
        c: &mut Self::Conn,
        endpoints: Option<&[String]>,
    ) -> impl Future<Output = Sql<Vec<RouteRecord>>> + Send;
    fn write_routes(
        &self,
        c: &mut Self::Conn,
        routes: &[(String, String, u64)],
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn placement(
        &self,
        c: &mut Self::Conn,
        endpoint_id: &str,
    ) -> impl Future<Output = Sql<Option<PlacementRow>>> + Send;
    fn candidates(
        &self,
        c: &mut Self::Conn,
        healthy_after_ms: u64,
    ) -> impl Future<Output = Sql<Vec<Candidate>>> + Send;
    /// Per-Cell placement mutex, held until the transaction ends. Returns how
    /// many hosts are placed on the Cell once the lock is held.
    fn lock_host_slots(
        &self,
        c: &mut Self::Conn,
        cell_id: &str,
    ) -> impl Future<Output = Sql<u32>> + Send;

    // Leases and revocations.
    fn insert_lease(
        &self,
        c: &mut Self::Conn,
        grant: &LeaseGrant,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn lease(
        &self,
        c: &mut Self::Conn,
        lease_id: &str,
    ) -> impl Future<Output = Sql<Option<LeaseRecord>>> + Send;
    fn revoke_lease(
        &self,
        c: &mut Self::Conn,
        lease_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    fn revoke_endpoint(
        &self,
        c: &mut Self::Conn,
        endpoint_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> impl Future<Output = Sql<u64>> + Send;
    fn count_leases(
        &self,
        c: &mut Self::Conn,
        kind: LeaseKind,
        cell_id: Option<&str>,
        now_ms: u64,
    ) -> impl Future<Output = Sql<u64>> + Send;
    fn active_leases(
        &self,
        c: &mut Self::Conn,
        now_ms: u64,
        limit: u32,
    ) -> impl Future<Output = Sql<Vec<LeaseRecord>>> + Send;
    fn count_revocations(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<u64>> + Send;
    fn revoked_among(
        &self,
        c: &mut Self::Conn,
        active: &[ActiveLease],
    ) -> impl Future<Output = Sql<Vec<String>>> + Send;
    fn revoke_token(
        &self,
        c: &mut Self::Conn,
        jti: &str,
        reason: &str,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    fn token_revoked(
        &self,
        c: &mut Self::Conn,
        jti: &str,
    ) -> impl Future<Output = Sql<bool>> + Send;

    // Admission selector.
    fn selector(
        &self,
        c: &mut Self::Conn,
        lock: bool,
    ) -> impl Future<Output = Sql<Option<Selector>>> + Send;
    /// Inserts the selector (`expected_generation == None`) or replaces it when it
    /// is still at `expected_generation`. Returns whether a row was written.
    fn write_selector(
        &self,
        c: &mut Self::Conn,
        selector: &Selector,
        expected_generation: Option<u64>,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    fn intent(
        &self,
        c: &mut Self::Conn,
        attempt_id: &str,
    ) -> impl Future<Output = Sql<Option<StoredIntent>>> + Send;
    fn insert_intent(
        &self,
        c: &mut Self::Conn,
        intent: &Intent,
        committed: bool,
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn commit_intent(
        &self,
        c: &mut Self::Conn,
        attempt_id: &str,
        now_ms: u64,
    ) -> impl Future<Output = Sql<()>> + Send;

    // Pairing invites, host pins and paired devices.
    fn insert_invite(
        &self,
        c: &mut Self::Conn,
        invite: &PairingInviteRecord,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn invites(
        &self,
        c: &mut Self::Conn,
    ) -> impl Future<Output = Sql<Vec<PairingInviteRecord>>> + Send;
    /// Marks an unused, unexpired invite as used. `false` when no row matched.
    fn redeem_invite(
        &self,
        c: &mut Self::Conn,
        code_hash: &str,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    fn invite(
        &self,
        c: &mut Self::Conn,
        code_hash: &str,
    ) -> impl Future<Output = Sql<Option<PairingInviteRecord>>> + Send;
    fn endpoint_pin(
        &self,
        c: &mut Self::Conn,
        endpoint: &str,
    ) -> impl Future<Output = Sql<Option<String>>> + Send;
    /// Pins `host_pubkey` unless another key is already pinned. `false` on conflict.
    fn pin_host(
        &self,
        c: &mut Self::Conn,
        endpoint: &str,
        host_pubkey: &str,
    ) -> impl Future<Output = Sql<bool>> + Send;
    fn insert_device(
        &self,
        c: &mut Self::Conn,
        device: &PairedDeviceRecord,
    ) -> impl Future<Output = Sql<()>> + Send;
    fn device(
        &self,
        c: &mut Self::Conn,
        device_id: &str,
    ) -> impl Future<Output = Sql<Option<PairedDeviceRecord>>> + Send;
    fn devices(
        &self,
        c: &mut Self::Conn,
    ) -> impl Future<Output = Sql<Vec<PairedDeviceRecord>>> + Send;
    /// Scheduled rotation on the current key. `false` when a guard missed.
    #[allow(clippy::too_many_arguments)]
    fn rotate_current(
        &self,
        c: &mut Self::Conn,
        device_id: &str,
        presented_hash: &str,
        new_hash: &str,
        new_exp_ms: u64,
        grace_exp_ms: u64,
        now_ms: u64,
        threshold_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    /// Recovery on the grace key. `false` when a guard missed.
    fn recover_grace(
        &self,
        c: &mut Self::Conn,
        device_id: &str,
        presented_hash: &str,
        new_hash: &str,
        new_exp_ms: u64,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    /// Records a successful token-only refresh on a live current key.
    fn touch_current(
        &self,
        c: &mut Self::Conn,
        device_id: &str,
        presented_hash: &str,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;
    /// Irreversible revocation. Returns whether this call revoked the device.
    fn revoke_device(
        &self,
        c: &mut Self::Conn,
        device_id: &str,
        now_ms: u64,
    ) -> impl Future<Output = Sql<bool>> + Send;

    // Maintenance. The lock is held until the transaction ends.
    fn try_maintenance_lock(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<bool>> + Send;
    fn purge(
        &self,
        c: &mut Self::Conn,
        policy: &MaintenancePolicy,
    ) -> impl Future<Output = Sql<MaintenanceReport>> + Send;
}
