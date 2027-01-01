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
 * Unique token / lease identifier.
 */
jti: string, 
/**
 * Capability granted by this token.
 */
scope: TokenScope, 
/**
 * Endpoint this token is bound to (required for client, host and lease scopes).
 */
endpoint?: string | null, 
/**
 * Cell this token is bound to (set on lease tokens).
 */
cell_id?: string | null, 
/**
 * Routing epoch this lease was issued under (set on lease tokens).
 */
route_epoch?: number | null, };
