import { LoaderCircleIcon } from "lucide-react";
import { createElement } from "react";
import { toast } from "sonner";

export type ToastVariant = "error" | "info" | "success";

export type ToastId = string | number;

export type ToastAction = {
  label: string;
  onClick: () => void;
};

export type ToastInput = {
  title: string;
  description?: string;
  variant?: ToastVariant;
  ttlMs?: number;
  /** A follow-up the person can take from the toast, like Undo. */
  action?: ToastAction;
  /** A fixed id, for a toast its owner dismisses later; by default the words are the id. */
  id?: ToastId;
  /** Runs when the toast is closed: by the person, or by `dismissToast`. */
  onDismiss?: () => void;
};

const SHOW = { error: toast.error, info: toast.info, success: toast.success } as const;

export const TOAST_DURATION = 4500;
const ERROR_DURATION = 8000;

/**
 * The one way the app raises a notification. Words are already translated.
 * The same message raised again replaces the one on screen instead of stacking.
 */
export function pushToast(input: ToastInput): ToastId {
  const { action } = input;
  const variant = input.variant ?? "info";
  const duration = input.ttlMs ?? (variant === "error" ? ERROR_DURATION : undefined);
  return SHOW[variant](input.title, {
    id: input.id ?? `${variant}\u0000${input.title}\u0000${input.description ?? ""}`,
    ...(input.description ? { description: input.description } : {}),
    ...(duration === undefined ? {} : { duration }),
    ...(action ? { action: { label: action.label, onClick: () => action.onClick() } } : {}),
    ...(input.onDismiss ? { onDismiss: () => input.onDismiss?.() } : {}),
  });
}

// Sonner's loading type disables both close and swipe. Use a regular
// notification with a spinner, and remember dismissal through progress updates.
const spinner = createElement(LoaderCircleIcon, {
  className: "size-4 animate-spin text-muted-foreground motion-reduce:animate-none",
  "aria-hidden": true,
});
const progress = new Map<ToastId, { dismissed: boolean }>();

/**
 * A long-running operation's toast, updated in place under one `id` until it
 * is dismissed: it stays up with a spinner and an optional action like Cancel.
 */
export function progressToast(
  id: ToastId,
  input: { title: string; description?: string; action?: ToastAction },
): ToastId {
  const { action } = input;
  const current = progress.get(id) ?? { dismissed: false };
  if (current.dismissed) return id;
  progress.set(id, current);
  return toast(input.title, {
    id,
    icon: spinner,
    onDismiss: () => {
      current.dismissed = true;
    },
    duration: Number.POSITIVE_INFINITY,
    // Sonner merges updates. Clear any details the latest reading dropped.
    description: input.description ?? null,
    action: action ? { label: action.label, onClick: () => action.onClick() } : null,
  });
}

export function dismissToast(id: ToastId): void {
  progress.delete(id);
  toast.dismiss(id);
}

type Outcome<T> = string | ((value: T) => string);

/**
 * One toast for an async operation: loading while it runs, then success or
 * error in place. Resolves or rejects with the operation's own result.
 */
export async function promiseToast<T>(
  operation: Promise<T> | (() => Promise<T>),
  words: { loading: string; success: Outcome<T>; error: Outcome<unknown> },
): Promise<T> {
  let dismissed = false;
  const id = toast(words.loading, {
    icon: spinner,
    duration: Number.POSITIVE_INFINITY,
    onDismiss: () => {
      dismissed = true;
    },
  });
  let value: T;
  try {
    value = await (typeof operation === "function" ? operation() : operation);
  } catch (error) {
    if (!dismissed) {
      toast.error(typeof words.error === "function" ? words.error(error) : words.error, {
        id,
        icon: false,
        duration: ERROR_DURATION,
      });
    }
    throw error;
  }
  if (!dismissed) {
    toast.success(typeof words.success === "function" ? words.success(value) : words.success, {
      id,
      icon: false,
      duration: TOAST_DURATION,
    });
  }
  return value;
}
