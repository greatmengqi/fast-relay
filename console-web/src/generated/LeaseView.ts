// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { LeaseKind } from "./LeaseKind";

/**
 * Active lease summary exposed by `/v1/admin/status`.
 */
export type LeaseView = { 
/**
 * Unique lease id.
 */
lease_id: string, 
/**
 * What the lease authorizes.
 */
kind: LeaseKind, 
/**
 * Endpoint authorized by the lease.
 */
endpoint_id: string, 
/**
 * Cell the lease is bound to.
 */
cell_id: string, 
/**
 * Subject the lease was issued to.
 */
subject: string, 
/**
 * Route epoch at issue time.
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
