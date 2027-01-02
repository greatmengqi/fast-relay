// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { CellAdmissionState } from "./CellAdmissionState";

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
 * Advertised splice capacity.
 */
capacity: number, 
/**
 * Last reported active splice count.
 */
active_splices: number, 
/**
 * Number of Cell process incarnations seen.
 */
epoch: number, 
/**
 * Whether an operator requested a drain.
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
 * Endpoints seated on this Cell.
 */
endpoints: Array<string>, 
/**
 * Whether the Cell reported itself ready.
 */
ready: boolean, 
/**
 * Which hosts the Cell may be given.
 */
admission_state: CellAdmissionState, 
/**
 * Hosts currently placed on the Cell.
 */
assigned_routes: number, 
/**
 * Maximum hosts the Cell accepts.
 */
max_hosts: number, 
/**
 * When remaining splices are closed, if the Cell drains with a deadline.
 */
drain_deadline_unix_ms?: number | null, 
/**
 * Number of drain and undrain decisions recorded for the Cell.
 */
drain_generation: number, };
