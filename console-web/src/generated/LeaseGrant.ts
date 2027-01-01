// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * A lease grant created by the Director.
 */
export type LeaseGrant = { 
/**
 * Unique lease id (also the token `jti`).
 */
lease_id: string, 
/**
 * Endpoint authorized by this lease.
 */
endpoint_id: string, 
/**
 * Cell that must receive the splice.
 */
cell_id: string, 
/**
 * Original client subject from the capability token.
 */
subject: string, 
/**
 * Routing epoch at issue time.
 */
epoch: number, 
/**
 * Issue time in milliseconds since the Unix epoch.
 */
issued_at_unix_ms: number, 
/**
 * Expiry time in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, };
