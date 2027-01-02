// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `POST /v1/pair/refresh`.
 */
export type PairRefreshResponse = { 
/**
 * Fresh short-lived capability JWT.
 */
token: string, 
/**
 * Token expiry in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, 
/**
 * Replacement rolling resume secret, present only when the Director rotated or recovered.
 */
resume?: string | null, 
/**
 * Version of the replacement rolling resume secret.
 */
resume_ver?: number | null, };
