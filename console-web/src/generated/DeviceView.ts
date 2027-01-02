// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { DeviceRole } from "./DeviceRole";

/**
 * A paired device without key material.
 */
export type DeviceView = { 
/**
 * Device identifier.
 */
device_id: string, 
/**
 * Device role.
 */
role: DeviceRole, 
/**
 * Endpoint the device is paired to.
 */
endpoint_id: string, 
/**
 * Operator-supplied label.
 */
label?: string | null, 
/**
 * Host public key pinned for the endpoint.
 */
pinned_host_pubkey?: string | null, 
/**
 * Version of the current rolling resume key.
 */
current_ver: number, 
/**
 * Expiry of the current rolling resume key in milliseconds since the Unix epoch.
 */
current_exp_unix_ms: number, 
/**
 * Version of the grace rolling resume key, `0` when none is held.
 */
grace_ver: number, 
/**
 * Expiry of the grace rolling resume key, when one is held.
 */
grace_exp_unix_ms?: number | null, 
/**
 * Time of the last rotation in milliseconds since the Unix epoch.
 */
last_rotated_at_unix_ms: number, 
/**
 * Pairing time in milliseconds since the Unix epoch.
 */
created_at_unix_ms: number, 
/**
 * Last successful refresh or rotation in milliseconds since the Unix epoch.
 */
last_seen_at_unix_ms: number, 
/**
 * Revocation time in milliseconds since the Unix epoch, when revoked.
 */
revoked_at_unix_ms?: number | null, };
