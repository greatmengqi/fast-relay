// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Admin revoke request (`POST /v1/admin/revoke`).
 */
export type RevokeRequest = { 
/**
 * Revoke every lease and in-flight splice belonging to this endpoint.
 */
endpoint_id?: string | null, 
/**
 * Revoke a single lease and its in-flight splice.
 */
lease_id?: string | null, 
/**
 * Human readable reason recorded in the revocation log.
 */
reason: string, };
