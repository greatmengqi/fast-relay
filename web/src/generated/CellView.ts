// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Cell view exposed by `/v1/admin/status`.
 */
export type CellView = { 
/**
 * Cell identifier.
 */
cell_id: string, 
/**
 * Dialer-facing WebSocket base URL.
 */
advertise_url: string, 
/**
 * Director-to-Cell internal HTTP base URL.
 */
internal_url: string, 
/**
 * Advertised total capacity.
 */
capacity: number, 
/**
 * Last reported active splice count.
 */
active_splices: number, 
/**
 * Cell epoch (increments on every registration/heartbeat cycle restart).
 */
epoch: number, 
/**
 * Whether admin requested a drain.
 */
draining: boolean, 
/**
 * Whether the last heartbeat is within the configured timeout window.
 */
healthy: boolean, 
/**
 * Last heartbeat time in milliseconds since the Unix epoch.
 */
last_heartbeat_unix_ms: number, 
/**
 * Endpoints registered on this Cell.
 */
endpoints: Array<string>, 
/**
 * Latest Cell incarnation reported via heartbeat.
 */
cell_incarnation: string, 
/**
 * Latest readiness reported via heartbeat.
 */
ready: boolean, 
/**
 * Persisted absolute drain deadline in milliseconds since the Unix epoch.
 */
drain_deadline_ms?: number | null, 
/**
 * Lease ids currently active on the Cell, as last reported by heartbeat.
 */
active_lease_ids?: Array<string>, };
