// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `GET /healthz`.
 */
export type HealthResponse = { 
/**
 * Always `"ok"` when the process is serving.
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
