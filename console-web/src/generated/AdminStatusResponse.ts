// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { CellView } from "./CellView";
import type { LeaseView } from "./LeaseView";
import type { RouteView } from "./RouteView";

/**
 * Response body of `GET /v1/admin/status`.
 */
export type AdminStatusResponse = { 
/**
 * Server role (`combined`, `director`, `cell`).
 */
role: string, 
/**
 * Server version.
 */
version: string, 
/**
 * Server wall clock in milliseconds since the Unix epoch.
 */
server_time_unix_ms: number, 
/**
 * Known Cells.
 */
cells: Array<CellView>, 
/**
 * Endpoint routes.
 */
routes: Array<RouteView>, 
/**
 * Active leases known to the Director.
 */
active_leases: number, 
/**
 * Total revocations recorded.
 */
revocations_total: number, 
/**
 * Active lease details for operator consoles.
 */
leases?: Array<LeaseView>, };
