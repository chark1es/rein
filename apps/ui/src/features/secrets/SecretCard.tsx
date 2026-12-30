import { SwapLabel } from "@/components/common/SwapLabel";
import "@/styles/secrets.css";

import { ExternalLinkIcon, EyeIcon, EyeOffIcon, KeyRoundIcon, LockIcon } from "lucide-react";
import { type FormEvent, useId, useState } from "react";
import { useTranslation } from "react-i18next";
import { HeldButton } from "@/components/ui/tips";
import type { SecretRequestField } from "@/gen";
import { usePress } from "@/hooks/use-press";
import { errorWords, ReinRequestError } from "@/lib/client/errors";
import { absoluteTime } from "@/lib/format";
import { openExternalUrl } from "@/lib/platform/openExternal";
import { threadTarget } from "@/lib/store/appStore";
import type { SecretRequestItem } from "@/lib/store/projection";

/**
 * Sends the person's answer to the thread's own computer. The values go in
 * this one request over the encrypted connection and are not kept anywhere
 * in the app: not in the store, a draft or the saved threads.
 */
export async function answerSecretRequest(
  threadId: string,
  requestId: string,
  values: Record<string, string> | null,
): Promise<void> {
  const { threadId: own, client } = threadTarget(threadId);
  if (!client) throw new Error("offline");
  await client.request({
    type: "answer_secret_request",
    thread_id: own,
    request_id: requestId,
    answer: values === null ? { type: "decline" } : { type: "save", values },
  });
}

