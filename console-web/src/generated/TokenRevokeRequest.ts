// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Request body of `POST /v1/admin/tokens/revoke`.
 */
export type TokenRevokeRequest = { 
/**
 * `jti` of the host-base token to revoke.
 */
jti: string, 
/**
 * Expiry of that token (seconds since the Unix epoch); the revocation is kept until then.
 */
expires_at_unix_secs: number, 
/**
 * Human readable reason.
 */
reason: string, };
