import { Button as ButtonPrimitive } from "@ui-sdk/react/button";
import { cva, type VariantProps } from "class-variance-authority";
import type * as React from "react";

import { cn } from "@/lib/utils";

const buttonVariants = cva(
  [
    "hit-area relative inline-flex shrink-0 cursor-default items-center justify-center gap-1.5 whitespace-nowrap rounded-lg text-sm font-medium select-none",
    "transition-[background-color,border-color,color,opacity] duration-micro ease-enter",
    "outline-none focus-visible:outline-2 focus-visible:outline-solid focus-visible:outline-offset-2 focus-visible:outline-ring",
    "data-disabled:pointer-events-none data-disabled:opacity-(--disabled-opacity) data-pending:cursor-progress",
    "[&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-4",
  ],
  {
    variants: {
      variant: {
        // A primary that cannot be pressed is neutral, not a faded blue.
        default:
          "bg-primary text-primary-foreground hover:bg-accent-hi active:bg-accent-hi data-disabled:bg-muted data-disabled:text-fg-3 data-disabled:opacity-100",
        secondary: "border border-line-2 bg-card text-foreground hover:bg-hover active:bg-fill",
        outline:
          "border border-line-2 bg-transparent text-foreground hover:bg-accent active:bg-fill-2",
        ghost: "text-muted-foreground hover:bg-accent hover:text-foreground active:bg-fill-2",
        destructive:
          "border border-line-2 bg-card text-destructive hover:bg-danger-soft active:bg-danger-soft",
        link: "text-accent-tx underline-offset-4 hover:underline",
      },
      size: {
        // On a phone every content button is the 34 px tier (DESIGN.md
        // "Phone", the same as .q-btn); lg is a screen's one main action.
        sm: "h-6 gap-1.5 px-2 text-xs [&_svg:not([class*='size-'])]:size-3.5 phone:h-8.5 phone:rounded-lg phone:px-3 phone:text-base",
        default: "h-7 px-2.5 phone:h-8.5 phone:rounded-lg phone:px-3 phone:text-base",
        lg: "h-8 px-3 phone:h-11 phone:rounded-lg phone:px-4 phone:text-[15px]",
        icon: "size-7",
        "icon-sm": "size-6 [&_svg:not([class*='size-'])]:size-3.5",
      },
    },
    compoundVariants: [{ variant: "link", className: "h-auto px-0 phone:h-auto phone:px-0" }],
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

type ButtonProps = Omit<React.ComponentProps<typeof ButtonPrimitive>, "className"> &
  VariantProps<typeof buttonVariants> & { className?: string };

function Button({ className, variant, size, ...props }: ButtonProps) {
  return (
    <ButtonPrimitive
      data-variant={variant ?? "default"}
      data-size={size ?? "default"}
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  );
}

export { Button, type ButtonProps, buttonVariants };
