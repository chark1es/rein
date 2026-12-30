import { Loader2Icon, RotateCwIcon, Undo2Icon, WandSparklesIcon } from "lucide-react";
import { type RefObject, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import type { HarnessKind } from "@/gen";
import { toProtoError } from "@/lib/client/errors";
import { translateNamespace } from "@/lib/i18n";
import { getClient, navigate, pushToast, threadTarget, useApp } from "@/lib/store/appStore";
import { readPromptInstructions, readPromptModel } from "./promptModel";

/** The parent keys this by draft slot (including queue edits). */
export function EnhancePromptButton({
  threadId,
  harness,
  model,
  selection,
  text,
  target,
  disabled,
  onChange,
}: {
  threadId?: string;
  harness: HarnessKind;
  model: string;
  /** The explicit choice, stable while the default model is being detected. */
  selection: string;
  text: string;
  target: RefObject<HTMLTextAreaElement | null>;
  disabled: boolean;
  onChange: (text: string) => void;
}) {
  const { t } = useTranslation("composer");
  const machine = useApp((state) => state.focus);
  const [status, setStatus] = useState<"idle" | "busy" | "retry">("idle");
  const busy = status === "busy";
  const [undo, setUndo] = useState<{ before: string; after: string } | null>(null);
  const pending = useRef<symbol | null>(null);

  // Never write into a different draft, even after typing and then deleting
  // the same characters, switching models, or sending while the model works.
  // biome-ignore lint/correctness/useExhaustiveDependencies: each change invalidates the outstanding request.
  useLayoutEffect(() => {
    setStatus("idle");
    return () => {
      pending.current = null;
    };
  }, [machine, harness, selection, disabled, text]);

  useLayoutEffect(() => {
    if (undo && undo.after !== text) setUndo(null);
  }, [text, undo]);

  function replace(value: string) {
    const box = target.current;
    onChange(value);
    requestAnimationFrame(() => {
      if (!box || target.current !== box || box.value !== value) return;
      box.focus();
      box.setSelectionRange(value.length, value.length);
    });
  }

  async function enhance() {
    if (pending.current || !text.trim() || disabled) return;
    const token = Symbol();
    pending.current = token;
    setStatus("busy");
    try {
      const { client, key } = threadId
        ? threadTarget(threadId)
        : { client: getClient(), key: machine };
      if (!client) throw new Error(t("enhance.disconnected"));
      const choice = readPromptModel(key);
      const result = await client.request(
        {
          type: "enhance_prompt",
          prompt: text,
          instructions:
            readPromptInstructions(key) ??
            (await translateNamespace("settings", "chat.defaultPrompt")),
          harness: choice && "harness" in choice ? choice.harness : harness,
          model: choice?.model ?? model,
          generator_id: choice && "generator_id" in choice ? choice.generator_id : null,
        },
        { timeoutMs: 130_000 },
      );
      if (pending.current !== token || target.current?.value !== text) return;
      if (result.type !== "prompt_enhanced" || !result.text.trim()) {
        throw new Error(t("enhance.empty"));
      }
      if (result.text.trim() === text.trim()) {
        pushToast({ variant: "info", title: t("enhance.unchanged") });
        return;
      }
      setUndo({ before: text, after: result.text });
      replace(result.text);
    } catch (error) {
      if (pending.current !== token) return;
      setStatus("retry");
      pushToast({
        variant: "error",
        title: t("enhance.failed"),
        description: toProtoError(error).message,
        action: {
          label: t("enhance.settings"),
          onClick: () =>
            navigate({ kind: "placeholder", surface: "settings", path: "/settings/chat" }),
        },
      });
    } finally {
      if (pending.current === token) {
        pending.current = null;
        setStatus((current) => (current === "busy" ? "idle" : current));
      }
    }
  }

  const [label, Icon] = busy
    ? [t("enhance.busy"), Loader2Icon]
    : undo
      ? [t("enhance.undo"), Undo2Icon]
      : status === "retry"
        ? [t("enhance.retry"), RotateCwIcon]
        : [t("enhance.label"), WandSparklesIcon];
  return (
    <Tip lazy side="top" label={label}>
      <button
        type="button"
        className="q-ibtn"
        aria-busy={busy}
        aria-label={label}
        disabled={busy || disabled || !text.trim()}
        onClick={() => {
          if (undo) {
            setUndo(null);
            replace(undo.before);
          } else {
            void enhance();
          }
        }}
      >
        <Icon
          className={busy ? "q-icon motion-safe:animate-spin" : "q-icon"}
          strokeWidth={1.5}
          aria-hidden
        />
      </button>
    </Tip>
  );
}
