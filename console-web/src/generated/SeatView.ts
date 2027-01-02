// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { SeatState } from "./SeatState";

/**
 * One seated host as a Cell reports it.
 */
export type SeatView = { 
/**
 * Endpoint the host exposes.
 */
endpoint_id: string, 
/**
 * Route epoch of an assigned host; `None` for a directly attached one.
 */
route_epoch?: number | null, 
/**
 * Cell-local generation of the Control connection holding the seat.
 */
generation: number, 
/**
 * Current seat state.
 */
state: SeatState, 
/**
 * When the seat was taken, by the Cell's clock.
 */
joined_at_unix_ms: number, 
/**
 * Hex static public key the host proved it owns.
 */
host_public_key: string, };
