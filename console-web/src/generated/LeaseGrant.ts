// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { LeaseKind } from "./LeaseKind";

/**
 * A lease recorded by the Director.
 */
export type LeaseGrant = { 
/**
 * Unique lease id.
 */
lease_id: string, 
/**
 * What the lease authorizes.
 */
kind: LeaseKind, 
/**
 * Endpoint authorized by this lease.
 */
endpoint_id: string, 
/**
 * Cell the lease is bound to.
 */
cell_id: string, 
/**
 * Subject of the credential the lease was issued to.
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
