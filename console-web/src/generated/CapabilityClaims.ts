// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { TokenScope } from "./TokenScope";

/**
 * Claims embedded in every fast-relay capability token.
 */
export type CapabilityClaims = { 
/**
 * Token issuer (always [`TOKEN_ISSUER`]).
 */
iss: string, 
/**
 * Subject: client id, host id, original subject for leases, or operator id.
 */
sub: string, 
/**
 * Issued-at timestamp (seconds since Unix epoch).
 */
iat: number, 
/**
 * Expiry timestamp (seconds since Unix epoch).
 */
exp: number, 
/**
 * Unique token identifier (revocation handle for host-base tokens).
 */
jti: string, 
/**
 * Capability granted by this token.
 */
scope: TokenScope, };
