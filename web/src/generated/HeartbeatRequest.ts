// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Cell → Director heartbeat payload.
 */
export type HeartbeatRequest = { 
/**
 * Protocol version.
 */
protocol_version: number, 
/**
 * Cell identifier.
 */
cell_id: string, 
/**
 * URL dialers use to reach the Cell data plane (e.g. `ws://host:port`).
 */
advertise_url: string, 
/**
 * URL the Director uses for internal pushes (e.g. `http://host:port`).
 */
internal_url: string, 
/**
 * Maximum concurrent splices across all endpoints on this Cell.
 */
capacity: number, 
/**
 * Currently active splices on this Cell.
 */
active_splices: number, 
/**
 * Endpoints currently registered via Control connections on this Cell.
 */
endpoints: Array<string>, 
/**
 * Whether the Cell is draining.
 */
draining: boolean, 
/**
 * Monotonic Cell process incarnation generated on each startup.
 */
cell_incarnation: string, 
/**
 * Whether the Cell is ready to accept new work (JWKS warm and not draining).
 */
ready: boolean, 
/**
 * Lease ids currently held by live or pending splices on this Cell.
 */
active_lease_ids?: Array<string>, };
