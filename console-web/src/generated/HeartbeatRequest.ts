// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { ActiveLease } from "./ActiveLease";
import type { SeatFeed } from "./SeatFeed";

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
 * URL dialers and hosts use to reach the Cell data plane.
 */
advertise_url: string, 
/**
 * URL the Director uses for internal pushes.
 */
internal_url: string, 
/**
 * Maximum concurrent splices on this Cell (non-zero).
 */
capacity: number, 
/**
 * Maximum hosts this Cell accepts (non-zero).
 */
max_hosts: number, 
/**
 * Currently active splices on this Cell.
 */
active_splices: number, 
/**
 * Whether the Cell can verify credentials and serve traffic.
 */
ready: boolean, 
/**
 * Page of the Cell's seat feed.
 */
seats: SeatFeed, 
/**
 * A bounded window of the splices the Cell is carrying.
 */
active_leases?: Array<ActiveLease>, };
