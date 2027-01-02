// GENERATED CODE! DO NOT MODIFY BY HAND!
import type { AdmissionSelectorView } from "./AdmissionSelectorView";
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
 * Unexpired, unrevoked splice leases.
 */
active_leases: number, 
/**
 * Unexpired, unrevoked host control tickets.
 */
active_host_tickets: number, 
/**
 * Revocations currently retained.
 */
revocations_total: number, 
/**
 * Active lease details for operator consoles.
 */
leases?: Array<LeaseView>, 
/**
 * Admission selector.
 */
admission: AdmissionSelectorView, };
