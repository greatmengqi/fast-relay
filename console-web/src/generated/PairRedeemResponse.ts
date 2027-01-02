// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { DeviceRole } from "./DeviceRole";

/**
 * Response body of `POST /v1/pair/redeem`.
 */
export type PairRedeemResponse = { 
/**
 * Identifier of the newly paired device.
 */
device_id: string, 
/**
 * Role the device was paired for.
 */
role: DeviceRole, 
/**
 * Endpoint the device is paired to.
 */
endpoint_id: string, 
/**
 * Host public key pinned for the endpoint, when one is known.
 */
pinned_host_pubkey?: string | null, 
/**
 * Operator-supplied device label.
 */
label?: string | null, 
/**
 * Short-lived capability JWT for the device's role.
 */
token: string, 
/**
 * Token expiry in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, 
/**
 * Initial rolling resume secret.
 */
resume: string, 
/**
 * Version of the initial rolling resume secret.
 */
resume_ver: number, };
