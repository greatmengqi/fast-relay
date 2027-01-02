// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { LeaseKind } from "./LeaseKind";

/**
 * Cell → Director lease check (`POST /v1/internal/leases/verify`).
 */
export type LeaseVerifyRequest = { 
/**
 * Lease to check.
 */
lease_id: string, 
/**
 * Kind the caller expects.
 */
kind: LeaseKind, 
/**
 * Endpoint the splice targets.
 */
endpoint_id: string, 
/**
 * Cell asking.
 */
cell_id: string, 
/**
 * Route epoch carried by the lease token.
 */
route_epoch: number, };
