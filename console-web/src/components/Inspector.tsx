import { useEffect, useState } from "react";
import { X } from "lucide-react";
import type {
  AdminStatusResponse,
  CellView,
  DrainResponse,
  LeaseView,
  RevokeResponse,
} from "../generated";
import { formatAge, formatClock, formatCount, formatTtl, tailId } from "../format";
import type { Selection } from "../types";

type ActionFeedback =
  | { kind: "drain"; cellId: string; response: DrainResponse }
  | { kind: "revoke"; target: string; response: RevokeResponse }
  | { kind: "error"; message: string };

interface RevokeTargetRequest {
  endpointId?: string;
  leaseId?: string;
  reason: string;
}

interface InspectorProps {
  status: AdminStatusResponse;
  selection: Selection;
  onClose: () => void;
  onDrain: (cellId: string, deadlineMs?: number) => Promise<DrainResponse>;
  onRevoke: (target: RevokeTargetRequest) => Promise<RevokeResponse>;
}

const DEFAULT_REASON = "operator_requested";

export function Inspector({
  status,
  selection,
  onClose,
  onDrain,
  onRevoke,
}: InspectorProps) {
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<ActionFeedback | null>(null);
  const [deadlineMs, setDeadlineMs] = useState("");
  const [drainArmed, setDrainArmed] = useState(false);
  const [revokeArmed, setRevokeArmed] = useState(false);
  const [reason, setReason] = useState(DEFAULT_REASON);

  useEffect(() => {
    setFeedback(null);
    setDrainArmed(false);
    setRevokeArmed(false);
    setDeadlineMs("");
    setReason(DEFAULT_REASON);
  }, [selection.id, selection.kind]);

  const leases = status.leases ?? [];
  const selectedLease: LeaseView | undefined =
    selection.kind === "lease"
      ? leases.find((lease) => lease.lease_id === selection.id)
      : undefined;
  const endpointId =
    selection.kind === "endpoint"
      ? selection.id
      : selection.kind === "lease"
        ? selectedLease?.endpoint_id
        : undefined;
  const cellId =
    selection.kind === "cell"
      ? selection.id
      : selection.kind === "lease"
        ? selectedLease?.cell_id
        : endpointId
          ? selectedRouteCell(status, endpointId)
          : undefined;
  const selectedCell: CellView | undefined = cellId
    ? status.cells.find((cell) => cell.cell_id === cellId)
    : undefined;

  const cellStateClass = selectedCell
    ? !selectedCell.healthy
      ? "unhealthy"
      : selectedCell.draining
        ? "draining"
        : "healthy"
    : "unhealthy";
  const cellStateLabel = selectedCell
    ? !selectedCell.healthy
      ? "UNHEALTHY"
      : selectedCell.draining
        ? "DRAINING"
        : "HEALTHY"
    : selection.kind === "endpoint"
      ? "UNROUTED"
      : "UNKNOWN";
  const statusClass =
    selection.kind === "lease"
      ? selectedLease
        ? cellStateClass
        : "unhealthy"
      : cellStateClass;
  const statusLabel =
    selection.kind === "lease"
      ? selectedLease
        ? selectedCell?.draining
          ? "DRAINING"
          : selectedCell && !selectedCell.healthy
            ? "UNHEALTHY"
            : "ACTIVE"
        : "REVOKED"
      : cellStateLabel;

  async function executeDrain(cellIdToDrain: string): Promise<void> {
    const trimmed = deadlineMs.trim();
    let parsedDeadline: number | undefined;
    if (trimmed.length > 0) {
      const parsed = Number(trimmed);
      if (!Number.isFinite(parsed) || parsed < 0) {
        setFeedback({ kind: "error", message: "deadline_ms must be a non-negative integer" });
        return;
      }
      parsedDeadline = Math.round(parsed);
    }
    setBusy(true);
    try {
      const response = await onDrain(cellIdToDrain, parsedDeadline);
      setFeedback({ kind: "drain", cellId: cellIdToDrain, response });
      setDrainArmed(false);
    } catch (error) {
      setFeedback({
        kind: "error",
        message: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setBusy(false);
    }
  }

  async function executeRevoke(target: RevokeTargetRequest): Promise<void> {
    const label = target.leaseId
      ? `lease ${tailId(target.leaseId, 8)}`
      : `endpoint ${target.endpointId ?? ""}`;
    setBusy(true);
    try {
      const response = await onRevoke(target);
      setFeedback({ kind: "revoke", target: label, response });
      setRevokeArmed(false);
    } catch (error) {
      setFeedback({
        kind: "error",
        message: error instanceof Error ? error.message : String(error),
      });
    } finally {
      setBusy(false);
    }
  }

  const title =
    selection.kind === "cell"
      ? "CELL TELEMETRY"
      : selection.kind === "endpoint"
        ? "ENDPOINT ROUTE"
        : "ACTIVE LEASE";

  return (
    <aside className="inspector-panel" aria-label="Node inspector">
      <div className="inspector-header">
        <div>
          <div className="micro-label accent-cyan">NODE INSPECTOR</div>
          <div className="inspector-title">{title}</div>
        </div>
        <button className="icon-button flex items-center justify-center" onClick={onClose} aria-label="Close inspector">
          <X className="h-3.5 w-3.5" />
        </button>
      </div>

      <div className="inspector-scroll">
        <div className="inspector-identity">
          <div className="identity-row">
            <span className={`type-chip ${selection.kind}`}>
              {selection.kind === "cell"
                ? "CELL"
                : selection.kind === "endpoint"
                  ? "ENDPOINT"
                  : "LEASE"}
            </span>
            <span className={`status-chip ${statusClass}`}>
              <i className="status-dot" />
              {statusLabel}
            </span>
          </div>
          <div className="identity-name">{selection.id}</div>
          {selection.kind === "cell" && selectedCell && (
            <div className="identity-sub">
              {selectedCell.advertise_url} · epoch {selectedCell.epoch}
            </div>
          )}
          {selection.kind === "endpoint" && (
            <div className="identity-sub">
              route → {selectedRouteCell(status, selection.id) ?? "unrouted"} · epoch{" "}
              {selectedRouteEpoch(status, selection.id) ?? 0}
            </div>
          )}
          {selection.kind === "lease" && (
            <div className="identity-sub">
              {selectedLease
                ? `${selectedLease.endpoint_id} → ${selectedLease.cell_id} · ${selectedLease.subject}`
                : "lease no longer present in active status snapshot"}
            </div>
          )}
        </div>

        {selection.kind === "cell" && selectedCell && (
          <>
            <section className="inspector-section">
              <div className="section-heading">
                <span>CELL DETAILS</span>
                <span className="section-meta">last beat {formatAge(selectedCell.last_heartbeat_unix_ms)}</span>
              </div>
              <div className="detail-grid">
                <div className="detail-cell">
                  <span className="detail-label">ACTIVE SPLICES</span>
                  <span className="detail-value">{formatCount(selectedCell.active_splices)}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">CAPACITY</span>
                  <span className="detail-value">{formatCount(selectedCell.capacity)}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">ENDPOINTS</span>
                  <span className="detail-value">{selectedCell.endpoints.length}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">EPOCH</span>
                  <span className="detail-value">{selectedCell.epoch}</span>
                </div>
              </div>
              <div className="load-meter">
                <div className="load-meter-head">
                  <span>LOAD FACTOR</span>
                  <span>
                    {selectedCell.capacity > 0
                      ? ((selectedCell.active_splices / selectedCell.capacity) * 100).toFixed(1)
                      : "0.0"}
                    %
                  </span>
                </div>
                <div className="load-meter-track">
                  <div
                    className={`load-meter-fill ${statusClass}`}
                    style={{
                      width: `${Math.min(
                        100,
                        selectedCell.capacity > 0
                          ? (selectedCell.active_splices / selectedCell.capacity) * 100
                          : 0,
                      )}%`,
                    }}
                  />
                </div>
              </div>
              <div className="endpoint-listing">
                <span className="detail-label">REGISTERED ENDPOINTS</span>
                <div className="tag-row">
                  {selectedCell.endpoints.length === 0 && (
                    <span className="muted-text">no endpoints registered</span>
                  )}
                  {selectedCell.endpoints.map((endpoint) => (
                    <span className="tag-chip" key={endpoint}>
                      {endpoint}
                    </span>
                  ))}
                </div>
              </div>
            </section>

            <section className="inspector-section danger-section">
              <div className="section-heading">
                <span>DRAIN CELL</span>
                <span className="section-meta">POST /v1/admin/cells/{tailId(selectedCell.cell_id, 10)}/drain</span>
              </div>
              <p className="section-copy">
                Route new resolves away from this Cell. Active splices are closed after the optional
                grace deadline.
              </p>
              <label className="field-label" htmlFor="drain-deadline">
                DEADLINE_MS <span className="field-optional">optional</span>
              </label>
              <input
                id="drain-deadline"
                className="text-input"
                inputMode="numeric"
                placeholder="5000"
                value={deadlineMs}
                onChange={(event) => setDeadlineMs(event.target.value)}
                disabled={busy}
              />
              {!drainArmed ? (
                <button
                  className="button amber-outline"
                  disabled={busy}
                  onClick={() => setDrainArmed(true)}
                >
                  {busy ? "WORKING…" : "DRAIN CELL"}
                </button>
              ) : (
                <div className="confirm-box amber">
                  <div className="confirm-title">SECOND CONFIRMATION REQUIRED</div>
                  <div className="confirm-copy">
                    Mark <strong>{selectedCell.cell_id}</strong> draining
                    {deadlineMs.trim() ? ` with ${deadlineMs.trim()}ms grace` : " immediately"}?
                  </div>
                  <div className="confirm-actions">
                    <button
                      className="button amber-solid"
                      disabled={busy}
                      onClick={() => void executeDrain(selectedCell.cell_id)}
                    >
                      {busy ? "DRAINING…" : "CONFIRM DRAIN"}
                    </button>
                    <button
                      className="button ghost"
                      disabled={busy}
                      onClick={() => setDrainArmed(false)}
                    >
                      CANCEL
                    </button>
                  </div>
                </div>
              )}
            </section>
          </>
        )}

        {selection.kind === "endpoint" && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>ROUTE STATE</span>
              <span className="section-meta">
                {leases.filter((lease) => lease.endpoint_id === selection.id).length} active leases
              </span>
            </div>
            <div className="detail-grid">
              <div className="detail-cell">
                <span className="detail-label">PRIMARY CELL</span>
                <span className="detail-value small">
                  {selectedRouteCell(status, selection.id) ?? "—"}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">ROUTING EPOCH</span>
                <span className="detail-value">{selectedRouteEpoch(status, selection.id) ?? 0}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">ACTIVE SPLICES</span>
                <span className="detail-value">
                  {leases.filter((lease) => lease.endpoint_id === selection.id).length}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">LINK STATE</span>
                <span className="detail-value small">
                  {selectedCell ? cellStateLabel : "UNROUTED"}
                </span>
              </div>
            </div>
          </section>
        )}

        {selection.kind === "lease" && selectedLease && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>LEASE DETAILS</span>
              <span className="section-meta">
                exp {formatClock(selectedLease.expires_at_unix_ms)} · ttl{" "}
                {formatTtl(selectedLease.expires_at_unix_ms, status.server_time_unix_ms)}
              </span>
            </div>
            <div className="detail-grid">
              <div className="detail-cell">
                <span className="detail-label">SUBJECT</span>
                <span className="detail-value small">{selectedLease.subject}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">CELL</span>
                <span className="detail-value small">{selectedLease.cell_id}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">ENDPOINT</span>
                <span className="detail-value small">{selectedLease.endpoint_id}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">EPOCH</span>
                <span className="detail-value">{selectedLease.epoch}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">ISSUED</span>
                <span className="detail-value small">
                  {formatClock(selectedLease.issued_at_unix_ms)}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">EXPIRES</span>
                <span className="detail-value small">
                  {formatClock(selectedLease.expires_at_unix_ms)}
                </span>
              </div>
            </div>
          </section>
        )}

        {selection.kind === "lease" && !selectedLease && (
          <section className="inspector-section">
            <div className="muted-text">
              This lease is not present in the current active snapshot. It was revoked or expired.
            </div>
          </section>
        )}

        {selection.kind === "cell" && selectedCell && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>ACTIVE LEASES ON CELL</span>
              <span className="section-meta">
                {leases.filter((lease) => lease.cell_id === selectedCell.cell_id).length} leases
              </span>
            </div>
            <LeaseRows
              leases={leases.filter((lease) => lease.cell_id === selectedCell.cell_id)}
              busy={busy}
              onRevoke={(leaseId) =>
                void executeRevoke({ leaseId, reason: reason.trim() || DEFAULT_REASON })
              }
            />
          </section>
        )}

        {selection.kind === "endpoint" && (
          <>
            <section className="inspector-section">
              <div className="section-heading">
                <span>ACTIVE LEASES</span>
                <span className="section-meta">
                  {leases.filter((lease) => lease.endpoint_id === selection.id).length} leases
                </span>
              </div>
              <LeaseRows
                leases={leases.filter((lease) => lease.endpoint_id === selection.id)}
                busy={busy}
                onRevoke={(leaseId) =>
                  void executeRevoke({ leaseId, reason: reason.trim() || DEFAULT_REASON })
                }
              />
            </section>

            <section className="inspector-section danger-section">
              <div className="section-heading">
                <span>REVOKE ENDPOINT</span>
                <span className="section-meta">POST /v1/admin/revoke</span>
              </div>
              <p className="section-copy">
                Terminate every lease and in-flight splice bound to this endpoint across all Cells.
              </p>
              <label className="field-label" htmlFor="revoke-reason">
                REASON
              </label>
              <input
                id="revoke-reason"
                className="text-input"
                value={reason}
                onChange={(event) => setReason(event.target.value)}
                disabled={busy}
              />
              {!revokeArmed ? (
                <button
                  className="button rose-outline"
                  disabled={busy}
                  onClick={() => setRevokeArmed(true)}
                >
                  REVOKE ENDPOINT
                </button>
              ) : (
                <div className="confirm-box rose">
                  <div className="confirm-title">SECOND CONFIRMATION REQUIRED</div>
                  <div className="confirm-copy">
                    Revoke <strong>{selection.id}</strong> and kick all active splices on every Cell?
                  </div>
                  <div className="confirm-actions">
                    <button
                      className="button rose-solid"
                      disabled={busy}
                      onClick={() =>
                        void executeRevoke({
                          endpointId: selection.id,
                          reason: reason.trim() || DEFAULT_REASON,
                        })
                      }
                    >
                      {busy ? "REVOKING…" : "CONFIRM REVOKE"}
                    </button>
                    <button
                      className="button ghost"
                      disabled={busy}
                      onClick={() => setRevokeArmed(false)}
                    >
                      CANCEL
                    </button>
                  </div>
                </div>
              )}
            </section>
          </>
        )}

        {selection.kind === "lease" && selectedLease && (
          <section className="inspector-section danger-section">
            <div className="section-heading">
              <span>REVOKE LEASE</span>
              <span className="section-meta">POST /v1/admin/revoke</span>
            </div>
            <p className="section-copy">
              Revoke this exact short-TTL lease and kick its in-flight splice on the owning Cell.
            </p>
            <label className="field-label" htmlFor="revoke-reason">
              REASON
            </label>
            <input
              id="revoke-reason"
              className="text-input"
              value={reason}
              onChange={(event) => setReason(event.target.value)}
              disabled={busy}
            />
            {!revokeArmed ? (
              <button
                className="button rose-outline"
                disabled={busy}
                onClick={() => setRevokeArmed(true)}
              >
                REVOKE LEASE
              </button>
            ) : (
              <div className="confirm-box rose">
                <div className="confirm-title">SECOND CONFIRMATION REQUIRED</div>
                <div className="confirm-copy">
                  Revoke lease <strong>{tailId(selection.id, 12)}</strong> and kick its active splice?
                </div>
                <div className="confirm-actions">
                  <button
                    className="button rose-solid"
                    disabled={busy}
                    onClick={() =>
                      void executeRevoke({
                        leaseId: selection.id,
                        reason: reason.trim() || DEFAULT_REASON,
                      })
                    }
                  >
                    {busy ? "REVOKING…" : "CONFIRM REVOKE"}
                  </button>
                  <button
                    className="button ghost"
                    disabled={busy}
                    onClick={() => setRevokeArmed(false)}
                  >
                    CANCEL
                  </button>
                </div>
              </div>
            )}
          </section>
        )}

        {feedback && (
          <section className={`feedback-box ${feedback.kind === "error" ? "error" : feedback.kind}`}>
            {feedback.kind === "error" && (
              <>
                <div className="feedback-title">OPERATION FAILED</div>
                <div className="feedback-message">{feedback.message}</div>
              </>
            )}
            {feedback.kind === "drain" && (
              <>
                <div className="feedback-title">DRAIN ACKNOWLEDGED</div>
                <div className="feedback-stats">
                  <div>
                    <span className="feedback-label">CELL</span>
                    <span className="feedback-value small">{feedback.cellId}</span>
                  </div>
                  <div>
                    <span className="feedback-label">DRAINING</span>
                    <span className="feedback-value">{String(feedback.response.draining)}</span>
                  </div>
                  <div>
                    <span className="feedback-label">NOTIFIED_CELL</span>
                    <span className="feedback-value">{String(feedback.response.notified_cell)}</span>
                  </div>
                </div>
              </>
            )}
            {feedback.kind === "revoke" && (
              <>
                <div className="feedback-title">
                  REVOKE COMPLETE · {feedback.target.toUpperCase()}
                </div>
                <div className="feedback-stats four">
                  <div>
                    <span className="feedback-label">REVOKED</span>
                    <span className="feedback-value">{String(feedback.response.revoked)}</span>
                  </div>
                  <div>
                    <span className="feedback-label">LEASES</span>
                    <span className="feedback-value">{feedback.response.revoked_leases}</span>
                  </div>
                  <div>
                    <span className="feedback-label">NOTIFIED_CELLS</span>
                    <span className="feedback-value">{feedback.response.notified_cells}</span>
                  </div>
                  <div>
                    <span className="feedback-label">KICKED_SPLICES</span>
                    <span className="feedback-value accent-rose">
                      {feedback.response.kicked_splices}
                    </span>
                  </div>
                </div>
              </>
            )}
          </section>
        )}
      </div>
    </aside>
  );
}

interface LeaseRowsProps {
  leases: LeaseView[];
  busy: boolean;
  onRevoke: (leaseId: string) => void;
}

function LeaseRows({ leases, busy, onRevoke }: LeaseRowsProps) {
  if (leases.length === 0) {
    return <div className="muted-text">No active leases on this resource.</div>;
  }
  return (
    <div className="lease-list">
      {leases.map((lease) => (
        <div className="lease-row" key={lease.lease_id}>
          <div className="lease-main">
            <span className="lease-id">{lease.lease_id}</span>
            <span className="lease-meta">
              {lease.endpoint_id} · {lease.subject} · exp {formatClock(lease.expires_at_unix_ms)}
            </span>
          </div>
          <button
            className="mini-button"
            disabled={busy}
            onClick={() => onRevoke(lease.lease_id)}
          >
            REVOKE
          </button>
        </div>
      ))}
    </div>
  );
}

function selectedRouteCell(status: AdminStatusResponse, endpointId: string): string | undefined {
  return status.routes.find((route) => route.endpoint_id === endpointId)?.cell_id;
}

function selectedRouteEpoch(status: AdminStatusResponse, endpointId: string): number | undefined {
  return status.routes.find((route) => route.endpoint_id === endpointId)?.epoch;
}
