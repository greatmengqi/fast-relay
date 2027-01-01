// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Director → Cell revoke push (`POST /v1/internal/revoke`).
 */
export type CellRevokeRequest = { 
/**
 * Revoke/kick everything for this endpoint.
 */
endpoint_id?: string | null, 
/**
 * Revoke/kick the splice holding this lease.
 */
lease_id?: string | null, 
/**
 * Human readable reason.
 */
reason: string, };
