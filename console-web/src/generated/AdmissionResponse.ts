// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { AdmissionSelectorView } from "./AdmissionSelectorView";

/**
 * Response of the admission endpoints.
 */
export type AdmissionResponse = { 
/**
 * `false` when this attempt had already been committed.
 */
changed: boolean, 
/**
 * Selector after the call.
 */
selector: AdmissionSelectorView, };
