// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Request body for `POST /v1/assign`.
 */
export type AssignRequest = { 
/**
 * Endpoint the host wants to expose.
 */
endpoint_id: string, 
/**
 * `true` when the host lost its Control connection and needs a live Cell;
 * `false` for a periodic ticket renewal that must not move a seated host.
 */
reconnect: boolean, };
