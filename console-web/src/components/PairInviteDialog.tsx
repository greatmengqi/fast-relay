import { useEffect, useState, type FormEvent } from "react";
import { Check, Copy, KeyRound } from "lucide-react";
import type {
  AdminCreatePairInviteRequest,
  DeviceRole,
  PairInviteCreatedResponse,
} from "../generated";
import { writeClipboardText } from "../clipboard";
import { useI18n } from "../i18n";
import {
  MAX_INVITE_TTL_SECS,
  buildPairRedeemCommand,
  formatTimestamp,
  parseInviteDraft,
  type InviteDraftField,
} from "../pairing";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";

const CUSTOM_ENDPOINT = "__custom__";

interface PairInviteDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  directorUrl: string;
  endpoints: string[];
  onCreate: (request: AdminCreatePairInviteRequest) => Promise<PairInviteCreatedResponse>;
  onCopy?: (label: string) => void;
}

export function PairInviteDialog({
  open,
  onOpenChange,
  directorUrl,
  endpoints,
  onCreate,
  onCopy,
}: PairInviteDialogProps) {
  const { t } = useI18n();
  const [role, setRole] = useState<DeviceRole>("host");
  const [endpointChoice, setEndpointChoice] = useState(CUSTOM_ENDPOINT);
  const [customEndpoint, setCustomEndpoint] = useState("");
  const [label, setLabel] = useState("");
  const [ttl, setTtl] = useState("");
  const [errors, setErrors] = useState<Partial<Record<InviteDraftField, string>>>({});
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [created, setCreated] = useState<PairInviteCreatedResponse | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  function resetForm(): void {
    setRole("host");
    setEndpointChoice(endpoints[0] ?? CUSTOM_ENDPOINT);
    setCustomEndpoint("");
    setLabel("");
    setTtl("");
    setErrors({});
    setSubmitError(null);
    setSubmitting(false);
    setCreated(null);
    setCopiedField(null);
  }

  useEffect(() => {
    if (open) {
      resetForm();
    }
    // Reset only when the dialog opens; edits to endpoints while open should not wipe the form.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  const effectiveEndpoint =
    endpointChoice === CUSTOM_ENDPOINT ? customEndpoint : endpointChoice;

  async function handleSubmit(event: FormEvent): Promise<void> {
    event.preventDefault();
    if (submitting) {
      return;
    }
    setSubmitError(null);
    const parsed = parseInviteDraft({
      role,
      endpointId: effectiveEndpoint,
      label,
      ttl,
    });
    if (!parsed.ok) {
      const nextErrors: Partial<Record<InviteDraftField, string>> = {};
      if (parsed.errors.endpoint) {
        nextErrors.endpoint = t(parsed.errors.endpoint);
      }
      if (parsed.errors.label) {
        nextErrors.label = t(parsed.errors.label);
      }
      if (parsed.errors.ttl) {
        nextErrors.ttl = t(parsed.errors.ttl);
      }
      setErrors(nextErrors);
      return;
    }
    setErrors({});
    setSubmitting(true);
    try {
      const response = await onCreate(parsed.request);
      setCreated(response);
      setCopiedField(null);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setSubmitError(t("pairing.inviteCreateFailed", { message }));
    } finally {
      setSubmitting(false);
    }
  }

  async function copyField(field: string, value: string, labelText: string): Promise<void> {
    const ok = await writeClipboardText(value);
    if (!ok) {
      return;
    }
    setCopiedField(field);
    onCopy?.(labelText);
    window.setTimeout(
      () => setCopiedField((current) => (current === field ? null : current)),
      1400,
    );
  }

  const roleText = (value: DeviceRole): string =>
    value === "host" ? t("pairing.roleHost") : t("pairing.roleClient");

  const command = created ? buildPairRedeemCommand(directorUrl, created.code) : "";

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) {
          resetForm();
        }
        onOpenChange(next);
      }}
    >
      <DialogContent className="w-[700px]">
        <DialogHeader>
          <div className="flex items-center gap-2">
            <KeyRound className="h-4 w-4 text-[#38bdf8]" />
            <DialogTitle className="font-mono text-[15px] font-semibold uppercase tracking-[0.16em] text-[#bfe0ff]">
              {created ? t("pairing.inviteCreatedTitle") : t("pairing.inviteDialogTitle")}
            </DialogTitle>
          </div>
          <DialogDescription className="font-mono text-[12px] leading-relaxed tracking-[0.04em] text-[#7d8da6]">
            {created
              ? t("pairing.inviteShownOnce")
              : t("pairing.inviteDialogDescription")}
          </DialogDescription>
        </DialogHeader>

        {created ? (
          <>
            <div className="space-y-3.5 overflow-y-auto px-5 py-4">
              <div className="pairing-warning" role="alert">
                {t("pairing.inviteShownOnce")}
              </div>

              <div>
                <div className="field-label">{t("pairing.inviteCodeLabel")}</div>
                <div className="pairing-code-row">
                  <code className="pairing-code-value">{created.code}</code>
                  <Button
                    type="button"
                    onClick={() =>
                      void copyField("code", created.code, t("pairing.inviteCodeLabel"))
                    }
                  >
                    {copiedField === "code" ? (
                      <Check className="h-3 w-3" />
                    ) : (
                      <Copy className="h-3 w-3" />
                    )}
                    {copiedField === "code"
                      ? t("common.copied")
                      : t("pairing.inviteCopyCode")}
                  </Button>
                </div>
              </div>

              <div className="pairing-meta-grid">
                <div className="pairing-meta-cell">
                  <span className="detail-label">{t("pairing.inviteInviteId")}</span>
                  <span className="pairing-meta-value">
                    {created.invite_id}
                    <button
                      type="button"
                      className="copy-icon"
                      aria-label={t("pairing.copyInviteIdAria", { id: created.invite_id })}
                      onClick={() =>
                        void copyField(
                          "invite-id",
                          created.invite_id,
                          t("pairing.inviteInviteId"),
                        )
                      }
                    >
                      {copiedField === "invite-id" ? (
                        <Check className="h-2.5 w-2.5" />
                      ) : (
                        <Copy className="h-2.5 w-2.5" />
                      )}
                    </button>
                  </span>
                </div>
                <div className="pairing-meta-cell">
                  <span className="detail-label">{t("pairing.inviteRoleMeta")}</span>
                  <span className="pairing-meta-value">{roleText(created.role)}</span>
                </div>
                <div className="pairing-meta-cell">
                  <span className="detail-label">{t("pairing.inviteEndpointMeta")}</span>
                  <span className="pairing-meta-value">{created.endpoint_id}</span>
                </div>
                <div className="pairing-meta-cell">
                  <span className="detail-label">{t("pairing.inviteLabelMeta")}</span>
                  <span className="pairing-meta-value">{created.label ?? "—"}</span>
                </div>
                <div className="pairing-meta-cell">
                  <span className="detail-label">{t("pairing.inviteExpiresMeta")}</span>
                  <span className="pairing-meta-value">
                    {formatTimestamp(created.expires_at_unix_ms)}
                  </span>
                </div>
              </div>

              <div className="pairing-command-block">
                <div className="field-label">{t("pairing.inviteCliLabel")}</div>
                <p className="field-hint">{t("pairing.inviteCliHint")}</p>
                {created.role === "host" && (
                  <p className="field-hint">{t("pairing.inviteHostCliHint")}</p>
                )}
                <div className="pairing-command-row">
                  <code className="pairing-command">{command}</code>
                  <Button
                    type="button"
                    variant="outline"
                    onClick={() =>
                      void copyField("command", command, t("pairing.inviteCliLabel"))
                    }
                  >
                    {copiedField === "command" ? (
                      <Check className="h-3 w-3" />
                    ) : (
                      <Copy className="h-3 w-3" />
                    )}
                    {copiedField === "command"
                      ? t("common.copied")
                      : t("pairing.inviteCopyCommand")}
                  </Button>
                </div>
              </div>
            </div>
            <DialogFooter>
              <Button
                type="button"
                variant="outline"
                onClick={() => {
                  setCreated(null);
                  setSubmitError(null);
                  setErrors({});
                  setCopiedField(null);
                }}
              >
                {t("pairing.inviteCreateAnother")}
              </Button>
              <Button type="button" onClick={() => onOpenChange(false)}>
                {t("pairing.inviteDone")}
              </Button>
            </DialogFooter>
          </>
        ) : (
          <form onSubmit={(event) => void handleSubmit(event)} noValidate>
            <div className="space-y-4 px-5 py-4">
              <div>
                <div className="field-label">{t("pairing.inviteRoleLabel")}</div>
                <div className="invite-role-toggle" role="group" aria-label={t("pairing.inviteRoleLabel")}>
                  <button
                    type="button"
                    className={`invite-role-option ${role === "host" ? "selected" : ""}`}
                    aria-pressed={role === "host"}
                    onClick={() => setRole("host")}
                  >
                    {t("pairing.inviteRoleHost")}
                  </button>
                  <button
                    type="button"
                    className={`invite-role-option ${role === "client" ? "selected" : ""}`}
                    aria-pressed={role === "client"}
                    onClick={() => setRole("client")}
                  >
                    {t("pairing.inviteRoleClient")}
                  </button>
                </div>
              </div>

              <div>
                <label className="field-label" htmlFor="pair-invite-endpoint">
                  {t("pairing.inviteEndpointSelectLabel")}
                </label>
                {endpoints.length > 0 && (
                  <select
                    id="pair-invite-endpoint"
                    className="devices-select pairing-input"
                    value={endpointChoice}
                    onChange={(event) => setEndpointChoice(event.target.value)}
                  >
                    {endpoints.map((endpoint) => (
                      <option key={endpoint} value={endpoint}>
                        {endpoint}
                      </option>
                    ))}
                    <option value={CUSTOM_ENDPOINT}>
                      {t("pairing.inviteEndpointCustomOption")}
                    </option>
                  </select>
                )}
                {endpointChoice === CUSTOM_ENDPOINT && (
                  <input
                    id="pair-invite-custom-endpoint"
                    className="text-input"
                    value={customEndpoint}
                    placeholder={t("pairing.inviteEndpointPlaceholder")}
                    aria-label={t("pairing.inviteEndpointCustomLabel")}
                    autoComplete="off"
                    spellCheck={false}
                    onChange={(event) => setCustomEndpoint(event.target.value)}
                  />
                )}
                {errors.endpoint && (
                  <p className="field-error" role="alert">
                    {errors.endpoint}
                  </p>
                )}
              </div>

              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="field-label" htmlFor="pair-invite-label">
                    {t("pairing.inviteLabelLabel")}{" "}
                    <span className="field-optional">{t("common.optional")}</span>
                  </label>
                  <input
                    id="pair-invite-label"
                    className="text-input"
                    value={label}
                    placeholder={t("pairing.inviteLabelPlaceholder")}
                    autoComplete="off"
                    onChange={(event) => setLabel(event.target.value)}
                  />
                  {errors.label && (
                    <p className="field-error" role="alert">
                      {errors.label}
                    </p>
                  )}
                </div>
                <div>
                  <label className="field-label" htmlFor="pair-invite-ttl">
                    {t("pairing.inviteTtlLabel")}{" "}
                    <span className="field-optional">{t("common.optional")}</span>
                  </label>
                  <input
                    id="pair-invite-ttl"
                    className="text-input"
                    inputMode="numeric"
                    value={ttl}
                    placeholder={t("pairing.inviteTtlPlaceholder")}
                    onChange={(event) => setTtl(event.target.value)}
                  />
                  {errors.ttl && (
                    <p className="field-error" role="alert">
                      {errors.ttl}
                    </p>
                  )}
                </div>
              </div>
              <p className="field-hint">
                {t("pairing.inviteTtlHint", {
                  min: 1,
                  max: MAX_INVITE_TTL_SECS,
                })}
              </p>

              {submitError && (
                <div className="pairing-warning error" role="alert">
                  {submitError}
                </div>
              )}
            </div>
            <DialogFooter>
              <Button
                type="button"
                variant="outline"
                disabled={submitting}
                onClick={() => onOpenChange(false)}
              >
                {t("common.cancel")}
              </Button>
              <Button type="submit" disabled={submitting}>
                {submitting ? t("pairing.inviteSubmitting") : t("pairing.inviteSubmit")}
              </Button>
            </DialogFooter>
          </form>
        )}
      </DialogContent>
    </Dialog>
  );
}
