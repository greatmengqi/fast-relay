// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Successful response of `POST /v1/resolve`.
 */
export type ResolveResponse = { 
/**
 * Endpoint that was resolved.
 */
endpoint_id: string, 
/**
 * Cell holding the host's seat.
 */
cell_id: string, 
/**
 * WebSocket base URL of that Cell.
 */
cell_url: string, 
/**
 * Lease identifier bound to the signed lease token.
 */
lease_id: string, 
/**
 * Short-TTL lease token accepted by the Cell's splice endpoint.
 */
lease_token: string, 
/**
 * Lease expiry in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, 
/**
 * Route epoch of the endpoint.
 */
epoch: number, };
