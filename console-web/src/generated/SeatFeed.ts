// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { SeatChange } from "./SeatChange";
import type { SeatView } from "./SeatView";

/**
 * A page of a Cell's seat feed, carried inside every heartbeat.
 */
export type SeatFeed = { 
/**
 * Identifier of the Cell process; a restart changes it.
 */
incarnation: string, 
/**
 * Sequence number of the latest change covered by this page.
 */
seq: number, 
/**
 * Full snapshot of every seat. When present, `changes` is ignored.
 */
full?: Array<SeatView> | null, 
/**
 * Changes after the cursor the Director last acknowledged.
 */
changes?: Array<SeatChange>, };
