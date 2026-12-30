import type { ComponentProps, KeyboardEvent, MouseEvent, PointerEvent } from "react";

import { MenuItem } from "@/components/ui/menu";
import { HeldButton } from "@/components/ui/tips";
import { usePress } from "@/hooks/use-press";

/*
 * `usePress` as components, for the composer. Its handlers read refs, and the
 * React Compiler leaves a component as written that hands such a handler to a
 * function while it renders: then every key typed redraws the pickers (ADR-215).
 * As a prop a handler is fine.
 */

type Pressed = {
  /** Everything the press is a yes to (`usePress`). */
  about: string;
  onClick: (event: MouseEvent<HTMLElement>) => void;
  onKeyDown?: (event: KeyboardEvent<HTMLElement>) => void;
  onPointerDown?: (event: PointerEvent<HTMLElement>) => void;
};
type Handled = "type" | "onClick" | "onKeyDown" | "onPointerDown" | "onBlur";

export function PressButton({
  about,
  ...props
}: Pressed & Omit<ComponentProps<"button">, Handled>) {
  const press = usePress();
  return <button type="button" {...press.button(about, props)} />;
}

export function PressHeldButton({
  about,
  ...props
}: Pressed & Omit<ComponentProps<typeof HeldButton>, Handled>) {
  const press = usePress();
  return <HeldButton {...press.button(about, props)} />;
}

export function PressMenuItem({
  about,
  onSelect,
  ...props
}: { about: string; onSelect: () => void } & Omit<ComponentProps<typeof MenuItem>, "onSelect">) {
  const press = usePress();
  return <MenuItem {...props} {...press.item(about, onSelect)} />;
}
