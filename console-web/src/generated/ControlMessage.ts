// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { AuthRefreshOutcome } from "./AuthRefreshOutcome";
import type { SeatState } from "./SeatState";

/**
 * Messages exchanged over the host ↔ Cell Control WebSocket.
 */
export type ControlMessage = { "type": "hello", 
/**
 * Protocol version.
 */
protocol_version: number, 
/**
 * Endpoint the host is exposing.
 */
endpoint_id: string, 
/**
 * Hex static X25519 public key the host will prove it owns.
 */
host_public_key: string, 
/**
 * Generation of the seat this connection replaces, if the host had one.
 */
previous_generation?: number | null, } | { "type": "host_challenge", 
/**
 * Identifier of this challenge.
 */
challenge_id: string, 
/**
 * Challenging Cell.
 */
cell_id: string, 
/**
 * WebSocket origin the Cell expects the host to have dialled.
 */
cell_origin: string, 
/**
 * Hex random nonce.
 */
nonce: string, 
/**
 * Challenge issue time.
 */
issued_at_unix_ms: number, 
/**
 * Challenge expiry.
 */
expires_at_unix_ms: number, 
/**
 * Hex Noise message.
 */
message: string, } | { "type": "host_challenge_ack", 
/**
 * Challenge being answered.
 */
challenge_id: string, 
/**
 * Hex Noise message.
 */
message: string, } | { "type": "hello_ack", 
/**
 * Protocol version.
 */
protocol_version: number, 
/**
 * Cell identifier.
 */
cell_id: string, 
/**
 * Registered endpoint.
 */
endpoint_id: string, 
/**
 * Suggested keepalive ping interval.
 */
heartbeat_interval_ms: number, 
/**
 * Generation of this seat on the Cell.
 */
generation: number, 
/**
 * When the presented credential stops authorizing new work.
 */
auth_expires_at_unix_ms: number, } | { "type": "open_splice", 
/**
 * Splice identifier chosen by the dialer.
 */
splice_id: string, 
/**
 * Endpoint being accessed.
 */
endpoint_id: string, 
/**
 * Lease authorizing the splice.
 */
lease_id: string, 
/**
 * How long the Cell waits for the host to join.
 */
expires_at_unix_ms: number, 
/**
 * One-time ticket the host presents to join.
 */
conn_ticket: string, 
/**
 * Seat generation the ticket was issued under.
 */
generation: number, } | { "type": "auth_refresh", 
/**
 * Fresh token for the same subject and endpoint.
 */
token: string, } | { "type": "auth_refresh_ack", 
/**
 * What the Cell decided.
 */
outcome: AuthRefreshOutcome, 
/**
 * When the seat's credential now expires.
 */
auth_expires_at_unix_ms: number, 
/**
 * Seat state after the refresh.
 */
state: SeatState, } | { "type": "drain", 
/**
 * Time left before the Cell closes remaining splices, if bounded.
 */
grace_ms?: number | null, } | { "type": "revoke", 
/**
 * Revoked endpoint, if the revocation was endpoint-wide.
 */
endpoint_id?: string | null, 
/**
 * Revoked lease, if the revocation was lease-specific.
 */
lease_id?: string | null, 
/**
 * Human readable reason.
 */
reason: string, } | { "type": "error", 
/**
 * Stable error code.
 */
code: string, 
/**
 * Human readable message.
 */
message: string, };
