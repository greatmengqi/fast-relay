// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `GET /healthz` and `GET /readyz`.
 */
export type HealthResponse = { 
/**
 * `"ok"`, or `"unavailable"` when a readiness dependency failed.
 */
status: string, 
/**
 * Serving role (`combined`, `director`, `cell`).
 */
role: string, 
/**
 * Crate version.
 */
version: string, };
