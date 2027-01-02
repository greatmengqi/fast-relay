import type { ComponentPropsWithoutRef, ReactNode } from "react";
import * as DialogPrimitive from "@radix-ui/react-dialog";
import { cn } from "../../lib/utils";
import { useI18n } from "../../i18n";

export const Sheet = DialogPrimitive.Root;
export const SheetTrigger = DialogPrimitive.Trigger;
export const SheetClose = DialogPrimitive.Close;

interface SheetContentProps extends ComponentPropsWithoutRef<typeof DialogPrimitive.Content> {
  side?: "right" | "left";
  title?: string;
  children: ReactNode;
}

export function SheetContent({
  className,
  side = "right",
  title,
  children,
  ...props
}: SheetContentProps) {
  const { t } = useI18n();
  const resolvedTitle = title ?? t("inspector.nodeInspector");
  return (
    <DialogPrimitive.Portal>
      <DialogPrimitive.Overlay className="fixed inset-0 z-40 bg-[#04080e]/38 backdrop-blur-[1px]" />
      <DialogPrimitive.Content
        className={cn(
          "fixed top-0 z-50 flex h-full w-[464px] max-w-[92vw] flex-col bg-transparent outline-none",
          side === "right" ? "right-0" : "left-0",
          className,
        )}
        {...props}
      >
        <DialogPrimitive.Title className="sr-only">{resolvedTitle}</DialogPrimitive.Title>
        <DialogPrimitive.Description className="sr-only">{resolvedTitle}</DialogPrimitive.Description>
        {children}
      </DialogPrimitive.Content>
    </DialogPrimitive.Portal>
  );
}
