// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Successful response of `POST /v1/assign`.
 */
export type AssignResponse = { 
/**
 * Endpoint assigned to the host.
 */
endpoint_id: string, 
/**
 * Healthiest, least-loaded non-draining Cell chosen by the Director.
 */
cell_id: string, 
/**
 * WebSocket base URL of the assigned Cell.
 */
cell_ws_url: string, 
/**
 * Routing epoch assigned to this host registration.
 */
route_epoch: number, 
/**
 * Expiry of the assigned HostControl ticket in milliseconds since the Unix epoch.
 */
expires_at_unix_ms: number, 
/**
 * Short-lived HostControl capability token bound to endpoint, cell and route epoch.
 */
token: string, };
