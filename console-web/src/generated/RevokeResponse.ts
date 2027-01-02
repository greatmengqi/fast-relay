// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `POST /v1/admin/revoke`.
 */
export type RevokeResponse = { 
/**
 * Whether any lease was marked revoked or any splice was closed.
 */
revoked: boolean, 
/**
 * Number of leases marked revoked in the store.
 */
revoked_leases: number, 
/**
 * Number of Cells that confirmed the push.
 */
notified_cells: number, 
/**
 * Number of in-flight splices closed by Cells.
 */
kicked_splices: number, 
/**
 * Cells that did not confirm in time; their next heartbeat closes the splices.
 */
unconfirmed_cells?: Array<string>, };
