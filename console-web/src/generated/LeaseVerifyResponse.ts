// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { LeaseVerdict } from "./LeaseVerdict";

/**
 * Director's answer to a lease check.
 */
export type LeaseVerifyResponse = { 
/**
 * Outcome of the check.
 */
verdict: LeaseVerdict, 
/**
 * Issue time of the lease, present when `verdict` is `valid`.
 */
issued_at_unix_ms?: number | null, };
