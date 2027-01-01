// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `POST /v1/admin/revoke`.
 */
export type RevokeResponse = { 
/**
 * Whether any lease was unambiguously affected or pushed.
 */
revoked: boolean, 
/**
 * Number of leases marked revoked in the store.
 */
revoked_leases: number, 
/**
 * Number of Cells successfully notified.
 */
notified_cells: number, 
/**
 * Number of in-flight splices kicked by Cells.
 */
kicked_splices: number, };
