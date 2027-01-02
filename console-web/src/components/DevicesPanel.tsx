import { useCallback, useMemo, useState } from "react";
import { AlertTriangle, Check, Copy, Plus, RefreshCw } from "lucide-react";
import type { DeviceView, PairInviteView } from "../generated";
import { formatCount } from "../format";
import { useI18n } from "../i18n";
import {
  DEFAULT_DEVICE_FILTER,
  deviceStatus,
  filterDevices,
  filterInvites,
  formatTimestamp,
  isDeviceRevoked,
  truncatePubkey,
  type DeviceFilterState,
} from "../pairing";
import type { Selection } from "../types";

interface DevicesPanelProps {
  devices: DeviceView[];
  invites: PairInviteView[];
  devicesLoading: boolean;
  invitesLoading: boolean;
  devicesError: string | null;
  invitesError: string | null;
  selected: Selection | null;
  onSelectDevice: (deviceId: string) => void;
  onRequestRevoke: (device: DeviceView) => void;
  onGenerateInvite: () => void;
  onRefresh: () => void;
  onRetryDevices: () => void;
  onRetryInvites: () => void;
  onCopy?: (label: string) => void;
}

function countLabel(shown: number, total: number): string {
  return shown === total
    ? formatCount(total)
    : `${formatCount(shown)}/${formatCount(total)}`;
}

