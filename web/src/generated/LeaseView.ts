// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Active lease summary exposed by `/v1/admin/status` for operator consoles.
 */
export type LeaseView = { 
/**
 * Unique lease id (token `jti`).
 */
lease_id: string, 
/**
 * Endpoint authorized by the lease.
 */
endpoint_id: string, 
/**
 * Cell that must receive the splice.
 */
cell_id: string, 
/**
 * Original client subject.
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
expires_at_unix_ms: number, 
/**
 * Number of active splices currently holding this lease on its Cell, when reported.
 */
active_splices?: number | null, };
