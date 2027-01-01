// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Director-internal lease verification request (`POST /v1/internal/leases/verify`).
 */
export type LeaseVerifyRequest = { 
/**
 * Lease id to verify.
 */
lease_id: string, 
/**
 * Endpoint the splice claims to target.
 */
endpoint_id: string, 
/**
 * Cell asking for verification.
 */
cell_id: string, 
/**
 * Routing epoch carried by the lease token; must match the latest route epoch.
 */
route_epoch?: number | null, };
