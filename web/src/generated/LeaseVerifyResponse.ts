// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Director-internal lease verification response.
 */
export type LeaseVerifyResponse = { 
/**
 * `true` only when the lease exists, is unrevoked, unexpired and matches.
 */
valid: boolean, 
/**
 * Machine readable rejection reason when `valid == false`.
 */
reason?: string | null, };
