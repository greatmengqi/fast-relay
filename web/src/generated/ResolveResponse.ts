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
 * Cell chosen by the Director.
 */
cell_id: string, 
/**
 * WebSocket base URL of the chosen Cell (e.g. `ws://127.0.0.1:9101`).
 */
cell_url: string, 
/**
 * Lease identifier bound to the signed lease token.
 */
lease_id: string, 
/**
 * Short-TTL ES256 lease token accepted by the Cell's splice endpoint.
 */
lease_token: string, 
/**
 * Lease expiry in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, 
/**
 * Routing epoch for the endpoint (increments when the route moves).
 */
epoch: number, };
