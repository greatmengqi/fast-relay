// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Director → Cell drain push (`POST /v1/internal/drain`).
 */
export type CellDrainRequest = { 
/**
 * `true` drains the Cell, `false` lifts a drain.
 */
draining: boolean, 
/**
 * Absolute time after which remaining splices are closed.
 */
deadline_unix_ms?: number | null, 
/**
 * Which drain decision this is. It only grows.
 */
generation: number, };
