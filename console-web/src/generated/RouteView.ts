// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Endpoint → Cell route exposed by `/v1/admin/status`.
 */
export type RouteView = { 
/**
 * Endpoint identifier.
 */
endpoint_id: string, 
/**
 * Current primary Cell.
 */
cell_id: string, 
/**
 * Routing epoch; increments when the primary Cell changes.
 */
epoch: number, };
