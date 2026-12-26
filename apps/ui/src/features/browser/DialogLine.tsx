/**
 * A dialog an agent's page has open (ADR-275), as a line over the page. The
 * page stands still until it is answered: by the agent, or here by the person
 * once they have control of the tab.
 */

import { type FormEvent, useState } from "react";
import { useTranslation } from "react-i18next";

import { answerDialog } from "./controller";
import type { BrowserTab, PageDialog } from "./tabs";

export function DialogLine({ tab, dialog }: { tab: BrowserTab; dialog: PageDialog }) {
  const { t } = useTranslation("browser");
  const [text, setText] = useState(dialog.defaultText ?? "");
  const mine = tab.control === "person";
  const answer = (accept: boolean) => {
    // Gone already (the agent answered, or the page left): the line goes too.
    void answerDialog(
      tab.id,
      dialog.id,
      accept,
      accept && dialog.kind === "prompt" ? text : null,
    ).catch(() => undefined);
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    answer(true);
  };
  const { message } = dialog;
  const words =
    dialog.kind === "alert"
      ? t("dialog.says", { message })
      : dialog.kind === "before_unload"
        ? t("dialog.leave", { message })
        : t("dialog.asks", { message });
  return (
    <form className="q-bw-line" role="alert" onSubmit={submit}>
      <span className="grow q-bw-dialog-t">{words}</span>
      {mine ? (
        <>
          {dialog.kind === "prompt" ? (
            <input
              className="q-bw-addr-in q-bw-dialog-in"
              aria-label={t("dialog.text")}
              value={text}
              onChange={(event) => setText(event.target.value)}
            />
          ) : null}
          {dialog.kind === "alert" ? null : (
            <button type="button" className="q-btn ghost" onClick={() => answer(false)}>
              {t("dialog.cancel")}
            </button>
          )}
          <button type="submit" className="q-btn secondary">
            {t("dialog.ok")}
          </button>
        </>
      ) : (
        <span className="q-faint">{t("dialog.waits")}</span>
      )}
    </form>
  );
}
