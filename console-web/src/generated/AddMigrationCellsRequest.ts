// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Request body of `POST /v1/admin/admission/cells`.
 */
export type AddMigrationCellsRequest = { 
/**
 * Idempotency key of this change.
 */
attempt_id: string, 
/**
 * Generation the caller read before deciding.
 */
expected_generation: number, 
/**
 * New Cell ids to admit as `migration_only`.
 */
cell_ids: Array<string>, };
