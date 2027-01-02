// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `POST /v1/admin/cells/{id}/drain`.
 */
export type DrainResponse = { 
/**
 * Cell identifier.
 */
cell_id: string, 
/**
 * Whether the Cell is now draining.
 */
draining: boolean, 
/**
 * Whether the Cell accepted the internal drain push.
 */
notified_cell: boolean, 
/**
 * Active splices on the Cell when drain was requested.
 */
active_splices: number, 
/**
 * Active leases known to the Director for this Cell.
 */
active_leases: number, 
/**
 * Active leases without a matching in-flight splice on the Cell.
 */
stale_leases: number, };
