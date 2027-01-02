// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Director → Cell revoke push (`POST /v1/internal/revoke`).
 */
export type CellRevokeRequest = { 
/**
 * Close everything for this endpoint.
 */
endpoint_id?: string | null, 
/**
 * Close the splice holding this lease.
 */
lease_id?: string | null, 
/**
 * Human readable reason.
 */
reason: string, };
