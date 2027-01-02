import { useEffect, useState } from "react";
import { Check, Copy, PanelRightClose } from "lucide-react";
import type {
  AdminStatusResponse,
  CellView,
  DeviceView,
  DrainRequest,
  DrainResponse,
  LeaseView,
  RevokeResponse,
} from "../generated";
import { ApiError } from "../api";
import { writeClipboardText } from "../clipboard";
import {
  DEFAULT_DRAIN_GRACE_MS,
  drainConfirmKey,
  parseDrainGraceDraft,
} from "../drainForm";
import { formatAge, formatBytesRate, formatClock, formatCompact, formatCount, formatTtl, tailId } from "../format";
import { useI18n, type MessageKey } from "../i18n";
import { cellLeaseSummary, leaseLinkInfo } from "../linkState";
import { formatTimestamp, isDeviceRevoked, truncatePubkey } from "../pairing";
import type { CellMetricView, Selection } from "../types";

type ActionFeedback =
  | { kind: "drain"; cellId: string; response: DrainResponse }
  | { kind: "undrain"; cellId: string; response: DrainResponse }
  | {
      kind: "revoke";
      targetKind: "lease" | "endpoint";
      targetId: string;
      response: RevokeResponse;
    }
  | { kind: "error"; message: string; messageKey?: MessageKey };

interface RevokeTargetRequest {
  endpointId?: string;
  leaseId?: string;
  reason: string;
}

interface InspectorProps {
  status: AdminStatusResponse;
  selection: Selection;
  device?: DeviceView;
  cellMetrics?: Record<string, CellMetricView>;
  onClose: () => void;
  onDrain: (cellId: string, request: DrainRequest) => Promise<DrainResponse>;
  onUndrain: (cellId: string) => Promise<DrainResponse>;
  onRevoke: (target: RevokeTargetRequest) => Promise<RevokeResponse>;
  onRequestRevokeDevice?: (device: DeviceView) => void;
}

const DEFAULT_REASON = "operator_requested";

