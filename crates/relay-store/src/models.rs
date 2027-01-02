//! Plain data models persisted by `relay-store`.

/// A Cell as known to the Director.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellRecord {
    /// Cell identifier.
    pub cell_id: String,
    /// Dialer-facing WebSocket base URL.
    pub advertise_url: String,
    /// Director-to-Cell internal HTTP base URL.
    pub internal_url: String,
    /// Advertised total splice capacity.
    pub capacity: u32,
    /// Last reported active splice count.
    pub active_splices: u32,
    /// Cell epoch, incremented when a Cell re-registers after being unhealthy.
    pub epoch: u64,
    /// Whether the Cell is draining.
    pub draining: bool,
    /// Whether the last heartbeat is within the timeout window.
    pub healthy: bool,
    /// Last heartbeat time in milliseconds since the Unix epoch.
    pub last_heartbeat_unix_ms: u64,
    /// Endpoints currently registered on this Cell.
    pub endpoints: Vec<String>,
    /// Latest Cell process incarnation.
    pub cell_incarnation: String,
    /// Latest Cell readiness flag.
    pub ready: bool,
    /// Absolute drain deadline in milliseconds since the Unix epoch, if draining.
    pub drain_deadline_ms: Option<u64>,
    /// Lease ids currently backed by an active or pending splice on this Cell.
    pub active_lease_ids: Vec<String>,
}

/// Heartbeat update pushed by a Cell (or by the in-process Cell in combined mode).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellHeartbeat {
    /// Cell identifier.
    pub cell_id: String,
    /// Dialer-facing WebSocket base URL.
    pub advertise_url: String,
    /// Director-to-Cell internal HTTP base URL.
    pub internal_url: String,
    /// Advertised total splice capacity.
    pub capacity: u32,
    /// Currently active splices.
    pub active_splices: u32,
    /// Endpoints currently registered on the Cell.
    pub endpoints: Vec<String>,
    /// Cell-reported draining flag.
    pub draining: bool,
    /// Monotonic Cell process incarnation.
    pub cell_incarnation: String,
    /// Whether the Cell is ready to serve new work.
    pub ready: bool,
    /// Lease ids currently backed by an active or pending splice on this Cell.
    pub active_lease_ids: Vec<String>,
    /// Current wall clock in milliseconds since the Unix epoch.
    pub now_unix_ms: u64,
}

/// Primary route for an endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRecord {
    /// Endpoint identifier.
    pub endpoint_id: String,
    /// Primary Cell identifier.
    pub cell_id: String,
    /// Routing epoch, incremented when the primary Cell changes.
    pub epoch: u64,
    /// Last route update time in milliseconds since the Unix epoch.
    pub updated_at_unix_ms: u64,
}

/// Result of resolving an endpoint to a healthy, non-draining Cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteResolution {
    /// Chosen route.
    pub route: RouteRecord,
    /// Chosen Cell.
    pub cell: CellRecord,
}

/// A lease persisted by the Director.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRecord {
    /// Unique lease id (token `jti`).
    pub lease_id: String,
    /// Endpoint authorized by the lease.
    pub endpoint_id: String,
    /// Cell that must receive the splice.
    pub cell_id: String,
    /// Original client subject.
    pub subject: String,
    /// Routing epoch at issue time.
    pub epoch: u64,
    /// Issue time in milliseconds since the Unix epoch.
    pub issued_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    pub expires_at_unix_ms: u64,
    /// Revocation timestamp, if the lease was revoked.
    pub revoked_at_unix_ms: Option<u64>,
}