export function DevicesPanel({
  devices,
  invites,
  devicesLoading,
  invitesLoading,
  devicesError,
  invitesError,
  selected,
  onSelectDevice,
  onRequestRevoke,
  onGenerateInvite,
  onRefresh,
  onRetryDevices,
  onRetryInvites,
  onCopy,
}: DevicesPanelProps) {
  const { t } = useI18n();
  const [filter, setFilter] = useState<DeviceFilterState>(DEFAULT_DEVICE_FILTER);
  const [inviteQuery, setInviteQuery] = useState("");
  const [copiedField, setCopiedField] = useState<string | null>(null);

  const visibleDevices = useMemo(() => filterDevices(devices, filter), [devices, filter]);
  const visibleInvites = useMemo(
    () => filterInvites(invites, inviteQuery),
    [invites, inviteQuery],
  );

  const copyValue = useCallback(
    (field: string, value: string, label: string) => {
      const clipboard = typeof navigator !== "undefined" ? navigator.clipboard : undefined;
      if (!clipboard?.writeText) {
        return;
      }
      void clipboard
        .writeText(value)
        .then(() => {
          setCopiedField(field);
          onCopy?.(label);
          window.setTimeout(
            () => setCopiedField((current) => (current === field ? null : current)),
            1400,
          );
        })
        .catch(() => undefined);
    },
    [onCopy],
  );

  const roleLabel = (role: DeviceView["role"]): string =>
    role === "host" ? t("pairing.roleHost") : t("pairing.roleClient");

  const inviteStateLabel = (state: PairInviteView["state"]): string => {
    if (state === "pending") {
      return t("pairing.inviteStatePending");
    }
    if (state === "used") {
      return t("pairing.inviteStateUsed");
    }
    return t("pairing.inviteStateExpired");
  };

  return (
    <div className="dense-panel devices-panel">
      <div className="devices-toolbar">
        <label className="dense-filter-wrap devices-filter-wrap">
          <span>/</span>
          <input
            id="filter-devices"
            className="table-filter"
            value={filter.query}
            placeholder={t("detail.filterDevices")}
            aria-label={t("detail.filterDevicesAria")}
            onChange={(event) =>
              setFilter((current) => ({ ...current, query: event.target.value }))
            }
          />
        </label>
        <select
          className="devices-select"
          aria-label={t("pairing.filterRoleAria")}
          value={filter.role}
          onChange={(event) =>
            setFilter((current) => ({
              ...current,
              role: event.target.value as DeviceFilterState["role"],
            }))
          }
        >
          <option value="all">{t("pairing.filterRoleAll")}</option>
          <option value="host">{t("pairing.filterRoleHost")}</option>
          <option value="client">{t("pairing.filterRoleClient")}</option>
        </select>
        <select
          className="devices-select"
          aria-label={t("pairing.filterStatusAria")}
          value={filter.status}
          onChange={(event) =>
            setFilter((current) => ({
              ...current,
              status: event.target.value as DeviceFilterState["status"],
            }))
          }
        >
          <option value="all">{t("pairing.filterStatusAll")}</option>
          <option value="active">{t("pairing.filterStatusActive")}</option>
          <option value="revoked">{t("pairing.filterStatusRevoked")}</option>
        </select>
        <div className="devices-toolbar-actions">
          <button type="button" className="devices-action-button" onClick={onRefresh}>
            <RefreshCw className="h-3 w-3" />
            {t("pairing.refresh")}
          </button>
          <button
            type="button"
            className="devices-action-button primary"
            onClick={onGenerateInvite}
          >
            <Plus className="h-3 w-3" />
            {t("pairing.generateInvite")}
          </button>
        </div>
      </div>

      <div className="devices-split">
        <section className="devices-section" aria-label={t("pairing.headingDevices")}>
          <div className="devices-section-head">
            <span className="micro-label accent-cyan">{t("pairing.headingDevices")}</span>
            <span className="devices-count">
              {countLabel(visibleDevices.length, devices.length)}
            </span>
          </div>
          <div className="dense-columns devices-row">
            <span>{t("pairing.colDevice")}</span>
            <span>{t("pairing.colRole")}</span>
            <span>{t("pairing.colEndpoint")}</span>
            <span>{t("pairing.colResume")}</span>
            <span>{t("pairing.colHostKey")}</span>
            <span>{t("pairing.colStatus")}</span>
            <span>{t("pairing.colTimes")}</span>
            <span>{t("pairing.colActions")}</span>
          </div>
          <div className="dense-body devices-body">
            {devicesLoading && devices.length === 0 && (
              <div className="dense-empty">{t("pairing.loading")}</div>
            )}
            {!devicesLoading && devicesError && (
              <div className="devices-state error" role="alert">
                <AlertTriangle className="h-3.5 w-3.5" />
                <span>{t("pairing.errorDevices", { message: devicesError })}</span>
                <button type="button" className="inline-action rose" onClick={onRetryDevices}>
                  {t("pairing.retry")}
                </button>
              </div>
            )}
            {!devicesError && !devicesLoading && devices.length === 0 && (
              <div className="dense-empty">{t("pairing.emptyDevices")}</div>
            )}
            {!devicesError && devices.length > 0 && visibleDevices.length === 0 && (
              <div className="dense-empty">{t("pairing.emptyFiltered")}</div>
            )}
            {!devicesError &&
              visibleDevices.map((device) => {
                const revoked = isDeviceRevoked(device);
                const status = deviceStatus(device);
                const isSelected =
                  selected?.kind === "device" && selected.id === device.device_id;
                return (
                  <div
                    key={device.device_id}
                    className={`dense-row devices-row ${isSelected ? "selected" : ""} ${
                      revoked ? "revoked" : ""
                    }`}
                    role="button"
                    tabIndex={-1}
                    aria-label={t("pairing.selectDeviceAria", { id: device.device_id })}
                    onClick={() => onSelectDevice(device.device_id)}
                  >
                    <div className="row-primary device-cell">
                      <div className="row-stack">
                        <span className="row-title mono" title={device.device_id}>
                          {device.device_id}
                        </span>
                        <span className="row-sub">
                          {device.label ?? "—"}
                          <button
                            type="button"
                            className="copy-icon"
                            aria-label={t("pairing.copyDeviceIdAria", {
                              id: device.device_id,
                            })}
                            title={t("common.copy")}
                            onClick={(event) => {
                              event.stopPropagation();
                              copyValue(
                                `device-id-${device.device_id}`,
                                device.device_id,
                                t("common.deviceLower", { id: device.device_id }),
                              );
                            }}
                          >
                            {copiedField === `device-id-${device.device_id}` ? (
                              <Check className="h-2.5 w-2.5" />
                            ) : (
                              <Copy className="h-2.5 w-2.5" />
                            )}
                          </button>
                        </span>
                      </div>
                    </div>
                    <span className={`role-badge ${device.role}`}>{roleLabel(device.role)}</span>
                    <div className="row-stack endpoint-cell">
                      <span className="row-title soft" title={device.endpoint_id}>
                        {device.endpoint_id}
                      </span>
                      <span className="row-sub">{t("pairing.colEndpoint")}</span>
                    </div>
                    <div className="row-stack resume-cell">
                      <span className="row-title mono">
                        {t("pairing.resumeVersion", { ver: device.current_ver })}
                      </span>
                      <span className="row-sub">
                        {t("pairing.metaExpires", {
                          time: formatTimestamp(device.current_exp_unix_ms),
                        })}
                      </span>
                      {device.grace_ver > 0 && (
                        <span className="row-sub">
                          {t("pairing.metaGrace", {
                            ver: device.grace_ver,
                            time: formatTimestamp(device.grace_exp_unix_ms),
                          })}
                        </span>
                      )}
                    </div>
                    <div className="row-stack hostkey-cell">
                      {device.pinned_host_pubkey ? (
                        <>
                          <span
                            className="row-title mono"
                            title={device.pinned_host_pubkey}
                          >
                            {truncatePubkey(device.pinned_host_pubkey)}
                          </span>
                          <span className="row-sub">
                            <button
                              type="button"
                              className="copy-chip-button"
                              aria-label={t("pairing.copyPubkeyAria", {
                                id: device.device_id,
                              })}
                              onClick={(event) => {
                                event.stopPropagation();
                                copyValue(
                                  `pubkey-${device.device_id}`,
                                  device.pinned_host_pubkey ?? "",
                                  t("inspector.devicePinnedKey"),
                                );
                              }}
                            >
                              {copiedField === `pubkey-${device.device_id}` ? (
                                <Check className="h-2.5 w-2.5" />
                              ) : (
                                <Copy className="h-2.5 w-2.5" />
                              )}
                              {copiedField === `pubkey-${device.device_id}`
                                ? t("common.copied")
                                : t("common.copy")}
                            </button>
                          </span>
                        </>
                      ) : (
                        <span className="row-title soft">—</span>
                      )}
                    </div>
                    <div className="row-stack status-cell">
                      <span className={`device-status ${status}`}>
                        <i className={`status-dot ${revoked ? "unhealthy" : "healthy"}`} />
                        {revoked ? t("pairing.statusRevoked") : t("pairing.statusActive")}
                      </span>
                      {revoked && (
                        <span className="row-sub">
                          {t("inspector.deviceRevokedAt")}{" "}
                          {formatTimestamp(device.revoked_at_unix_ms)}
                        </span>
                      )}
                    </div>
                    <div className="row-stack times-cell">
                      <span className="row-sub">
                        {t("pairing.metaCreated", {
                          time: formatTimestamp(device.created_at_unix_ms),
                        })}
                      </span>
                      <span className="row-sub">
                        {t("pairing.metaLastSeen", {
                          time: formatTimestamp(device.last_seen_at_unix_ms),
                        })}
                      </span>
                    </div>
                    <div className="device-action-col">
                      <button
                        type="button"
                        className="inline-action rose"
                        disabled={revoked}
                        aria-label={t("pairing.revokeDeviceAria", {
                          id: device.device_id,
                        })}
                        onClick={(event) => {
                          event.stopPropagation();
                          onRequestRevoke(device);
                        }}
                      >
                        {t("pairing.rowRevoke")}
                      </button>
                    </div>
                  </div>
                );
              })}
          </div>
        </section>

        <section
          className="devices-section invites-section"
          aria-label={t("pairing.headingInvites")}
        >
          <div className="devices-section-head">
            <span className="micro-label accent-emerald">
              {t("pairing.headingInvites")}
            </span>
            <span className="devices-count">
              {countLabel(visibleInvites.length, invites.length)}
            </span>
            <label className="dense-filter-wrap invite-filter-wrap">
              <span>/</span>
              <input
                id="filter-invites"
                className="table-filter"
                value={inviteQuery}
                placeholder={t("detail.filterInvites")}
                aria-label={t("detail.filterInvitesAria")}
                onChange={(event) => setInviteQuery(event.target.value)}
              />
            </label>
          </div>
          <div className="dense-body invite-body">
            {invitesLoading && invites.length === 0 && (
              <div className="dense-empty">{t("pairing.loading")}</div>
            )}
            {!invitesLoading && invitesError && (
              <div className="devices-state error" role="alert">
                <AlertTriangle className="h-3.5 w-3.5" />
                <span>{t("pairing.errorInvites", { message: invitesError })}</span>
                <button type="button" className="inline-action rose" onClick={onRetryInvites}>
                  {t("pairing.retry")}
                </button>
              </div>
            )}
            {!invitesError && !invitesLoading && invites.length === 0 && (
              <div className="dense-empty">{t("pairing.emptyInvites")}</div>
            )}
            {!invitesError && invites.length > 0 && visibleInvites.length === 0 && (
              <div className="dense-empty">{t("pairing.emptyInvitesFiltered")}</div>
            )}
            {!invitesError &&
              visibleInvites.map((invite) => (
                <div className="invite-row" key={invite.invite_id}>
                  <div className="invite-row-top">
                    <span className="invite-id" title={invite.invite_id}>
                      {invite.invite_id}
                    </span>
                    <span className={`invite-state ${invite.state}`}>
                      {inviteStateLabel(invite.state)}
                    </span>
                  </div>
                  <div className="invite-row-meta">
                    <span className={`role-badge ${invite.role}`}>
                      {roleLabel(invite.role)}
                    </span>
                    <span className="invite-endpoint" title={invite.endpoint_id}>
                      {invite.endpoint_id}
                    </span>
                    <button
                      type="button"
                      className="copy-icon"
                      aria-label={t("pairing.copyInviteIdAria", {
                        id: invite.invite_id,
                      })}
                      title={t("common.copy")}
                      onClick={() =>
                        copyValue(
                          `invite-id-${invite.invite_id}`,
                          invite.invite_id,
                          t("pairing.inviteInviteId"),
                        )
                      }
                    >
                      {copiedField === `invite-id-${invite.invite_id}` ? (
                        <Check className="h-2.5 w-2.5" />
                      ) : (
                        <Copy className="h-2.5 w-2.5" />
                      )}
                    </button>
                  </div>
                  {invite.label && <div className="row-sub">{invite.label}</div>}
                  <div className="row-sub">
                    {t("pairing.metaCreated", {
                      time: formatTimestamp(invite.created_at_unix_ms),
                    })}{" "}
                    ·{" "}
                    {t("pairing.metaExpires", {
                      time: formatTimestamp(invite.expires_at_unix_ms),
                    })}
                  </div>
                  {invite.used_at_unix_ms != null && (
                    <div className="row-sub">
                      {t("pairing.metaUsed", {
                        time: formatTimestamp(invite.used_at_unix_ms),
                      })}
                    </div>
                  )}
                </div>
              ))}
          </div>
        </section>
      </div>
    </div>
  );
}