function hostOf(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

/**
 * What the card promises about echoes (ADR-151): only fields the agent
 * marked secret are hidden if it prints them; a plain field (an email next
 * to a password) is named as one that can appear as typed, in the
 * language's own list form.
 */
export function echoNote(
  fields: readonly SecretRequestField[],
  language: string,
): { key: "card.echoAll" | "card.echoNone" | "card.echoOne" | "card.echoSome"; plain: string } {
  const plain = fields.filter((field) => !field.secret).map((field) => field.label);
  if (plain.length === 0) {
    return { key: fields.length === 1 ? "card.echoOne" : "card.echoAll", plain: "" };
  }
  if (plain.length === fields.length) return { key: "card.echoNone", plain: "" };
  let list: string;
  try {
    list = new Intl.ListFormat(language, { type: "conjunction" }).format(plain);
  } catch {
    list = new Intl.ListFormat(undefined, { type: "conjunction" }).format(plain);
  }
  return { key: "card.echoSome", plain: list };
}

/**
 * A secret card an agent opened (ADR-151): a form while it waits, then one
 * quiet line that keeps the label and how it ended, never a value.
 */
export function SecretCard({ item, threadId }: { item: SecretRequestItem; threadId: string }) {
  // A card saved for offline keeps only its label and state (no fields), so
  // it shows as its line until the live thread brings the card back.
  if (item.status !== "pending" || item.request.fields.length === 0) {
    return <SecretLine item={item} />;
  }
  return <SecretForm item={item} threadId={threadId} />;
}

function SecretLine({ item }: { item: SecretRequestItem }) {
  const { t } = useTranslation("secrets");
  return (
    <div className="q-secret-line" data-status={item.status}>
      <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
      <span className="lbl">{item.request.label}</span>
      <span aria-hidden>·</span>
      <span className="st">{t(`status.${item.status}`)}</span>
    </div>
  );
}

function SecretForm({ item, threadId }: { item: SecretRequestItem; threadId: string }) {
  const { t, i18n } = useTranslation("secrets");
  const { request } = item;
  const echo = echoNote(request.fields, i18n.language);
  // A Map, never a plain object: a field may be called `constructor` or
  // `toString`, which an object would answer with an inherited function.
  const [values, setValues] = useState<ReadonlyMap<string, string>>(() => new Map());
  const [busy, setBusy] = useState<"save" | "decline" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const press = usePress();
  // Typed values live only in this component's state and go with it.
  const single = request.fields.length === 1;
  const complete = request.fields.every((field) => (values.get(field.name) ?? "").trim() !== "");

  const send = async (answer: Record<string, string> | null) => {
    setBusy(answer === null ? "decline" : "save");
    setError(null);
    try {
      await answerSecretRequest(threadId, request.request_id, answer);
      setValues(new Map());
    } catch (caught) {
      const words =
        caught instanceof ReinRequestError
          ? errorWords(caught.proto)
          : { message: t("card.failed"), hint: null };
      setError(words.hint ? `${words.message} ${words.hint}` : words.message);
    } finally {
      setBusy(null);
    }
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!complete || busy) return;
    // Own properties only, whatever the field names are.
    void send(Object.fromEntries(values));
  };

  return (
    <form
      className="q-scard"
      aria-label={request.label}
      onSubmit={submit}
      autoComplete="off"
      data-testid="secret-card"
    >
      <div className="q-secret-head">
        <span className="q-secret-tag">
          <KeyRoundIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          {t("card.tag")}
        </span>
        <span className="q-faint">
          {t("card.waitsUntil", { time: absoluteTime(request.expires_at) })}
        </span>
      </div>
      <div>
        <h3 className="q-secret-title">{request.label}</h3>
        <p className="q-secret-reason">{request.reason}</p>
      </div>
      {request.url ? (
        <button
          type="button"
          className="q-btn ghost q-secret-link"
          onClick={() => void openExternalUrl(request.url ?? "")}
        >
          <ExternalLinkIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
          <span>{t("card.openPage", { host: hostOf(request.url) })}</span>
        </button>
      ) : null}
      <fieldset className="q-secret-fields" disabled={busy !== null}>
        {request.fields.map((field) => (
          <SecretInput
            key={field.name}
            field={field}
            // One value needs no label of its own: the card's title names it.
            label={single ? null : field.label}
            ariaLabel={single ? request.label : field.label}
            value={values.get(field.name) ?? ""}
            onChange={(value) => setValues((current) => new Map(current).set(field.name, value))}
          />
        ))}
      </fieldset>
      <p className="q-secret-note">
        <LockIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
        <span>
          {t("card.privacy")} {t(echo.key, { plain: echo.plain })}
        </span>
      </p>
      {error ? (
        <p className="q-secret-error" role="alert">
          {error}
        </p>
      ) : null}
      <div className="q-secret-foot">
        <button
          type="button"
          className="q-btn ghost"
          disabled={busy !== null}
          {...press.button(request.request_id, { onClick: () => void send(null) })}
        >
          {t("card.decline")}
        </button>
        <HeldButton
          type="submit"
          className="q-btn primary"
          disabled={busy !== null}
          reason={complete ? null : t("card.fillEvery")}
        >
          <SwapLabel labels={[t("card.save"), t("card.saving")]} on={busy === "save"} />
        </HeldButton>
      </div>
    </form>
  );
}

function SecretInput({
  field,
  label,
  ariaLabel,
  value,
  onChange,
}: {
  field: SecretRequestField;
  label: string | null;
  ariaLabel: string;
  value: string;
  onChange: (value: string) => void;
}) {
  const { t } = useTranslation("secrets");
  const id = useId();
  const [shown, setShown] = useState(false);
  const masked = field.secret && !shown;
  return (
    <div className="q-secret-field">
      {label ? <label htmlFor={id}>{label}</label> : null}
      <div className="q-secret-input">
        <input
          id={id}
          className="q-input q-mono"
          type={masked ? "password" : "text"}
          aria-label={label ? undefined : ariaLabel}
          placeholder={field.placeholder ?? undefined}
          value={value}
          // A secret is never offered to the browser's or the OS's
          // autofill, spell checker or password manager.
          autoComplete={field.secret ? "new-password" : "off"}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          data-1p-ignore
          data-lpignore="true"
          onChange={(event) => onChange(event.target.value)}
        />
        {field.secret ? (
          <button
            type="button"
            className="q-secret-reveal"
            aria-label={shown ? t("card.hide") : t("card.show")}
            aria-pressed={shown}
            onClick={() => setShown((current) => !current)}
          >
            {shown ? (
              <EyeOffIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            ) : (
              <EyeIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
            )}
          </button>
        ) : null}
      </div>
    </div>
  );
}
