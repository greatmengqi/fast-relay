// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { DeviceRole } from "./DeviceRole";

/**
 * Successful creation of a pairing invite, including the one-time plaintext code.
 */
export type PairInviteCreatedResponse = { 
/**
 * Stable invite identifier for listing.
 */
invite_id: string, 
/**
 * One-time invite code. Never shown again.
 */
code: string, 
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
 * Optional label applied to the paired device.
 */
label?: string | null, 
/**
 * Creation time in milliseconds since the Unix epoch.
 */
created_at_unix_ms: number, 
/**
 * Expiry time in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, };
