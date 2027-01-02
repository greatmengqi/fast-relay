// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Response body of `POST /v1/admin/devices/{device_id}/revoke`.
 */
export type DeviceRevokeResponse = { 
/**
 * Device the request targeted.
 */
device_id: string, 
/**
 * `false` when the device had already been revoked.
 */
revoked: boolean, };