export function Inspector({
  status,
  selection,
  device,
  cellMetrics,
  onClose,
  onDrain,
  onUndrain,
  onRevoke,
  onRequestRevokeDevice,
}: InspectorProps) {
  const { locale, t } = useI18n();
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState<ActionFeedback | null>(null);
  const [graceMs, setGraceMs] = useState(String(DEFAULT_DRAIN_GRACE_MS));
  const [drainArmed, setDrainArmed] = useState(false);
  const [revokeArmed, setRevokeArmed] = useState(false);
  const [reason, setReason] = useState(DEFAULT_REASON);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  useEffect(() => {
    setFeedback(null);
    setDrainArmed(false);
    setRevokeArmed(false);
    setGraceMs(String(DEFAULT_DRAIN_GRACE_MS));
    setReason(DEFAULT_REASON);
    setCopiedField(null);
  }, [selection.id, selection.kind]);

  const leases = status.leases ?? [];
  const selectedDevice: DeviceView | undefined =
    selection.kind === "device" && device?.device_id === selection.id ? device : undefined;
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
  const selectedCellMetric = selectedCell
    ? cellMetrics?.[selectedCell.cell_id]
    : undefined;
  const selectedLeaseLink = selectedLease
    ? leaseLinkInfo(selectedLease, status.cells, status.routes)
    : undefined;
  const feedbackCellSummary =
    feedback && (feedback.kind === "drain" || feedback.kind === "undrain")
      ? cellLeaseSummary(status, feedback.cellId, feedback.response)
      : null;
  const drainDraft = parseDrainGraceDraft(graceMs);

  const cellStateClass = selectedCell
    ? !selectedCell.healthy
      ? "unhealthy"
      : selectedCell.draining
        ? "draining"
        : "healthy"
    : "unhealthy";
  const cellStateLabel = selectedCell
    ? !selectedCell.healthy
      ? t("common.unhealthy")
      : selectedCell.draining
        ? t("common.draining")
        : t("common.healthy")
    : selection.kind === "endpoint"
      ? t("common.unrouted")
      : t("common.unknown");
  const directorHealthy = status.cells.some((cell) => cell.healthy);
  const statusClass =
    selection.kind === "director"
      ? directorHealthy
        ? "healthy"
        : "unhealthy"
      : selection.kind === "device"
        ? selectedDevice
          ? isDeviceRevoked(selectedDevice)
            ? "unhealthy"
            : "healthy"
          : "unhealthy"
        : selection.kind === "lease"
          ? selectedLease
            ? cellStateClass
            : "unhealthy"
          : cellStateClass;
  const statusLabel =
    selection.kind === "director"
      ? directorHealthy
        ? t("inspector.directorOnline")
        : t("inspector.directorOffline")
      : selection.kind === "device"
        ? selectedDevice
          ? isDeviceRevoked(selectedDevice)
            ? t("pairing.statusRevoked")
            : t("pairing.statusActive")
          : t("common.unknown")
        : selection.kind === "lease"
          ? selectedLease
            ? selectedCell?.draining
              ? t("common.draining")
              : selectedCell && !selectedCell.healthy
                ? t("common.unhealthy")
                : t("common.active")
            : t("common.revoked")
          : cellStateLabel;

  async function executeDrain(cellIdToDrain: string): Promise<void> {
    const parsed = parseDrainGraceDraft(graceMs);
    if (!parsed.ok) {
      setFeedback({
        kind: "error",
        message: "",
        messageKey: parsed.messageKey,
      });
      return;
    }
    setBusy(true);
    try {
      const response = await onDrain(cellIdToDrain, parsed.requestBody);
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

  async function executeUndrain(cellIdToUndrain: string): Promise<void> {
    setBusy(true);
    try {
      const response = await onUndrain(cellIdToUndrain);
      setFeedback({ kind: "undrain", cellId: cellIdToUndrain, response });
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) {
        setFeedback({
          kind: "error",
          message: "",
          messageKey: "toast.undrainUnsupported",
        });
      } else {
        setFeedback({
          kind: "error",
          message: error instanceof Error ? error.message : String(error),
        });
      }
    } finally {
      setBusy(false);
    }
  }

  async function executeRevoke(target: RevokeTargetRequest): Promise<void> {
    const targetKind: "lease" | "endpoint" = target.leaseId ? "lease" : "endpoint";
    const targetId = target.leaseId ?? target.endpointId ?? "";
    setBusy(true);
    try {
      const response = await onRevoke(target);
      setFeedback({ kind: "revoke", targetKind, targetId, response });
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
    selection.kind === "director"
      ? t("inspector.titleDirector")
      : selection.kind === "cell"
        ? t("inspector.titleCell")
        : selection.kind === "endpoint"
          ? t("inspector.titleEndpoint")
          : selection.kind === "device"
            ? t("inspector.titleDevice")
            : t("inspector.titleLease");

  const roleLabel = (role: DeviceView["role"]): string =>
    role === "host" ? t("pairing.roleHost") : t("pairing.roleClient");

  async function copyField(field: string, value: string): Promise<void> {
    const ok = await writeClipboardText(value);
    if (!ok) {
      return;
    }
    setCopiedField(field);
    window.setTimeout(
      () => setCopiedField((current) => (current === field ? null : current)),
      1400,
    );
  }

  const revokeFeedbackTarget =
    feedback?.kind === "revoke"
      ? feedback.targetKind === "lease"
        ? t("inspector.revokeTargetLease", { id: tailId(feedback.targetId, 8) })
        : t("inspector.revokeTargetEndpoint", { id: feedback.targetId })
      : "";

  return (
    <aside className="inspector-panel" aria-label={t("inspector.aria")}>
      <div className="inspector-header">
        <div>
          <div className="micro-label accent-cyan">{t("inspector.header")}</div>
          <div className="inspector-title">{title}</div>
        </div>
        <button
          className="icon-button flex items-center justify-center"
          onClick={onClose}
          aria-label={t("inspector.closeAria")}
        >
          <PanelRightClose className="h-3.5 w-3.5" />
        </button>
      </div>

      <div className="inspector-scroll">
        <div className="inspector-identity">
          <div className="identity-row">
            <span className={`type-chip ${selection.kind}`}>
              {selection.kind === "director"
                ? t("common.director")
                : selection.kind === "cell"
                  ? t("common.cell")
                  : selection.kind === "endpoint"
                    ? t("common.endpoint")
                    : selection.kind === "device"
                      ? t("common.device")
                      : t("common.lease")}
            </span>
            <div className="identity-row-actions">
              <span className={`status-chip ${statusClass}`}>
                <i className="status-dot" />
                {statusLabel}
              </span>
              {selection.kind === "cell" && selectedCell?.draining && (
                <button
                  className="inline-action cyan undrain"
                  disabled={busy}
                  aria-label={t("detail.undrainAria", { id: selectedCell.cell_id })}
                  onClick={() => void executeUndrain(selectedCell.cell_id)}
                >
                  {busy ? t("inspector.undraining") : t("inspector.undrainButton")}
                </button>
              )}
            </div>
          </div>
          <div className="identity-name">
            {selection.kind === "director" ? "DIRECTOR" : selection.id}
          </div>
          {selection.kind === "director" && (
            <div className="identity-sub">
              {t("inspector.identityDirectorSub", {
                role: status.role,
                version: status.version,
              })}
            </div>
          )}
          {selection.kind === "cell" && selectedCell && (
            <div className="identity-sub">
              {t("inspector.identityCellSub", {
                url: selectedCell.advertise_url,
                epoch: selectedCell.epoch,
              })}
            </div>
          )}
          {selection.kind === "endpoint" && (
            <div className="identity-sub">
              {t("inspector.identityEndpointSub", {
                cell: selectedRouteCell(status, selection.id) ?? t("common.unrouted"),
                epoch: selectedRouteEpoch(status, selection.id) ?? 0,
              })}
            </div>
          )}
          {selection.kind === "lease" && (
            <div className="identity-sub">
              {selectedLease
                ? t("inspector.identityLeaseSub", {
                    endpoint: selectedLease.endpoint_id,
                    cell: selectedLease.cell_id,
                    subject: selectedLease.subject,
                  })
                : t("inspector.leaseMissingSub")}
            </div>
          )}
          {selection.kind === "device" && (
            <div className="identity-sub">
              {selectedDevice
                ? t("inspector.identityDeviceSub", {
                    role: roleLabel(selectedDevice.role),
                    endpoint: selectedDevice.endpoint_id,
                  })
                : t("inspector.deviceMissing")}
            </div>
          )}
        </div>

        {selection.kind === "director" && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>{t("inspector.directorDetails")}</span>
              <span className="section-meta">
                {t("topology.controlPlaneTag")}
              </span>
            </div>
            <p className="section-copy">{t("inspector.directorCopy")}</p>
            <div className="detail-grid">
              <div className="detail-cell">
                <span className="detail-label">
                  {t("inspector.directorHealthyCells")}
                </span>
                <span className="detail-value">
                  {formatCount(status.cells.filter((cell) => cell.healthy).length)}/{formatCount(status.cells.length)}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.directorRoutes")}</span>
                <span className="detail-value">
                  {formatCount(status.routes.length)}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.directorLeases")}</span>
                <span className="detail-value">
                  {formatCount(status.leases?.length ?? status.active_leases)}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.directorVersion")}</span>
                <span className="detail-value small">{status.version}</span>
              </div>
            </div>
            <div className="endpoint-listing">
              <span className="detail-label">
                {t("inspector.directorCellsList")}
              </span>
              <div className="tag-row">
                {status.cells.length === 0 && (
                  <span className="muted-text">{t("inspector.directorNoCells")}</span>
                )}
                {[...status.cells]
                  .sort((a, b) => a.cell_id.localeCompare(b.cell_id))
                  .map((cell) => (
                    <span className="tag-chip" key={cell.cell_id}>
                      {cell.cell_id}
                    </span>
                  ))}
              </div>
            </div>
          </section>
        )}

        {selection.kind === "cell" && selectedCell && (
          <>
            <section className="inspector-section">
              <div className="section-heading">
                <span>{t("inspector.cellDetails")}</span>
                <span className="section-meta">
                  {t("inspector.lastBeat", {
                    age: formatAge(selectedCell.last_heartbeat_unix_ms, locale),
                  })}
                </span>
              </div>
              <div className="detail-grid">
                <div className="detail-cell span-2">
                  <span className="detail-label">{t("metrics.activeSplices")}</span>
                  <span className="detail-value">
                    {formatCount(selectedCell.active_splices)} /{" "}
                    {formatCount(selectedCell.capacity)} Splice
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("metrics.splicesTotal")}</span>
                  <span className="detail-value">
                    {selectedCellMetric
                      ? formatCount(selectedCellMetric.splicesCreatedTotal)
                      : "—"}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("metrics.controls")}</span>
                  <span className="detail-value">
                    {selectedCellMetric ? formatCount(selectedCellMetric.controls) : "—"}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("metrics.bytesTotal")}</span>
                  <span className="detail-value">
                    {selectedCellMetric
                      ? `${formatCompact(selectedCellMetric.bytesTotal)} B`
                      : "—"}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("metrics.bytesRate")}</span>
                  <span className="detail-value">
                    {selectedCellMetric
                      ? formatBytesRate(selectedCellMetric.bytesRate)
                      : "—"}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.endpoints")}</span>
                  <span className="detail-value">{selectedCell.endpoints.length}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.epoch")}</span>
                  <span className="detail-value">{selectedCell.epoch}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.admission")}</span>
                  <span className="detail-value">{selectedCell.admission_state}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.assignedHosts")}</span>
                  <span className="detail-value">
                    {formatCount(selectedCell.assigned_routes)} / {formatCount(selectedCell.max_hosts)}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.ready")}</span>
                  <span className="detail-value">{selectedCell.ready ? "yes" : "no"}</span>
                </div>
                {selectedCell.drain_deadline_unix_ms != null && (
                  <div className="detail-cell">
                    <span className="detail-label">{t("inspector.drainDeadline")}</span>
                    <span className="detail-value">
                      {new Date(selectedCell.drain_deadline_unix_ms).toISOString()}
                    </span>
                  </div>
                )}
              </div>
              <div className="load-meter">
                <div className="load-meter-head">
                  <span>{t("inspector.loadFactor")}</span>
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
                <span className="detail-label">{t("inspector.registeredEndpoints")}</span>
                <div className="tag-row">
                  {selectedCell.endpoints.length === 0 && (
                    <span className="muted-text">{t("inspector.noEndpoints")}</span>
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
                <span>{t("inspector.drainCell")}</span>
                <span className="section-meta">
                  POST /v1/admin/cells/{tailId(selectedCell.cell_id, 10)}/drain
                </span>
              </div>
              {selectedCell.draining ? (
                <div className="drain-in-progress-panel" role="status">
                  <div className="drain-in-progress-head">
                    <span className="drain-badge draining large">
                      <i className="status-dot draining" />
                      {t("inspector.drainingBadge")}
                    </span>
                    <button
                      className="button cyan-outline undrain-button"
                      disabled={busy}
                      onClick={() => void executeUndrain(selectedCell.cell_id)}
                    >
                      {busy ? t("inspector.undraining") : t("inspector.undrainButton")}
                    </button>
                  </div>
                  <p className="section-copy">{t("inspector.drainingCopy")}</p>
                </div>
              ) : (
                <>
                  <p className="section-copy">{t("inspector.drainCopy")}</p>
                  <label className="field-label" htmlFor="drain-deadline">
                    {t("inspector.graceMs")}{" "}
                    <span className="field-optional">{t("common.optional")}</span>
                  </label>
                  <input
                    id="drain-deadline"
                    className="text-input"
                    inputMode="numeric"
                    placeholder={String(DEFAULT_DRAIN_GRACE_MS)}
                    value={graceMs}
                    onChange={(event) => setGraceMs(event.target.value)}
                    disabled={busy}
                  />
                  <p className="field-hint">{t("inspector.deadlineHint")}</p>
                  {!drainDraft.ok && (
                    <p className="field-error" role="alert">
                      {t(drainDraft.messageKey)}
                    </p>
                  )}
                  {!drainArmed ? (
                    <button
                      className="button amber-outline"
                      disabled={busy || !drainDraft.ok}
                      onClick={() => setDrainArmed(true)}
                    >
                      {busy ? t("inspector.working") : t("inspector.drainCellButton")}
                    </button>
                  ) : (
                    <div className="confirm-box amber">
                      <div className="confirm-title">{t("inspector.secondConfirm")}</div>
                      <div className="confirm-copy">
                        {t("inspector.drainConfirmBefore")}
                        <strong>{selectedCell.cell_id}</strong>
                        {t("inspector.drainConfirmAfter")}
                        {drainDraft.ok
                          ? t(
                              drainConfirmKey(drainDraft.kind),
                              drainDraft.kind === "grace"
                                ? { seconds: drainDraft.seconds ?? "" }
                                : undefined,
                            )
                          : t("inspector.drainConfirmInvalid")}
                      </div>
                      <div className="confirm-actions">
                        <button
                          className="button amber-solid"
                          disabled={busy || !drainDraft.ok}
                          onClick={() => void executeDrain(selectedCell.cell_id)}
                        >
                          {busy ? t("inspector.draining") : t("inspector.confirmDrain")}
                        </button>
                        <button
                          className="button ghost"
                          disabled={busy}
                          onClick={() => setDrainArmed(false)}
                        >
                          {t("common.cancel")}
                        </button>
                      </div>
                    </div>
                  )}
                </>
              )}
            </section>
          </>
        )}

        {selection.kind === "endpoint" && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>{t("inspector.routeState")}</span>
              <span className="section-meta">
                {t("inspector.activeLeaseCount", {
                  count: leases.filter((lease) => lease.endpoint_id === selection.id).length,
                })}
              </span>
            </div>
            <div className="detail-grid">
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.primaryCell")}</span>
                <span className="detail-value small">
                  {selectedRouteCell(status, selection.id) ?? "—"}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.routingEpoch")}</span>
                <span className="detail-value">{selectedRouteEpoch(status, selection.id) ?? 0}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.seatState")}</span>
                <span className="detail-value">
                  {selectedRoute(status, selection.id)?.seat_state ?? "—"}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.hostKey")}</span>
                <span className="detail-value small">
                  {selectedRoute(status, selection.id)?.host_public_key ?? "—"}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.activeSplices")}</span>
                <span className="detail-value">
                  {leases.filter((lease) => lease.endpoint_id === selection.id).length}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.linkState")}</span>
                <span className="detail-value small">
                  {selectedCell ? cellStateLabel : t("common.unrouted")}
                </span>
              </div>
            </div>
          </section>
        )}

        {selection.kind === "lease" && selectedLease && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>{t("inspector.leaseDetails")}</span>
              <span className="section-meta">
                {t("inspector.expiryMeta", {
                  clock: formatClock(selectedLease.expires_at_unix_ms),
                  ttl: formatTtl(
                    selectedLease.expires_at_unix_ms,
                    status.server_time_unix_ms,
                    locale,
                  ),
                })}
              </span>
            </div>
            <div className="detail-grid">
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.subject")}</span>
                <span className="detail-value small">{selectedLease.subject}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.cell")}</span>
                <span className="detail-value small">{selectedLease.cell_id}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.endpoint")}</span>
                <span className="detail-value small">{selectedLease.endpoint_id}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.epochLabel")}</span>
                <span className="detail-value">{selectedLease.epoch}</span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.issued")}</span>
                <span className="detail-value small">
                  {formatClock(selectedLease.issued_at_unix_ms)}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.expires")}</span>
                <span className="detail-value small">
                  {formatClock(selectedLease.expires_at_unix_ms)}
                </span>
              </div>
              <div className="detail-cell">
                <span className="detail-label">{t("inspector.linkState")}</span>
                <span
                  className={`detail-value small lease-link-state ${
                    selectedLeaseLink?.active ? "active" : "inactive"
                  }`}
                >
                  <i
                    className={`status-dot ${
                      selectedLeaseLink?.active ? "healthy" : "inactive"
                    }`}
                  />
                  {selectedLeaseLink?.active
                    ? t("detail.leaseLinkActive")
                    : t("detail.leaseLinkInactive")}
                </span>
                {selectedLeaseLink?.estimated && (
                  <span className="lease-estimate-note">
                    {t("inspector.leaseEstimateNote")}
                  </span>
                )}
              </div>
            </div>
          </section>
        )}

        {selection.kind === "lease" && !selectedLease && (
          <section className="inspector-section">
            <div className="muted-text">{t("inspector.leaseGone")}</div>
          </section>
        )}

        {selection.kind === "cell" && selectedCell && (
          <section className="inspector-section">
            <div className="section-heading">
              <span>{t("inspector.activeLeasesOnCell")}</span>
              <span className="section-meta">
                {t("inspector.leaseCount", {
                  count: leases.filter((lease) => lease.cell_id === selectedCell.cell_id).length,
                })}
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
                <span>{t("inspector.activeLeases")}</span>
                <span className="section-meta">
                  {t("inspector.leaseCount", {
                    count: leases.filter((lease) => lease.endpoint_id === selection.id).length,
                  })}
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
                <span>{t("inspector.revokeEndpoint")}</span>
                <span className="section-meta">POST /v1/admin/revoke</span>
              </div>
              <p className="section-copy">{t("inspector.revokeEndpointCopy")}</p>
              <label className="field-label" htmlFor="revoke-reason">
                {t("inspector.reason")}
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
                  {t("inspector.revokeEndpointButton")}
                </button>
              ) : (
                <div className="confirm-box rose">
                  <div className="confirm-title">{t("inspector.secondConfirm")}</div>
                  <div className="confirm-copy">
                    {t("inspector.revokeEndpointConfirmBefore")}
                    <strong>{selection.id}</strong>
                    {t("inspector.revokeEndpointConfirmAfter")}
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
                      {busy ? t("inspector.revoking") : t("inspector.confirmRevoke")}
                    </button>
                    <button
                      className="button ghost"
                      disabled={busy}
                      onClick={() => setRevokeArmed(false)}
                    >
                      {t("common.cancel")}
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
              <span>{t("inspector.revokeLease")}</span>
              <span className="section-meta">POST /v1/admin/revoke</span>
            </div>
            <p className="section-copy">{t("inspector.revokeLeaseCopy")}</p>
            <label className="field-label" htmlFor="revoke-reason">
              {t("inspector.reason")}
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
                {t("inspector.revokeLeaseButton")}
              </button>
            ) : (
              <div className="confirm-box rose">
                <div className="confirm-title">{t("inspector.secondConfirm")}</div>
                <div className="confirm-copy">
                  {t("inspector.revokeLeaseConfirmBefore")}
                  <strong>{tailId(selection.id, 12)}</strong>
                  {t("inspector.revokeLeaseConfirmAfter")}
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
                    {busy ? t("inspector.revoking") : t("inspector.confirmRevoke")}
                  </button>
                  <button
                    className="button ghost"
                    disabled={busy}
                    onClick={() => setRevokeArmed(false)}
                  >
                    {t("common.cancel")}
                  </button>
                </div>
              </div>
            )}
          </section>
        )}


        {selection.kind === "device" && selectedDevice && (
          <>
            <section className="inspector-section">
              <div className="section-heading">
                <span>{t("inspector.deviceDetails")}</span>
                <span className="section-meta">
                  {t("pairing.resumeVersion", { ver: selectedDevice.current_ver })} ·{" "}
                  {roleLabel(selectedDevice.role)}
                </span>
              </div>
              <div className="detail-grid">
                <div className="detail-cell span-2">
                  <span className="detail-label">{t("inspector.deviceDeviceId")}</span>
                  <span className="detail-value small device-copy-value">
                    <span className="device-copy-text">{selectedDevice.device_id}</span>
                    <button
                      type="button"
                      className="copy-chip-button"
                      aria-label={t("pairing.copyDeviceIdAria", {
                        id: selectedDevice.device_id,
                      })}
                      onClick={() =>
                        void copyField("device-id", selectedDevice.device_id)
                      }
                    >
                      {copiedField === "device-id" ? (
                        <Check className="h-2.5 w-2.5" />
                      ) : (
                        <Copy className="h-2.5 w-2.5" />
                      )}
                      {copiedField === "device-id"
                        ? t("common.copied")
                        : t("common.copy")}
                    </button>
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceRole")}</span>
                  <span className="detail-value small">
                    {roleLabel(selectedDevice.role)}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceEndpoint")}</span>
                  <span className="detail-value small device-copy-value">
                    <span className="device-copy-text">{selectedDevice.endpoint_id}</span>
                    <button
                      type="button"
                      className="copy-chip-button"
                      aria-label={t("pairing.copyEndpointAria", {
                        endpoint: selectedDevice.endpoint_id,
                      })}
                      onClick={() =>
                        void copyField("endpoint", selectedDevice.endpoint_id)
                      }
                    >
                      {copiedField === "endpoint" ? (
                        <Check className="h-2.5 w-2.5" />
                      ) : (
                        <Copy className="h-2.5 w-2.5" />
                      )}
                    </button>
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceLabel")}</span>
                  <span className="detail-value small">{selectedDevice.label ?? "—"}</span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceStatus")}</span>
                  <span className="detail-value small">
                    {isDeviceRevoked(selectedDevice)
                      ? t("pairing.statusRevoked")
                      : t("pairing.statusActive")}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceResumeVersion")}</span>
                  <span className="detail-value">
                    {t("pairing.resumeVersion", { ver: selectedDevice.current_ver })}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceCurrentExpiry")}</span>
                  <span className="detail-value small">
                    {formatTimestamp(selectedDevice.current_exp_unix_ms)}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceGrace")}</span>
                  <span className="detail-value small">
                    {selectedDevice.grace_ver > 0
                      ? t("pairing.metaGrace", {
                          ver: selectedDevice.grace_ver,
                          time: formatTimestamp(selectedDevice.grace_exp_unix_ms),
                        })
                      : t("inspector.deviceGraceNone")}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceLastRotated")}</span>
                  <span className="detail-value small">
                    {formatTimestamp(selectedDevice.last_rotated_at_unix_ms)}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceCreated")}</span>
                  <span className="detail-value small">
                    {formatTimestamp(selectedDevice.created_at_unix_ms)}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceLastSeen")}</span>
                  <span className="detail-value small">
                    {formatTimestamp(selectedDevice.last_seen_at_unix_ms)}
                  </span>
                </div>
                <div className="detail-cell">
                  <span className="detail-label">{t("inspector.deviceRevokedAt")}</span>
                  <span className="detail-value small">
                    {formatTimestamp(selectedDevice.revoked_at_unix_ms)}
                  </span>
                </div>
                <div className="detail-cell span-2">
                  <span className="detail-label">{t("inspector.devicePinnedKey")}</span>
                  <span className="detail-value small device-copy-value">
                    <span
                      className="device-copy-text"
                      title={selectedDevice.pinned_host_pubkey ?? undefined}
                    >
                      {truncatePubkey(selectedDevice.pinned_host_pubkey)}
                    </span>
                    {selectedDevice.pinned_host_pubkey && (
                      <button
                        type="button"
                        className="copy-chip-button"
                        aria-label={t("pairing.copyPubkeyAria", {
                          id: selectedDevice.device_id,
                        })}
                        onClick={() =>
                          void copyField(
                            "pubkey",
                            selectedDevice.pinned_host_pubkey ?? "",
                          )
                        }
                      >
                        {copiedField === "pubkey" ? (
                          <Check className="h-2.5 w-2.5" />
                        ) : (
                          <Copy className="h-2.5 w-2.5" />
                        )}
                        {copiedField === "pubkey"
                          ? t("common.copied")
                          : t("common.copy")}
                      </button>
                    )}
                  </span>
                </div>
              </div>
            </section>
            {!isDeviceRevoked(selectedDevice) && (
              <section className="inspector-section danger-section">
                <div className="section-heading">
                  <span>{t("inspector.deviceRevoke")}</span>
                  <span className="section-meta">
                    POST /v1/admin/devices/{tailId(selectedDevice.device_id, 10)}/revoke
                  </span>
                </div>
                <p className="section-copy">{t("inspector.deviceRevokeCopy")}</p>
                <button
                  type="button"
                  className="button rose-outline"
                  disabled={!onRequestRevokeDevice}
                  onClick={() => onRequestRevokeDevice?.(selectedDevice)}
                >
                  {t("inspector.deviceRevokeButton")}
                </button>
              </section>
            )}
          </>
        )}

        {selection.kind === "device" && !selectedDevice && (
          <section className="inspector-section">
            <div className="muted-text">{t("inspector.deviceMissing")}</div>
          </section>
        )}

        {feedback && (
          <section className={`feedback-box ${feedback.kind === "error" ? "error" : feedback.kind}`}>
            {feedback.kind === "error" && (
              <>
                <div className="feedback-title">{t("inspector.feedbackFailed")}</div>
                <div className="feedback-message">
                  {feedback.messageKey ? t(feedback.messageKey) : feedback.message}
                </div>
              </>
            )}
            {(feedback.kind === "drain" || feedback.kind === "undrain") && (
              <>
                <div className="feedback-title">
                  {feedback.kind === "drain"
                    ? t("inspector.feedbackDrainAck")
                    : t("inspector.feedbackUndrainAck")}
                </div>
                {feedbackCellSummary && (
                  <>
                    <div className="feedback-stats">
                      <div>
                        <span className="feedback-label">
                          {t("inspector.feedbackActiveSplices")}
                        </span>
                        <span className="feedback-value">
                          {formatCount(feedbackCellSummary.activeSplices)}
                        </span>
                      </div>
                      <div>
                        <span className="feedback-label">
                          {t("inspector.feedbackLeaseCount")}
                        </span>
                        <span className="feedback-value">
                          {formatCount(feedbackCellSummary.leaseCount)}
                        </span>
                      </div>
                      <div>
                        <span className="feedback-label">
                          {t("inspector.feedbackStaleLeases")}
                        </span>
                        <span className="feedback-value">
                          {formatCount(feedbackCellSummary.staleLeases)}
                        </span>
                      </div>
                    </div>
                    {feedbackCellSummary.estimated && (
                      <div className="lease-estimate-note">
                        {t("inspector.leaseEstimateNote")}
                      </div>
                    )}
                    <div className="feedback-meta">
                      <span>
                        {t("inspector.feedbackCell")}: {feedback.cellId}
                      </span>
                      <span>
                        {t("inspector.feedbackDraining")}:{" "}
                        {String(feedback.response.draining)}
                      </span>
                      <span>
                        {t("inspector.feedbackNotifiedCell")}:{" "}
                        {String(feedback.response.notified_cell)}
                      </span>
                    </div>
                  </>
                )}
              </>
            )}
            {feedback.kind === "revoke" && (
              <>
                <div className="feedback-title">
                  {t("inspector.feedbackRevokeTitle", { target: revokeFeedbackTarget })}
                </div>
                <div className="feedback-stats four">
                  <div>
                    <span className="feedback-label">{t("inspector.feedbackRevoked")}</span>
                    <span className="feedback-value">{String(feedback.response.revoked)}</span>
                  </div>
                  <div>
                    <span className="feedback-label">{t("inspector.feedbackLeases")}</span>
                    <span className="feedback-value">{feedback.response.revoked_leases}</span>
                  </div>
                  <div>
                    <span className="feedback-label">{t("inspector.feedbackNotifiedCells")}</span>
                    <span className="feedback-value">{feedback.response.notified_cells}</span>
                  </div>
                  <div>
                    <span className="feedback-label">{t("inspector.feedbackKickedSplices")}</span>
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
  const { t } = useI18n();
  if (leases.length === 0) {
    return <div className="muted-text">{t("inspector.leaseRowsEmpty")}</div>;
  }
  return (
    <div className="lease-list">
      {leases.map((lease) => (
        <div className="lease-row" key={lease.lease_id}>
          <div className="lease-main">
            <span className="lease-id">{lease.lease_id}</span>
            <span className="lease-meta">
              {t("inspector.leaseRowMeta", {
                endpoint: lease.endpoint_id,
                subject: lease.subject,
                clock: formatClock(lease.expires_at_unix_ms),
              })}
            </span>
          </div>
          <button
            className="mini-button"
            disabled={busy}
            onClick={() => onRevoke(lease.lease_id)}
          >
            {t("inspector.revoke")}
          </button>
        </div>
      ))}
    </div>
  );
}

function selectedRoute(status: AdminStatusResponse, endpointId: string) {
  return status.routes.find((route) => route.endpoint_id === endpointId);
}

function selectedRouteCell(status: AdminStatusResponse, endpointId: string): string | undefined {
  return status.routes.find((route) => route.endpoint_id === endpointId)?.cell_id;
}

function selectedRouteEpoch(status: AdminStatusResponse, endpointId: string): number | undefined {
  return status.routes.find((route) => route.endpoint_id === endpointId)?.epoch;
}
