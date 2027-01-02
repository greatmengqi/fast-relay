import type { ButtonHTMLAttributes } from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "../../lib/utils";

const buttonVariants = cva(
  "inline-flex cursor-pointer select-none items-center justify-center gap-1.5 rounded-md font-mono text-[13.5px] font-semibold uppercase tracking-[0.08em] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-sky-400/60 disabled:pointer-events-none disabled:opacity-50",
  {
    variants: {
      variant: {
        default:
          "border border-sky-400/40 bg-sky-500/15 text-sky-100 hover:bg-sky-500/25",
        outline:
          "border border-[#263a56] bg-[#0a1320] text-[#b4c3d8] hover:border-[#3b5a80] hover:text-[#e7eefb]",
        ghost:
          "border border-transparent bg-transparent text-[#8ea3bd] hover:bg-[#0e1a2a] hover:text-[#e7eefb]",
        destructive:
          "border border-rose-400/40 bg-rose-500/15 text-rose-100 hover:bg-rose-500/25",
      },
      size: {
        default: "h-8 px-3",
        sm: "h-6 px-2 text-[12px]",
        icon: "h-8 w-8 p-0",
      },
    },
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

export interface ButtonProps
  extends ButtonHTMLAttributes<HTMLButtonElement>,
    VariantProps<typeof buttonVariants> {}

export function Button({ className, variant, size, ...props }: ButtonProps) {
  return <button className={cn(buttonVariants({ variant, size }), className)} {...props} />;
}

export { buttonVariants };
