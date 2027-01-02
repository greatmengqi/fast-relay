// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { SeatState } from "./SeatState";

/**
 * Endpoint → Cell route exposed by `/v1/admin/status`.
 */
export type RouteView = { 
/**
 * Endpoint identifier.
 */
endpoint_id: string, 
/**
 * Cell the endpoint is placed on.
 */
cell_id: string, 
/**
 * Route epoch; increments whenever the placement changes.
 */
epoch: number, 
/**
 * State of the host's seat, when the Cell reports one.
 */
seat_state?: SeatState | null, 
/**
 * Hex static public key the seated host proved it owns.
 */
host_public_key?: string | null, };
