//! Forwards [`crate::RelayStore`] from a public store type to its engine.

macro_rules! delegate_store {
    ($store:ty) => {
        impl $crate::RelayStore for $store {
            fn ping(&self) -> $crate::StoreFuture<'_, ()> {
                self.engine.ping()
            }
            fn heartbeat<'a>(
                &'a self,
                hb: &'a $crate::CellHeartbeat,
            ) -> $crate::StoreFuture<'a, $crate::HeartbeatOutcome> {
                self.engine.heartbeat(hb)
            }
            fn list_cells(&self) -> $crate::StoreFuture<'_, Vec<$crate::CellRecord>> {
                self.engine.list_cells()
            }
            fn get_cell<'a>(
                &'a self,
                cell_id: &'a str,
            ) -> $crate::StoreFuture<'a, Option<$crate::CellRecord>> {
                self.engine.get_cell(cell_id)
            }
            fn set_cell_drain<'a>(
                &'a self,
                cell_id: &'a str,
                change: $crate::DrainChange,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, Option<$crate::CellRecord>> {
                self.engine.set_cell_drain(cell_id, change, now_ms)
            }
            fn list_routes(&self) -> $crate::StoreFuture<'_, Vec<$crate::RouteRecord>> {
                self.engine.list_routes()
            }
            fn resolve_route<'a>(
                &'a self,
                endpoint_id: &'a str,
                healthy_after_ms: u64,
            ) -> $crate::StoreFuture<'a, $crate::ResolveOutcome> {
                self.engine.resolve_route(endpoint_id, healthy_after_ms)
            }
            fn assign_route<'a>(
                &'a self,
                input: &'a $crate::AssignInput,
            ) -> $crate::StoreFuture<'a, $crate::AssignOutcome> {
                self.engine.assign_route(input)
            }
            fn insert_lease<'a>(
                &'a self,
                lease: &'a relay_proto::LeaseGrant,
            ) -> $crate::StoreFuture<'a, ()> {
                self.engine.insert_lease(lease)
            }
            fn get_lease<'a>(
                &'a self,
                lease_id: &'a str,
            ) -> $crate::StoreFuture<'a, Option<$crate::LeaseRecord>> {
                self.engine.get_lease(lease_id)
            }
            fn verify_lease<'a>(
                &'a self,
                lease_id: &'a str,
                kind: relay_proto::LeaseKind,
                endpoint_id: &'a str,
                cell_id: &'a str,
                route_epoch: u64,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, $crate::LeaseCheck> {
                self.engine
                    .verify_lease(lease_id, kind, endpoint_id, cell_id, route_epoch, now_ms)
            }
            fn revoke_lease<'a>(
                &'a self,
                lease_id: &'a str,
                reason: &'a str,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, bool> {
                self.engine.revoke_lease(lease_id, reason, now_ms)
            }
            fn revoke_endpoint<'a>(
                &'a self,
                endpoint_id: &'a str,
                reason: &'a str,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, u64> {
                self.engine.revoke_endpoint(endpoint_id, reason, now_ms)
            }
            fn count_active_leases<'a>(
                &'a self,
                kind: relay_proto::LeaseKind,
                cell_id: Option<&'a str>,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, u64> {
                self.engine.count_active_leases(kind, cell_id, now_ms)
            }
            fn list_active_leases(
                &self,
                now_ms: u64,
                limit: u32,
            ) -> $crate::StoreFuture<'_, Vec<$crate::LeaseRecord>> {
                self.engine.list_active_leases(now_ms, limit)
            }
            fn count_revocations(&self) -> $crate::StoreFuture<'_, u64> {
                self.engine.count_revocations()
            }
            fn revoke_token<'a>(
                &'a self,
                jti: &'a str,
                reason: &'a str,
                expires_at_ms: u64,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, bool> {
                self.engine.revoke_token(jti, reason, expires_at_ms, now_ms)
            }
            fn is_token_revoked<'a>(&'a self, jti: &'a str) -> $crate::StoreFuture<'a, bool> {
                self.engine.is_token_revoked(jti)
            }
            fn inspect_admission<'a>(
                &'a self,
                attempt_id: Option<&'a str>,
            ) -> $crate::StoreFuture<'a, $crate::AdmissionInspection> {
                self.engine.inspect_admission(attempt_id)
            }
            fn set_cell_admission<'a>(
                &'a self,
                cell_id: &'a str,
                state: relay_proto::CellAdmissionState,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, ()> {
                self.engine.set_cell_admission(cell_id, state, now_ms)
            }
            fn apply_admission<'a>(
                &'a self,
                change: &'a $crate::AdmissionChange,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, $crate::AdmissionApplied> {
                self.engine.apply_admission(change, now_ms)
            }
            fn add_migration_cells<'a>(
                &'a self,
                attempt_id: &'a str,
                expected_generation: u64,
                cell_ids: &'a [String],
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, $crate::AdmissionApplied> {
                self.engine
                    .add_migration_cells(attempt_id, expected_generation, cell_ids, now_ms)
            }
            fn maintain<'a>(
                &'a self,
                policy: &'a $crate::MaintenancePolicy,
            ) -> $crate::StoreFuture<'a, $crate::MaintenanceReport> {
                self.engine.maintain(policy)
            }
            fn create_pairing_invite<'a>(
                &'a self,
                input: &'a $crate::PairingInviteInput,
            ) -> $crate::StoreFuture<'a, $crate::PairingInviteRecord> {
                self.engine.create_pairing_invite(input)
            }
            fn list_pairing_invites(
                &self,
            ) -> $crate::StoreFuture<'_, Vec<$crate::PairingInviteRecord>> {
                self.engine.list_pairing_invites()
            }
            fn redeem_pairing_invite<'a>(
                &'a self,
                input: &'a $crate::RedeemInput,
            ) -> $crate::StoreFuture<'a, $crate::PairedDeviceRecord> {
                self.engine.redeem_pairing_invite(input)
            }
            fn refresh_pairing<'a>(
                &'a self,
                input: &'a $crate::RefreshInput,
            ) -> $crate::StoreFuture<'a, $crate::RefreshOutcome> {
                self.engine.refresh_pairing(input)
            }
            fn revoke_paired_device<'a>(
                &'a self,
                device_id: &'a str,
                now_ms: u64,
            ) -> $crate::StoreFuture<'a, Option<bool>> {
                self.engine.revoke_paired_device(device_id, now_ms)
            }
            fn get_paired_device<'a>(
                &'a self,
                device_id: &'a str,
            ) -> $crate::StoreFuture<'a, Option<$crate::PairedDeviceRecord>> {
                self.engine.get_paired_device(device_id)
            }
            fn list_paired_devices(
                &self,
            ) -> $crate::StoreFuture<'_, Vec<$crate::PairedDeviceRecord>> {
                self.engine.list_paired_devices()
            }
            fn get_endpoint_host_pin<'a>(
                &'a self,
                endpoint_id: &'a str,
            ) -> $crate::StoreFuture<'a, Option<String>> {
                self.engine.get_endpoint_host_pin(endpoint_id)
            }
        }
    };
}

pub(crate) use delegate_store;
