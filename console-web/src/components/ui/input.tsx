import type { InputHTMLAttributes } from "react";
import { cn } from "../../lib/utils";

export function Input({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      className={cn(
        "flex h-9 w-full rounded-md border border-[#22364f] bg-[#070d16] px-3 font-mono text-[15px] text-[#e7eefb] outline-none transition-colors placeholder:text-[#4f647f] focus:border-[#38bdf8]/70 focus:ring-1 focus:ring-[#38bdf8]/25 disabled:cursor-not-allowed disabled:opacity-50",
        className,
      )}
      {...props}
    />
  );
}
