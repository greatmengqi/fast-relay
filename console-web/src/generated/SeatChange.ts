// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { SeatChangeKind } from "./SeatChangeKind";
import type { SeatView } from "./SeatView";

/**
 * One entry of a Cell's seat change log.
 */
export type SeatChange = { 
/**
 * Position in the Cell's change log (contiguous within an incarnation).
 */
seq: number, 
/**
 * What happened.
 */
kind: SeatChangeKind, 
/**
 * Seat after the change (for `leave`: the seat that ended).
 */
seat: SeatView, 
/**
 * WebSocket close code of the Control connection, on `leave`.
 */
close_code?: number | null, };
