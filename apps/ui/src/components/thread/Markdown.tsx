import "@/styles/codeBlock.css";
import { CheckIcon, CopyIcon } from "lucide-react";
import {
  createContext,
  memo,
  type ReactNode,
  Suspense,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import ReactMarkdown, { type Components, type Options } from "react-markdown";
import remarkGfm from "remark-gfm";
import { SegmentedControl, SegmentedControlItem } from "@/components/ui/segmented-control";
import { previewLinkOpens, previewPathFromLink } from "@/features/preview/previewLink";
import { useThreadFind } from "@/features/threadFind/store";
import { keptBlock } from "@/lib/blockCache";
import { isLocalLink, openLocalLink } from "@/lib/browserLinks";
import { copyText } from "@/lib/clipboard";
import {
  CODE_REF_ATTRIBUTE,
  keepLocalUrls,
  parseFileRef,
  remarkInlineFileRefs,
  remarkKeepWindowsPaths,
} from "@/lib/fileRefs";
import { cachedHighlight, rememberHighlight } from "@/lib/highlightCache";
import { plainBlock, plainSegments, splitMarkdownBlocks } from "@/lib/markdownBlocks";
import { copyMath, mayContainMath, useMathRendering } from "@/lib/math/detect";
import type { Drawing } from "@/lib/mermaid/drawings";
import { fold } from "@/lib/palette";
import { openPreview, resolvedTheme, useApp } from "@/lib/store/appStore";
import { codeThemeFor, useAppearance } from "@/lib/theme/appearance";
import { cn } from "@/lib/utils";
import { BlockBoundary, ChunkBoundary } from "./ChunkBoundary";
import { lazyChunk } from "./lazyChunk";
import { MermaidDiagram, useDrawing } from "./MermaidDiagram";
import {
  CodeFileReference,
  FileReference,
  MessageGallery,
  MessageImage,
  MessageThreadContext,
} from "./MessageMedia";

function languageOf(className: string | undefined): string | null {
  const match = /language-([\w+-]+)/.exec(className ?? "");
  return match?.[1] ?? null;
}

/**
 * True inside the block of a reply that is still being written. Its code is
 * not highlighted until it stops changing: Shiki on every token is the
 * costliest part of a streaming reply, and the colours would flicker anyway.
 */
const StreamingBlock = createContext(false);

/**
 * Past this a block stays plain text with its language label: Shiki on a
 * 2,000-line file or a large JSON dump holds the main thread for seconds.
 */
export const HIGHLIGHT_MAX_LINES = 1_500;
export const HIGHLIGHT_MAX_CHARS = 200_000;

/** Whether a code block is small enough to colour. */
export function canHighlight(code: string): boolean {
  if (code.length > HIGHLIGHT_MAX_CHARS) return false;
  let lines = 1;
  for (let index = code.indexOf("\n"); index >= 0; index = code.indexOf("\n", index + 1)) {
    lines += 1;
    if (lines > HIGHLIGHT_MAX_LINES) return false;
  }
  return true;
}

/** A block's source, highlighted once it has settled. */
function CodeSource({ code, language }: { code: string; language: string | null }) {
  const theme = useApp((state) => state.ui.theme);
  // Follows the theme too (ADR-150): High contrast uses GitHub's
  // high-contrast pair, and other themes their own syntax tokens.
  const appearance = useAppearance();
  const shikiTheme = codeThemeFor(resolvedTheme(theme), appearance);
  const streaming = useContext(StreamingBlock);
  // A block seen before paints highlighted at once instead of plain first.
  const [html, setHtml] = useState<string | null>(() =>
    language ? cachedHighlight(code, language, shikiTheme) : null,
  );

  useEffect(() => {
    if (!language || !canHighlight(code)) {
      setHtml(null);
      return;
    }
    const cached = cachedHighlight(code, language, shikiTheme);
    if (cached !== null) {
      setHtml(cached);
      return;
    }
    if (streaming) {
      setHtml(null);
      return;
    }
    let cancelled = false;
    void (async () => {
      try {
        const { highlightCode } = await import("@/lib/theme/codeTheme");
        const output = await highlightCode(code, language, shikiTheme, () => cancelled);
        if (output === null) return;
        rememberHighlight(code, language, shikiTheme, output);
        if (!cancelled) setHtml(output);
      } catch {
        if (!cancelled) setHtml(null);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [code, language, shikiTheme, streaming]);

  return html ? (
    <div
      className="overflow-x-auto overscroll-x-contain text-code [&>pre]:p-2.5"
      // Shiki escapes the source before wrapping it in spans.
      // biome-ignore lint/security/noDangerouslySetInnerHtml: highlighted markup is generated from text
      dangerouslySetInnerHTML={{ __html: html }}
    />
  ) : (
    <pre className="overflow-x-auto overscroll-x-contain p-2.5 font-mono text-code text-fg">
      <code>{code}</code>
    </pre>
  );
}

/** One of the Copy button's two labels; both are laid out, so its width never changes. */
function CopyLabel({
  shown,
  icon,
  children,
}: {
  shown: boolean;
  icon: ReactNode;
  children: ReactNode;
}) {
  return (
    <span className="q-swap-i flex items-center justify-end gap-1" data-on={shown ? "" : undefined}>
      {icon}
      {children}
    </span>
  );
}

/** A code well. A block with a drawing passes it as `drawing`, and its switch as `view`. */
function CodeBlock({
  code,
  language,
  view,
  drawing,
}: {
  code: string;
  language: string | null;
  view?: ReactNode;
  drawing?: ReactNode;
}) {
  const { t } = useTranslation(["thread", "common"]);
  const [copied, setCopied] = useState(false);

  const copy = () => {
    void copyText(code).then((done) => {
      if (!done) return;
      setCopied(true);
      setTimeout(() => setCopied(false), 1_400);
    });
  };

  return (
    // `clip`, not `hidden`: a scroll container here would hold the sticky header.
    <div
      dir="ltr"
      className="group/code relative my-2 overflow-clip rounded-lg border border-line bg-bg-sunk"
    >
      <div
        className={cn(
          "q-cb-head flex h-7 items-center gap-2 border-b border-line px-2.5",
          view && "h-8 pr-1 phone:h-10",
        )}
      >
        <span className="text-caption text-fg-3">{language ?? "text"}</span>
        <button
          type="button"
          className="q-cb-copy ml-auto text-caption text-fg-3 opacity-0 transition-opacity duration-micro hover:text-fg focus-visible:opacity-100 group-hover/code:opacity-100"
          onClick={copy}
          aria-label={t("code.copy")}
          data-find-skip=""
        >
          <span className="q-swap">
            <CopyLabel shown={!copied} icon={<CopyIcon className="size-3" />}>
              {t("common:copy")}
            </CopyLabel>
            <CopyLabel shown={copied} icon={<CheckIcon className="size-3" />}>
              {t("common:copied")}
            </CopyLabel>
          </span>
        </button>
        {view}
      </div>
      {drawing ?? <CodeSource code={code} language={language} />}
    </div>
  );
}

/**
 * A ```mermaid block: its source, then its diagram once that is drawn, with a
 * switch between the two. Whatever goes wrong, the source stays (ADR-272).
 */
function MermaidBlock({ code }: { code: string }) {
  const { t } = useTranslation("thread");
  const theme = useApp((state) => state.ui.theme);
  const streaming = useContext(StreamingBlock);
  const thread = useContext(MessageThreadContext);
  const find = useThreadFind();
  const drawing = useDrawing(code, resolvedTheme(theme), streaming);
  const [view, setView] = useState<"diagram" | "code">("diagram");
  const [broken, setBroken] = useState<Drawing | null>(null);

  if (!drawing || drawing === broken) return <CodeBlock code={code} language="mermaid" />;
  // Find in thread looks through the source, so a match in it must be on the page.
  const needle = find.open && find.threadId === thread?.threadId ? fold(find.query.trim()) : "";
  const shown = needle && fold(code).includes(needle) ? "code" : view;
  return (
    <CodeBlock
      code={code}
      language="mermaid"
      view={
        <SegmentedControl
          size="sm"
          className="phone:h-8"
          aria-label={t("diagram.view")}
          value={shown}
          onValueChange={(value) => {
            if (value === "diagram" || value === "code") setView(value);
          }}
        >
          <SegmentedControlItem value="diagram">{t("diagram.label")}</SegmentedControlItem>
          <SegmentedControlItem value="code">{t("diagram.code")}</SegmentedControlItem>
        </SegmentedControl>
      }
      drawing={
        shown === "diagram" ? (
          <MermaidDiagram drawing={drawing} onError={() => setBroken(drawing)} />
        ) : undefined
      }
    />
  );
}

/**
 * Markdown components for one message.
 *
 * Only thread messages intercept relative `.html` links, show local images
 * and turn local paths into file references (ADR-128); PR bodies and comments
 * keep the behaviour of `origin/main`. On a web link a modifier-click (or a
 * non-left button) is left to the browser, so ⌘-click still opens a new tab.
 */
export function markdownComponents(interceptHtmlLinks: boolean): Components {
  return {
    a: ({ children, href }) => {
      const preview = interceptHtmlLinks && href ? previewPathFromLink(href) : null;
      const file = interceptHtmlLinks ? parseFileRef(href) : null;
      // A relative page keeps opening in Preview as before; every other
      // local path is a file reference.
      if (href && file && !(preview && !file.absolute)) {
        return <FileReference href={href}>{children}</FileReference>;
      }
      return (
        <a
          href={href}
          target="_blank"
          rel="noreferrer noopener"
          onClick={
            preview
              ? (event) => {
                  if (!previewLinkOpens(event)) return;
                  event.preventDefault();
                  openPreview(preview);
                }
              : interceptHtmlLinks && href && isLocalLink(href)
                ? (event) => {
                    // The thread's computer's page opens inside rein (ADR-148).
                    if (!previewLinkOpens(event)) return;
                    if (openLocalLink(href)) event.preventDefault();
                  }
                : undefined
          }
        >
          {children}
        </a>
      );
    },
    ...(interceptHtmlLinks ? { img: ({ src, alt }) => <MessageImage src={src} alt={alt} /> } : {}),
    ...baseComponents,
    ...(interceptHtmlLinks ? { code: ThreadCode } : {}),
  };
}

/** A wide table scrolls sideways in place; focusable, so the arrow keys scroll it too. */
function ScrollTable({ children }: { children?: ReactNode }) {
  const { t } = useTranslation("thread");
  return (
    // biome-ignore lint/a11y/useSemanticElements: a fieldset is for form fields
    // biome-ignore lint/a11y/noNoninteractiveTabindex: a scroll area must be reachable by keyboard
    <div role="group" className="md-table" tabIndex={0} aria-label={t("table")}>
      <table>{children}</table>
    </div>
  );
}

type CodeProps = { className?: string | undefined; children?: ReactNode };

function Code({ className, children }: CodeProps) {
  const text = String(children ?? "").replace(/\n$/, "");
  const language = languageOf(className);
  if (!language && !text.includes("\n")) {
    return <code>{text}</code>;
  }
  if (language?.toLowerCase() === "mermaid") return <MermaidBlock code={text} />;
  return <CodeBlock code={text} language={language} />;
}

/** Code in a thread message, where a path in a sentence opens its file. */
function ThreadCode(props: CodeProps & { [CODE_REF_ATTRIBUTE]?: string | undefined }) {
  if (props[CODE_REF_ATTRIBUTE] === undefined) return <Code {...props} />;
  return <CodeFileReference text={String(props.children ?? "")} />;
}

const baseComponents: Components = {
  table: ({ children }) => <ScrollTable>{children}</ScrollTable>,
  code: Code,
  pre: ({ children }) => <>{children}</>,
};

/** One set each, so a block's element is the same whichever message draws it. */
const PLAIN_COMPONENTS = markdownComponents(false);
const THREAD_COMPONENTS = markdownComponents(true);

const REMARK_PLUGINS: NonNullable<Options["remarkPlugins"]> = [remarkGfm];
/** Thread messages keep Windows paths' backslashes and open paths in code (ADR-128). */
const THREAD_REMARK_PLUGINS: NonNullable<Options["remarkPlugins"]> = [
  remarkGfm,
  remarkKeepWindowsPaths as never,
  remarkInlineFileRefs as never,
];

/**
 * KaTeX and the formula scanner (ADR-149). Their chunk loads the first time a
 * block could hold math, never at startup.
 */
const mathBlock = lazyChunk(() => import("./MathMarkdownBlock").then((module) => module?.default));
/** How a block treats math: not at all, typeset, or kept as its source. */
type MathMode = "none" | "typeset" | "source";

/** A block shown without parsing: prose as it is, fenced code in its well. */
function PlainBlock({ text }: { text: string }) {
  return (
    <>
      {plainSegments(text).map((segment, index) =>
        segment.kind === "code" ? (
          // A segment only grows at the end while its block streams.
          // biome-ignore lint/suspicious/noArrayIndexKey: see above
          <CodeBlock key={index} code={segment.text} language={segment.language} />
        ) : (
          // biome-ignore lint/suspicious/noArrayIndexKey: see above
          <p key={index} style={{ whiteSpace: "pre-wrap", overflowWrap: "anywhere" }}>
            {segment.text}
          </p>
        ),
      )}
    </>
  );
}

/** One block of a message; a finished block is parsed once and kept. */
const MarkdownBlock = memo(function MarkdownBlock({
  text,
  components,
  rehypePlugins,
  thread,
  math,
}: {
  text: string;
  components: Components;
  rehypePlugins: Options["rehypePlugins"];
  /** A thread message: local paths stay paths instead of being emptied. */
  thread: boolean;
  /** Typeset math in this block, or keep its source when math is off. */
  math: MathMode;
}) {
  const remarkPlugins = thread ? THREAD_REMARK_PLUGINS : REMARK_PLUGINS;
  const open = useContext(StreamingBlock);
  // An open block too big or too bracket-heavy to parse on every flush (or
  // any block past the hard cap) reads as its text, its fences as code wells
  // (ADR-114); the open block is parsed once it finishes.
  if (plainBlock(text, open)) return <PlainBlock text={text} />;
  const options: Options = {
    remarkPlugins,
    rehypePlugins,
    components,
    ...(thread ? { urlTransform: keepLocalUrls } : {}),
    children: text,
  };
  if (math === "none" || !mayContainMath(text)) {
    // `ReactMarkdown` is a plain function of its options, without hooks: its
    // own result is what is kept, so a kept block draws exactly what a fresh
    // one does. The open block's text is never seen again.
    const parse = () => ReactMarkdown(options);
    const shared = components === THREAD_COMPONENTS || components === PLAIN_COMPONENTS;
    if (open || !shared || rehypePlugins) return parse();
    return keptBlock(thread ? "thread" : "plain", text, parse);
  }
  const plain = <ReactMarkdown {...options} />;
  // Until the chunk arrives the block reads as it did before math existed,
  // and it stays that way if the chunk cannot be fetched; the next block to
  // mount asks for it again.
  return (
    <ChunkBoundary reset={mathBlock.reset} fallback={() => plain}>
      <Suspense fallback={plain}>
        <mathBlock.Component
          text={text}
          typeset={math === "typeset"}
          remarkPlugins={remarkPlugins}
          rehypePlugins={rehypePlugins}
          components={components}
          {...(thread ? { urlTransform: keepLocalUrls } : {})}
        />
      </Suspense>
    </ChunkBoundary>
  );
});

/** Markdown for one message. Highlighting loads only when code appears. */
export function Markdown({
  text,
  className,
  interceptHtmlLinks = false,
  streaming = false,
  math = false,
  rehypePlugins,
  components: customComponents,
  whole = false,
}: {
  text: string;
  className?: string;
  /** Thread messages open relative `.html` links in the Preview tab. */
  interceptHtmlLinks?: boolean;
  /** The text is still arriving: its last block's code is left plain. */
  streaming?: boolean;
  /**
   * Typeset `$…$`, `$$…$$`, `\(…\)` and `\[…\]` (agent replies and Markdown
   * previews), unless math is off on this device (ADR-149).
   */
  math?: boolean;
  /** Extra rehype plugins (used by `ForgeMarkdown` for sanitized forge HTML). */
  rehypePlugins?: Options["rehypePlugins"];
  /** Override the rendered components (used by `ForgeMarkdown`). */
  components?: Components;
  /** Keep the whole text as one block instead of splitting at blank lines. */
  whole?: boolean;
}) {
  const rendering = useMathRendering();
  const mathOn = rendering && math;
  const mathMode: MathMode = !math ? "none" : rendering ? "typeset" : "source";
  const components =
    customComponents ?? (interceptHtmlLinks ? THREAD_COMPONENTS : PLAIN_COMPONENTS);
  // Cut into blocks that render alone, so a growing reply parses only its
  // open tail (ADR-114). Forge HTML may run across blank lines: kept whole.
  const blocks = useMemo(() => (whole ? null : splitMarkdownBlocks(text)), [text, whole]);
  const parts = blocks ?? [text];
  const body = (
    <div
      className={cn("stream-prose", className)}
      // A reply reads in its own script's direction; its code stays left to right.
      dir={interceptHtmlLinks ? "auto" : undefined}
      onCopy={mathOn ? copyMath : undefined}
    >
      {parts.map((part, index) => (
        <StreamingBlock.Provider
          // Blocks only grow at the end, so a position names the same block.
          // biome-ignore lint/suspicious/noArrayIndexKey: see above
          key={index}
          value={streaming && index === parts.length - 1}
        >
          <BlockBoundary text={part}>
            <MarkdownBlock
              text={part}
              components={components}
              rehypePlugins={rehypePlugins}
              thread={interceptHtmlLinks}
              math={mathMode}
            />
          </BlockBoundary>
        </StreamingBlock.Provider>
      ))}
    </div>
  );
  // A message's images open in one viewer that steps between them.
  return interceptHtmlLinks ? <MessageGallery>{body}</MessageGallery> : body;
}
