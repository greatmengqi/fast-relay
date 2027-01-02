// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * A splice a Cell is currently carrying, reported for revocation reconciliation.
 */
export type ActiveLease = { 
/**
 * Lease the splice was admitted under.
 */
lease_id: string, 
/**
 * Endpoint of the splice.
 */
endpoint_id: string, 
/**
 * Issue time of the lease, as the Director reported it at admission.
 */
issued_at_unix_ms: number, };
