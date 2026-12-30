import { Input as InputPrimitive } from "@ui-sdk/react/input";
import type * as React from "react";

import { cn } from "@/lib/utils";

const fieldClasses = [
  "w-full min-w-0 rounded-lg border border-input bg-card text-sm text-foreground",
  "transition-[border-color,box-shadow] duration-micro ease-enter",
  "outline-none selection:bg-sel placeholder:text-fg-3",
  "hover:border-(--input-hover) focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/25",
  "aria-invalid:border-destructive aria-invalid:focus-visible:ring-destructive/20",
  "data-disabled:cursor-not-allowed data-disabled:opacity-(--disabled-opacity) data-readonly:bg-muted",
  "phone:rounded-lg phone:text-lg",
];

/**
 * A phone keyboard capitalizes and corrects what is typed unless told not to,
 * which breaks commands, paths, names and searches. A field that already says
 * its text is not prose (`spellCheck={false}`, or a type that holds none) gets
 * both off. The caller's own props are spread after these and win.
 */
function literalText({ spellCheck, type }: { spellCheck?: unknown; type?: unknown }) {
  const literal =
    spellCheck === false ||
    spellCheck === "false" ||
    (typeof type === "string" && ["search", "url", "email", "password"].includes(type));
  return literal ? { autoCapitalize: "none", autoCorrect: "off" } : {};
}

type InputProps = Omit<React.ComponentProps<typeof InputPrimitive>, "className"> & {
  className?: string;
};

function Input({ className, ...props }: InputProps) {
  return (
    <InputPrimitive
      className={cn(fieldClasses, "h-7 px-2.5 phone:h-11 phone:px-3", className)}
      {...literalText(props)}
      {...props}
    />
  );
}

export { fieldClasses, Input, type InputProps, literalText };
