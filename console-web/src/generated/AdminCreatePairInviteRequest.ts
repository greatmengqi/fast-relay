// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { DeviceRole } from "./DeviceRole";

/**
 * Request body of `POST /v1/admin/pair/invites`.
 */
export type AdminCreatePairInviteRequest = { 
/**
 * Role the invite pairs.
 */
role: DeviceRole, 
/**
 * Endpoint the paired device belongs to.
 */
endpoint_id: string, 
/**
 * Host public key to pin for a Client invite. Absent: use the endpoint's
 * current host pin. Must be absent for a Host invite.
 */
pinned_host_pubkey?: string | null, 
/**
 * Optional operator-supplied label.
 */
label?: string | null, 
/**
 * Optional invite lifetime in seconds. Absent: the Director's configured default.
 */
ttl_secs?: number | null, };
