// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { DeviceRole } from "./DeviceRole";
import type { PairInviteState } from "./PairInviteState";

/**
 * A pairing invite without its plaintext code or hash.
 */
export type PairInviteView = { 
/**
 * Stable invite identifier.
 */
invite_id: string, 
/**
 * Role the invite pairs.
 */
role: DeviceRole, 
/**
 * Endpoint the invite targets.
 */
endpoint_id: string, 
/**
 * Host public key pinned by the invite, when fixed at creation.
 */
pinned_host_pubkey?: string | null, 
/**
 * Optional device label.
 */
label?: string | null, 
/**
 * Creation time in milliseconds since the Unix epoch.
 */
created_at_unix_ms: number, 
/**
 * Expiry time in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, 
/**
 * Redemption time in milliseconds since the Unix epoch, when used.
 */
used_at_unix_ms?: number | null, 
/**
 * Current lifecycle state.
 */
state: PairInviteState, };
