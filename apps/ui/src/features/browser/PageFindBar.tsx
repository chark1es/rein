import { ChevronDownIcon, ChevronUpIcon, XIcon } from "lucide-react";
import { type Ref, useEffect, useImperativeHandle, useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

import { Tip } from "@/components/ui/tooltip";
import { formatNumber } from "@/lib/i18n";
import type { BrowserBridge } from "./bridge";
import { type PageFinder, type PageMatches, pageFinder } from "./pageFind";

/** The longest text to find; the shell refuses far longer ones. */
const MAX_TEXT = 500;

/** What the Browser tab's shortcuts do to an open bar. */
export type PageFindHandle = {
  focus: () => void;
  step: (back: boolean) => void;
};

/**
 * Find on page (ADR-271), a line under the Browser tab's bar: the page is a
 * native webview and would draw over anything floating on it. Enter and
 * Shift+Enter step through the matches; Escape closes.
 */
export function PageFindBar({
  bridge,
  tabId,
  handle,
  onClose,
}: {
  bridge: BrowserBridge;
  tabId: string;
  handle: Ref<PageFindHandle>;
  onClose: () => void;
}) {
  const { t } = useTranslation(["browser", "thread"]);
  const input = useRef<HTMLInputElement | null>(null);
  const finder = useRef<PageFinder | null>(null);
  const [query, setQuery] = useState("");
  const [matches, setMatches] = useState<PageMatches | null>(null);

  useEffect(() => {
    const current = pageFinder(bridge, tabId, setMatches);
    finder.current = current;
    return () => {
      finder.current = null;
      current.stop();
    };
  }, [bridge, tabId]);

  const focus = () => {
    input.current?.focus();
    input.current?.select();
  };
  // Once, as the bar opens.
  useLayoutEffect(focus, []);

  const step = (back: boolean) => {
    if (query !== "") finder.current?.find(query, back);
  };
  useImperativeHandle(handle, () => ({ focus, step }));

  const count = matches?.count;
  const status = !matches
    ? null
    : !matches.found
      ? t("thread:find.none")
      : count?.current
        ? t("thread:find.count", {
            current: formatNumber(count.current),
            total: formatNumber(count.total),
          })
        : null;
  const idle = query === "" || matches?.found === false;

  return (
    <search className="q-bw-line q-bw-find" aria-label={t("browser:find")}>
      <input
        ref={input}
        className="q-bw-find-in"
        value={query}
        maxLength={MAX_TEXT}
        placeholder={t("browser:find")}
        aria-label={t("browser:find")}
        spellCheck={false}
        autoCapitalize="none"
        autoCorrect="off"
        onChange={(event) => {
          setQuery(event.target.value);
          finder.current?.find(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Enter") {
            event.preventDefault();
            step(event.shiftKey);
          } else if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onClose();
          }
        }}
      />
      <span className="q-bw-find-count q-num" aria-live="polite">
        {status}
      </span>
      <Tip label={t("thread:find.previous")}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("thread:find.previous")}
          aria-disabled={idle}
          onClick={() => step(true)}
        >
          <ChevronUpIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      <Tip label={t("thread:find.next")}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("thread:find.next")}
          aria-disabled={idle}
          onClick={() => step(false)}
        >
          <ChevronDownIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
      <Tip label={t("thread:find.close")}>
        <button
          type="button"
          className="q-ibtn"
          aria-label={t("thread:find.close")}
          onClick={onClose}
        >
          <XIcon className="q-icon s14" strokeWidth={1.5} aria-hidden />
        </button>
      </Tip>
    </search>
  );
}
