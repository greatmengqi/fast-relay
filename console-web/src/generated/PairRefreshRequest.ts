// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Request body of `POST /v1/pair/refresh`.
 */
export type PairRefreshRequest = { 
/**
 * Device whose short-lived token should be renewed.
 */
device_id: string, 
/**
 * Current or grace rolling resume secret held by the device.
 */
resume: string, };
