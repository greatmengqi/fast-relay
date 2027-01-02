// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { AdmissionMembership } from "./AdmissionMembership";

/**
 * Request body of `POST /v1/admin/admission`.
 */
export type ApplyAdmissionRequest = { 
/**
 * Idempotency key of this change (8..=128 chars of `[A-Za-z0-9_-]`).
 */
attempt_id: string, 
/**
 * Generation the caller read before deciding.
 */
expected_generation: number, 
/**
 * SHA-256 (hex) of the membership the caller read; required at generation 0.
 */
expected_membership_sha256?: string | null, 
/**
 * Complete membership to install.
 */
membership: AdmissionMembership, };
