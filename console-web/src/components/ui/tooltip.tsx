import type { ComponentPropsWithoutRef } from "react";
import * as TooltipPrimitive from "@radix-ui/react-tooltip";
import { cn } from "../../lib/utils";

export const TooltipProvider = TooltipPrimitive.Provider;
export const Tooltip = TooltipPrimitive.Root;
export const TooltipTrigger = TooltipPrimitive.Trigger;

export function TooltipContent({
  className,
  sideOffset = 6,
  ...props
}: ComponentPropsWithoutRef<typeof TooltipPrimitive.Content>) {
  return (
    <TooltipPrimitive.Portal>
      <TooltipPrimitive.Content
        sideOffset={sideOffset}
        className={cn(
          "z-[70] max-w-[260px] rounded-md border border-[#2a4664] bg-[#0c1727] px-2.5 py-1.5 font-mono text-[12px] leading-relaxed tracking-[0.04em] text-[#cfe0f4] shadow-[0_12px_32px_rgba(0,0,0,0.55)]",
          className,
        )}
        {...props}
      />
    </TooltipPrimitive.Portal>
  );
}
