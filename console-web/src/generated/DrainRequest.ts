// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Admin drain request (`POST /v1/admin/cells/{id}/drain`).
 */
export type DrainRequest = { 
/**
 * Milliseconds after which remaining splices are closed. Absent: the
 * Director's configured default, which may be "never".
 */
grace_ms?: number | null, };
