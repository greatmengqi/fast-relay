// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of the admin drain and undrain endpoints.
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
 * Whether the Cell confirmed the internal push.
 */
notified_cell: boolean, 
/**
 * When remaining splices are closed, if the drain has a deadline.
 */
drain_deadline_unix_ms?: number | null, 
/**
 * Splices the Cell last reported as active.
 */
active_splices: number, 
/**
 * Unexpired, unrevoked splice leases bound to the Cell.
 */
active_leases: number, 
/**
 * Which drain decision this answer records.
 */
drain_generation: number, };
