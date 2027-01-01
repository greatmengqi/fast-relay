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
notified_cell: boolean, };
