// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Successful response of `POST /v1/assign`.
 */
export type AssignResponse = { 
/**
 * Endpoint that was placed.
 */
endpoint_id: string, 
/**
 * Cell the host must connect to.
 */
cell_id: string, 
/**
 * WebSocket base URL of that Cell.
 */
cell_ws_url: string, 
/**
 * Route epoch of the placement.
 */
route_epoch: number, 
/**
 * Cell-bound control ticket (`host_assigned` scope).
 */
token: string, 
/**
 * Ticket expiry in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, };
