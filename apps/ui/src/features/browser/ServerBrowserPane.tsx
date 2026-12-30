/**
 * The Browser tab where this app has no browser of its own (ADR-283): the
 * hosted web app, Linux, and a desktop app that is asked to. It shows the
 * browser on the thread's computer, live, with the tabs of this thread: the
 * person's own, in a private tab or one of their profiles, and its agents'.
 */

import {
  ArrowLeftIcon,
  ArrowRightIcon,
  BotIcon,
  CircleDotIcon,
  PlusIcon,
  RotateCwIcon,
  UserRoundIcon,
  XIcon,
} from "lucide-react";
import { type FormEvent, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { ChipSelect } from "@/components/common/ChipSelect";
import { SwapLabel } from "@/components/common/SwapLabel";
import { Tip } from "@/components/ui/tooltip";
import type { ServerBrowserTab, ServerBrowserView, ThreadSummary } from "@/gen";
import { onLocalLink, takeLocalLink } from "@/lib/browserLinks";
import { errorWords } from "@/lib/client/errors";
import { harnessLabel } from "@/lib/entities";
import { isImeKey } from "@/lib/softwareKeyboard";
import { cn } from "@/lib/utils";
import { hostLabel, normaliseAddress } from "./address";
import { ServerTabScreen } from "./ServerTabScreen";
import type { ServerBrowser } from "./serverBrowser";
import { PRESET_SIZES, type Preset, VIEWPORTS } from "./viewport";

/** The choice that is no profile; a profile's id starts with `bp_`. */
const PRIVATE = "private";

/** The sides a viewport may have (`BROWSER_VIEWPORT_SIDE` in rein-protocol). */
const side = (length: number) => Math.min(2560, Math.max(240, Math.round(length)));

/** A dialog the page has open, answered by who has control. */
function ServerDialogLine({
  dialog,
  mine,
  onAnswer,
}: {
  dialog: NonNullable<ServerBrowserTab["dialog"]>;
  mine: boolean;
  onAnswer: (accept: boolean, text?: string) => void;
}) {
  const { t } = useTranslation("browser");
  const [text, setText] = useState(dialog.default_text ?? "");
  const { kind, message } = dialog;
  const words =
    kind === "alert"
      ? t("dialog.says", { message })
      : kind === "before_unload"
        ? t("dialog.leave", { message })
        : t("dialog.asks", { message });
  return (
    <form
      className="q-bw-line"
      role="alert"
      onSubmit={(event) => {
        event.preventDefault();
        if (kind === "prompt") onAnswer(true, text);
        else onAnswer(true);
      }}
    >
      <span className="grow q-bw-dialog-t">{words}</span>
      {mine ? (
        <>
          {kind === "prompt" ? (
            <input
              className="q-bw-addr-in q-bw-dialog-in"
              aria-label={t("dialog.text")}
              value={text}
              onChange={(event) => setText(event.target.value)}
            />
          ) : null}
          {kind === "alert" ? null : (
            <button type="button" className="q-btn ghost" onClick={() => onAnswer(false)}>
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

export function ServerBrowserPane({
  thread,
  computer,
  view,
  browser,
  onLeave,
}: {
  thread: ThreadSummary;
  computer: string;
  view: ServerBrowserView;
  browser: ServerBrowser;
  /** Goes back to this app's own browser, where it has one. */
  onLeave?: (() => void) | undefined;
}) {
  const { t } = useTranslation(["browser"]);
  const tabs = view.tabs.filter((tab) => tab.thread_id === thread.thread_id);
  const [picked, setPicked] = useState<string | null>(null);
  const [blank, setBlank] = useState(false);
  const [profile, setProfile] = useState("");
  const [address, setAddress] = useState("");
  const [editing, setEditing] = useState(false);
  const [refused, setRefused] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const input = useRef<HTMLInputElement | null>(null);
  const body = useRef<HTMLDivElement | null>(null);
  const tab = blank ? null : (tabs.find((item) => item.id === picked) ?? tabs.at(-1) ?? null);
  const { act, open, clearError } = browser;

  const shown = tab && tab.url !== "about:blank" ? tab.url : "";
  useEffect(() => {
    if (!editing) setAddress(shown);
  }, [shown, editing]);

  // A localhost link clicked in the thread opens here: it is this computer's.
  const threadId = thread.thread_id;
  useEffect(() => {
    const take = () => {
      const url = takeLocalLink(threadId);
      if (!url) return;
      setBlank(false);
      void open({ thread_id: threadId, url }).then((made) => made && setPicked(made.id));
    };
    take();
    return onLocalLink(take);
  }, [threadId, open]);

  if (!view.control) {
    return (
      <div className="q-bw">
        <div className="q-sub-empty q-bw-state" role="status">
          <p className="q-bw-state-t">{t("browser:server.noAccessTitle")}</p>
          <p>{t("browser:server.noAccess", { computer })}</p>
        </div>
      </div>
    );
  }

  const harness = harnessLabel(thread.harness);
  const mine = tab?.control === "person";
  const label = (item: ServerBrowserTab) =>
    item.title || hostLabel(item.url) || t("browser:untitled");
  const profileName = (id: string | undefined) =>
    view.profiles.find((item) => item.id === id)?.name ?? null;

  const openNew = async (url?: string) => {
    setOpening(true);
    const made = await open({
      thread_id: threadId,
      ...(url ? { url } : {}),
      ...(profile ? { profile } : {}),
    });
    setOpening(false);
    if (!made) return;
    setPicked(made.id);
    setBlank(false);
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    setRefused(null);
    if (!address.trim()) return;
    const result = normaliseAddress(address);
    if (!result.ok) {
      setRefused(
        result.reason === "scheme"
          ? t("browser:addressError.scheme")
          : t("browser:addressError.notAddress"),
      );
      return;
    }
    setEditing(false);
    input.current?.blur();
    if (tab) void act({ type: "navigate", tab: tab.id, url: result.url });
    else void openNew(result.url);
  };
  const resize = (preset: Preset) => {
    if (!tab) return;
    const box = body.current?.getBoundingClientRect();
    const size =
      preset === "fill"
        ? { width: box?.width ?? 0, height: box?.height ?? 0 }
        : PRESET_SIZES[preset];
    void act({
      type: "resize",
      tab: tab.id,
      width: side(size.width),
      height: side(size.height),
    });
  };
  const named = tab ? profileName(tab.profile) : null;
  const usable = !!tab && mine;

  return (
    <div className="q-bw">
      <div className="q-bw-line" role="note">
        <span className="grow">{t("browser:server.where", { computer })}</span>
        {onLeave ? (
          <button type="button" className="q-btn ghost" onClick={onLeave}>
            {t("browser:server.leave")}
          </button>
        ) : null}
      </div>
      {tabs.length > 0 ? (
        <div className="q-bw-tabs" role="tablist" aria-label={t("browser:tabs")}>
          {tabs.map((item) => {
            const Icon = item.owner === "agent" ? BotIcon : item.profile ? UserRoundIcon : null;
            return (
              <div key={item.id} className={cn("q-bw-tab", item === tab && "on")}>
                <Tip lazy side="top" label={item.url}>
                  <button
                    type="button"
                    role="tab"
                    aria-selected={item === tab}
                    className="q-bw-tab-b"
                    onClick={() => {
                      setBlank(false);
                      setEditing(false);
                      setRefused(null);
                      setPicked(item.id);
                    }}
                  >
                    {Icon ? (
                      <Icon
                        className="q-icon s12 q-faint"
                        strokeWidth={1.5}
                        aria-label={
                          item.owner === "agent"
                            ? t("browser:agentTab")
                            : (profileName(item.profile) ?? undefined)
                        }
                      />
                    ) : null}
                    <span className="q-bw-tab-t">{label(item)}</span>
                  </button>
                </Tip>
                <button
                  type="button"
                  className="q-bw-tab-x"
                  aria-label={t("browser:closeTab", { title: label(item) })}
                  onClick={() => void act({ type: "close", tab: item.id })}
                >
                  <XIcon className="q-icon s12" strokeWidth={1.5} aria-hidden />
                </button>
              </div>
            );
          })}
          <Tip label={t("browser:newTab")}>
            <button
              type="button"
              className="q-ibtn q-bw-new"
              aria-label={t("browser:newTab")}
              onClick={() => {
                setBlank(true);
                setAddress("");
                setRefused(null);
                queueMicrotask(() => input.current?.focus());
              }}
            >
              <PlusIcon className="q-icon" strokeWidth={1.5} aria-hidden />
            </button>
          </Tip>
        </div>
      ) : null}

      <div className="q-rp-bar q-bw-bar">
        {(
          [
            ["back", ArrowLeftIcon, { type: "go", back: true }],
            ["forward", ArrowRightIcon, { type: "go", back: false }],
            ["reload", RotateCwIcon, { type: "reload" }],
          ] as const
        ).map(([name, Icon, request]) => (
          <Tip key={name} label={t(`browser:${name}`)}>
            <button
              type="button"
              className="q-ibtn"
              aria-label={t(`browser:${name}`)}
              disabled={!usable}
              onClick={() => tab && void act({ ...request, tab: tab.id })}
            >
              <Icon
                className={cn("q-icon", name === "reload" && tab?.loading && "q-bw-loading")}
                strokeWidth={1.5}
                aria-hidden
              />
            </button>
          </Tip>
        ))}
        <form className="q-bw-addr" onSubmit={submit}>
          <input
            ref={input}
            className={cn("q-bw-addr-in q-mono", refused && "bad")}
            aria-label={t("browser:address")}
            aria-invalid={refused ? true : undefined}
            placeholder={t("browser:addressPlaceholder")}
            spellCheck={false}
            autoCapitalize="off"
            autoCorrect="off"
            readOnly={!!tab && !mine}
            value={address}
            onFocus={(event) => {
              setEditing(true);
              event.currentTarget.select();
            }}
            onBlur={() => setEditing(false)}
            onKeyDown={(event) => {
              // The Enter that confirms a word would send the form in WebKit.
              if (event.key === "Enter" && isImeKey(event)) event.preventDefault();
            }}
            onChange={(event) => {
              setAddress(event.target.value);
              setRefused(null);
            }}
          />
        </form>
        <ChipSelect<Preset>
          size="chip"
          label={t("browser:viewport.title")}
          disabled={!usable}
          value=""
          placeholder={
            tab
              ? t("browser:viewport.size", { width: tab.width, height: tab.height })
              : t("browser:viewport.title")
          }
          options={VIEWPORTS.map((preset) => ({
            value: preset,
            label: t(`browser:viewport.${preset}`),
          }))}
          onChange={resize}
        />
      </div>

      {refused ? (
        <p className="q-bw-line bad" role="alert">
          {refused}
        </p>
      ) : browser.error ? (
        <div className="q-bw-line bad" role="alert">
          <span className="grow">{errorWords(browser.error).message}</span>
          <button type="button" className="q-btn ghost" onClick={clearError}>
            {t("browser:server.dismiss")}
          </button>
        </div>
      ) : null}
      {tab?.owner === "agent" ? (
        <div className="q-bw-line" role="status">
          {tab.recording ? (
            <CircleDotIcon
              className="q-icon s14 q-danger"
              strokeWidth={1.5}
              aria-label={t("browser:server.recording")}
            />
          ) : null}
          <span className="grow">
            {mine
              ? harness
                ? t("browser:agent.yours", { harness })
                : t("browser:agent.yoursUnnamed")
              : harness
                ? t("browser:agent.using", { harness })
                : t("browser:agent.usingUnnamed")}
          </span>
          <button
            type="button"
            className="q-btn secondary"
            onClick={() => void act({ type: "control", tab: tab.id, take: !mine })}
          >
            <SwapLabel labels={[t("browser:agent.take"), t("browser:agent.give")]} on={mine} />
          </button>
        </div>
      ) : tab && named ? (
        <p className="q-bw-line">{t("browser:server.inProfile", { name: named })}</p>
      ) : null}
      {tab?.dialog ? (
        <ServerDialogLine
          key={`${tab.id}:${tab.dialog.message}`}
          dialog={tab.dialog}
          mine={mine}
          onAnswer={(accept, text) =>
            void act({
              type: "dialog",
              tab: tab.id,
              accept,
              ...(text === undefined ? {} : { text }),
            })
          }
        />
      ) : null}
      {tab?.problem ? (
        <p className="q-bw-line bad" role="alert">
          {tab.problem}
        </p>
      ) : null}

      <div className="q-bw-body" ref={body}>
        {tab ? (
          <ServerTabScreen
            key={tab.id}
            tab={tab}
            title={label(tab)}
            onInput={(event) => void act({ type: "input", tab: tab.id, input: event })}
          />
        ) : (
          <div className="q-sub-empty q-bw-state">
            <p className="q-bw-state-t">{t("browser:empty.title")}</p>
            <p>{t("browser:empty.body", { computer })}</p>
            <div className="q-bw-pick">
              <span aria-hidden>{t("browser:server.openIn")}</span>
              <ChipSelect
                label={t("browser:server.openIn")}
                value={profile || PRIVATE}
                options={[
                  { value: PRIVATE, label: t("browser:server.private") },
                  ...view.profiles.map((item) => ({ value: item.id, label: item.name })),
                ]}
                onChange={(id) => setProfile(id === PRIVATE ? "" : id)}
              />
            </div>
            <p>{profile ? t("browser:server.profileHint") : t("browser:server.privateHint")}</p>
            {view.profiles.find((item) => item.id === profile)?.prefs.home_page ? (
              <button
                type="button"
                className="q-btn secondary"
                disabled={opening}
                onClick={() => void openNew()}
              >
                {t("browser:server.openHome")}
              </button>
            ) : null}
          </div>
        )}
      </div>
    </div>
  );
}
