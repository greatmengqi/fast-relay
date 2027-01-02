// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { AdmissionMembership } from "./AdmissionMembership";

/**
 * The admission selector as stored by the Director.
 */
export type AdmissionSelectorView = { 
/**
 * Number of committed selector changes; `0` until an operator applies one.
 */
generation: number, 
/**
 * Attempt that produced this generation.
 */
attempt_id?: string | null, 
/**
 * SHA-256 (hex) of the membership below, to send back as
 * `expected_membership_sha256` with a change decided from it.
 */
membership_sha256: string, 
/**
 * Current membership.
 */
membership: AdmissionMembership, };
