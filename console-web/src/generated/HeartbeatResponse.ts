// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { FencedSeat } from "./FencedSeat";

/**
 * Director → Cell heartbeat acknowledgement.
 */
export type HeartbeatResponse = { 
/**
 * Always `true` on success.
 */
ok: boolean, 
/**
 * Director's authoritative draining flag for the Cell.
 */
draining: boolean, 
/**
 * When remaining splices are closed, if the drain has a deadline.
 */
drain_deadline_unix_ms?: number | null, 
/**
 * Which drain decision `draining` and the deadline are. A Cell ignores an
 * answer whose generation is below one it already applied.
 */
drain_generation: number, 
/**
 * Director wall clock in milliseconds since the Unix epoch.
 */
server_time_unix_ms: number, 
/**
 * The Director could not apply the seat page; send a full snapshot next.
 */
seat_resync_required: boolean, 
/**
 * Reported splices whose lease or endpoint has been revoked.
 */
revoked_lease_ids?: Array<string>, 
/**
 * Reported seats that a newer placement elsewhere outranks.
 */
fenced_seats?: Array<FencedSeat>, };
