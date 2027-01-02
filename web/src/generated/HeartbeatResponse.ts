// GENERATED CODE! DO NOT MODIFY BY HAND!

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
 * Director wall clock in milliseconds since the Unix epoch.
 */
server_time_unix_ms: number, 
/**
 * Authoritative absolute drain deadline in milliseconds since the Unix epoch.
 */
drain_deadline_ms?: number | null, };
