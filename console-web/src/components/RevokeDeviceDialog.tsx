import { useEffect, useState } from "react";
import { AlertTriangle } from "lucide-react";
import type { DeviceRevokeResponse, DeviceView } from "../generated";
import { useI18n } from "../i18n";
import { Button } from "./ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "./ui/dialog";

interface RevokeDeviceDialogProps {
  device: DeviceView | null;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onConfirm: (deviceId: string) => Promise<DeviceRevokeResponse>;
}

export function RevokeDeviceDialog({
  device,
  open,
  onOpenChange,
  onConfirm,
}: RevokeDeviceDialogProps) {
  const { t } = useI18n();
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (open) {
      setSubmitting(false);
      setError(null);
    }
  }, [open, device?.device_id]);

  if (!device) {
    return null;
  }

  const roleLabel =
    device.role === "host" ? t("pairing.roleHost") : t("pairing.roleClient");

  async function handleConfirm(): Promise<void> {
    if (!device || submitting) {
      return;
    }
    setError(null);
    setSubmitting(true);
    try {
      await onConfirm(device.device_id);
      onOpenChange(false);
    } catch (caught) {
      const message = caught instanceof Error ? caught.message : String(caught);
      setError(t("pairing.revokeDialogFailed", { message }));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next && !submitting) {
          setError(null);
          onOpenChange(next);
        }
      }}
    >
      <DialogContent className="w-[560px]">
        <DialogHeader>
          <div className="flex items-center gap-2">
            <AlertTriangle className="h-4 w-4 text-rose-300" />
            <DialogTitle className="font-mono text-[15px] font-semibold uppercase tracking-[0.16em] text-[#fecdd3]">
              {t("pairing.revokeDialogTitle")}
            </DialogTitle>
          </div>
          <DialogDescription className="font-mono text-[12px] leading-relaxed tracking-[0.04em] text-[#9fb0c6]">
            {t("pairing.revokeDialogDescription", {
              id: device.device_id,
              role: roleLabel,
              endpoint: device.endpoint_id,
            })}
          </DialogDescription>
        </DialogHeader>

        <div className="space-y-3 px-5 py-4">
          <div className="confirm-box rose pairing-revoke-box">
            <div className="confirm-title">{t("pairing.revokeDialogTitle")}</div>
            <div className="confirm-copy">
              {device.device_id}
              {device.label ? ` · ${device.label}` : ""}
            </div>
            <p className="field-hint">{t("pairing.revokeDialogWarning")}</p>
          </div>
          {error && (
            <div className="pairing-warning error" role="alert">
              {error}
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
            {t("pairing.revokeDialogCancel")}
          </Button>
          <Button
            type="button"
            variant="destructive"
            disabled={submitting}
            onClick={() => void handleConfirm()}
          >
            {submitting
              ? t("pairing.revokeDialogRevoking")
              : t("pairing.revokeDialogConfirm")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
