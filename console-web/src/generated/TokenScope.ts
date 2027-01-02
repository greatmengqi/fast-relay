// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * The capability granted by a token, with everything it is bound to.
 */
export type TokenScope = { "kind": "client_connect", 
/**
 * Endpoint the dialer may reach.
 */
endpoint: string, } | { "kind": "host_base", 
/**
 * Endpoint the host may expose.
 */
endpoint: string, } | { "kind": "host_assigned", 
/**
 * Endpoint the host exposes.
 */
endpoint: string, 
/**
 * The only Cell that accepts this ticket.
 */
cell_id: string, 
/**
 * Route epoch the ticket was issued for.
 */
route_epoch: number, } | { "kind": "dialer_lease", 
/**
 * Lease identifier recorded by the Director.
 */
lease_id: string, 
/**
 * Endpoint the lease authorizes.
 */
endpoint: string, 
/**
 * The only Cell that accepts this lease.
 */
cell_id: string, 
/**
 * Route epoch at issue time.
 */
route_epoch: number, } | { "kind": "admin" };
