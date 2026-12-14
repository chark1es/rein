import { CheckIcon, CopyIcon } from "lucide-react";
import {
  type ClipboardEvent,
  createContext,
  lazy,
  memo,
  Suspense,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import { useTranslation } from "react-i18next";
import ReactMarkdown, { type Components, type Options } from "react-markdown";
import rehypeRaw from "rehype-raw";
import rehypeSanitize, { defaultSchema } from "rehype-sanitize";
import remarkGfm from "remark-gfm";

import { previewLinkOpens, previewPathFromLink } from "@/features/preview/htmlPreview";
import { keepLocalUrls, parseLocalRef, remarkKeepWindowsPaths } from "@/lib/fileRefs";
import { cachedHighlight, rememberHighlight } from "@/lib/highlightCache";
import { splitMarkdownBlocks } from "@/lib/markdownBlocks";
import { mayContainMath, useMathRendering } from "@/lib/math/detect";
import { openPreview, resolvedTheme, useApp } from "@/lib/store/appStore";
import { codeThemeFor, useAppearance } from "@/lib/theme/appearance";
import { cn } from "@/lib/utils";
import { FileReference, MessageGallery, MessageImage } from "./MessageMedia";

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

function CodeBlock({ code, language }: { code: string; language: string | null }) {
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
  const { t } = useTranslation(["thread", "common"]);
  const [copied, setCopied] = useState(false);

  useEffect(() => {
    if (!language) {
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
        const output = await highlightCode(code, language, shikiTheme);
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

  const copy = () => {
    void navigator.clipboard?.writeText(code).then(() => {
      setCopied(true);
      setTimeout(() => setCopied(false), 1_400);
    });
  };

  return (
    <div className="group/code relative my-2 overflow-hidden rounded-lg border border-line bg-bg-sunk">
      <div className="flex h-7 items-center gap-2 border-b border-line px-2.5">
        <span className="text-caption text-fg-3">{language ?? "text"}</span>
        <button
          type="button"
          className="ml-auto flex items-center gap-1 text-caption text-fg-3 opacity-0 transition-opacity duration-micro hover:text-fg focus-visible:opacity-100 group-hover/code:opacity-100"
          onClick={copy}
          aria-label={t("code.copy")}
        >
          {copied ? <CheckIcon className="size-3" /> : <CopyIcon className="size-3" />}
          {copied ? t("common:copied") : t("common:copy")}
        </button>
      </div>
      {html ? (
        <div
          className="overflow-x-auto text-code [&>pre]:p-2.5"
          // Shiki escapes the source before wrapping it in spans.
          // biome-ignore lint/security/noDangerouslySetInnerHtml: highlighted markup is generated from text
          dangerouslySetInnerHTML={{ __html: html }}
        />
      ) : (
        <pre className="overflow-x-auto p-2.5 font-mono text-code text-fg">
          <code>{code}</code>
        </pre>
      )}
    </div>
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
function markdownComponents(interceptHtmlLinks: boolean): Components {
  return {
    a: ({ children, href }) => {
      const preview = interceptHtmlLinks && href ? previewPathFromLink(href) : null;
      const file = interceptHtmlLinks ? parseLocalRef(href) : null;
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
              : undefined
          }
        >
          {children}
        </a>
      );
    },
    ...(interceptHtmlLinks ? { img: ({ src, alt }) => <MessageImage src={src} alt={alt} /> } : {}),
    ...baseComponents,
  };
}

const baseComponents: Components = {
  code: ({ className, children }) => {
    const text = String(children ?? "").replace(/\n$/, "");
    const language = languageOf(className);
    if (!language && !text.includes("\n")) {
      return <code>{text}</code>;
    }
    return <CodeBlock code={text} language={language} />;
  },
  pre: ({ children }) => <>{children}</>,
};

type HastNode = {
  type: string;
  tagName?: string;
  properties?: Record<string, unknown>;
  children?: HastNode[];
};

/** A web image the app does not fetch: the shell's CSP blocks remote images,
 * and loading them would tell a third party who read the PR. */
function isRemoteImage(src: unknown): src is string {
  return typeof src === "string" && /^(https?:)?\/\//i.test(src);
}

/**
 * Remote images render as their alt text (see `forgeComponents.img`). One that
 * is not already inside a link is wrapped in a link to the image, so the
 * reader can still open it.
 */
function linkRemoteImages() {
  const walk = (node: HastNode, inLink: boolean) => {
    const children = node.children;
    if (!children) return;
    for (let index = 0; index < children.length; index += 1) {
      const child = children[index];
      if (!child) continue;
      const isLink = child.tagName === "a";
      if (child.tagName === "img" && !inLink && isRemoteImage(child.properties?.src)) {
        children[index] = {
          type: "element",
          tagName: "a",
          properties: { href: child.properties?.src },
          children: [child],
        };
        continue;
      }
      walk(child, inLink || isLink);
    }
  };
  return (tree: HastNode) => walk(tree, false);
}

/**
 * GitHub's own allow-list (`defaultSchema`), so a forge body renders the
 * `<details>`, headings, lists and links its author wrote and nothing that
 * could run script or restyle the app.
 */
const FORGE_REHYPE: NonNullable<Options["rehypePlugins"]> = [
  rehypeRaw,
  [rehypeSanitize, defaultSchema],
  linkRemoteImages,
];

function forgeComponents(base: Components): Components {
  return {
    ...base,
    img: ({ src, alt }) => {
      if (isRemoteImage(src)) {
        const name = alt?.trim() || src.split(/[?#]/)[0]?.split("/").pop() || src;
        return <span className="md-img-alt">{name}</span>;
      }
      return <img src={src} alt={alt ?? ""} />;
    },
  };
}

const REMARK_PLUGINS: NonNullable<Options["remarkPlugins"]> = [remarkGfm];
/** Thread messages keep the backslashes of Windows paths (ADR-128). */
const THREAD_REMARK_PLUGINS: NonNullable<Options["remarkPlugins"]> = [
  remarkGfm,
  remarkKeepWindowsPaths as never,
];

/**
 * KaTeX and the formula scanner (ADR-149). Their chunk loads the first time a
 * block could hold math, never at startup.
 */
const MathMarkdownBlock = lazy(() => import("./MathMarkdownBlock"));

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
  /** Typeset math in this block, when it has any. */
  math: boolean;
}) {
  const remarkPlugins = thread ? THREAD_REMARK_PLUGINS : REMARK_PLUGINS;
  const plain = (
    <ReactMarkdown
      remarkPlugins={remarkPlugins}
      rehypePlugins={rehypePlugins}
      components={components}
      {...(thread ? { urlTransform: keepLocalUrls } : {})}
    >
      {text}
    </ReactMarkdown>
  );
  if (!math || !mayContainMath(text)) return plain;
  // Until the chunk arrives the block reads as it did before math existed.
  return (
    <Suspense fallback={plain}>
      <MathMarkdownBlock
        text={text}
        remarkPlugins={remarkPlugins}
        rehypePlugins={rehypePlugins}
        components={components}
        {...(thread ? { urlTransform: keepLocalUrls } : {})}
      />
    </Suspense>
  );
});

/**
 * Copying across typeset math gives back what the author wrote: each formula
 * in the selection becomes its TeX source (`$x^2$`), and a selection inside
 * one formula copies that whole formula's source.
 */
export function copyKeepingTex(event: ClipboardEvent<HTMLElement>): void {
  const selection = window.getSelection();
  if (!selection || selection.rangeCount === 0 || selection.isCollapsed) return;
  const range = selection.getRangeAt(0);
  const start =
    range.commonAncestorContainer instanceof Element
      ? range.commonAncestorContainer
      : range.commonAncestorContainer.parentElement;
  const inside = start?.closest<HTMLElement>("[data-tex-source]");
  if (inside) {
    event.clipboardData.setData("text/plain", inside.dataset.texSource ?? "");
    event.preventDefault();
    return;
  }
  const fragment = range.cloneContents();
  const formulas = fragment.querySelectorAll<HTMLElement>("[data-tex-source]");
  if (formulas.length === 0) return;
  for (const formula of formulas) {
    formula.replaceWith(document.createTextNode(formula.dataset.texSource ?? ""));
  }
  const holder = document.createElement("div");
  holder.append(fragment);
  // biome-ignore lint/performance/useDomNodeTextContent: innerText keeps the breaks between paragraphs
  event.clipboardData.setData("text/plain", holder.innerText || holder.textContent || "");
  event.preventDefault();
}

/** Markdown for one message. Highlighting loads only when code appears. */
export function Markdown({
  text,
  className,
  interceptHtmlLinks = false,
  forgeHtml = false,
  streaming = false,
  math = false,
}: {
  text: string;
  className?: string;
  /** Thread messages open relative `.html` links in the Preview tab. */
  interceptHtmlLinks?: boolean;
  /**
   * PR and issue bodies from a forge: render the HTML a forge allows in
   * Markdown (`<details>`, `<sub>`, `<br>`…), sanitized with GitHub's schema.
   * Agent output keeps raw HTML as text.
   */
  forgeHtml?: boolean;
  /** The text is still arriving: its last block's code is left plain. */
  streaming?: boolean;
  /**
   * Typeset `$…$`, `$$…$$`, `\(…\)` and `\[…\]` (agent replies and Markdown
   * previews), unless math is off on this device (ADR-149).
   */
  math?: boolean;
}) {
  const mathOn = useMathRendering() && math;
  const components = useMemo(() => {
    const base = markdownComponents(interceptHtmlLinks);
    return forgeHtml ? forgeComponents(base) : base;
  }, [interceptHtmlLinks, forgeHtml]);
  const rehypePlugins = forgeHtml ? FORGE_REHYPE : undefined;
  // Cut into blocks that render alone, so a growing reply parses only its
  // open tail (ADR-114). Forge HTML may run across blank lines: kept whole.
  const blocks = useMemo(() => (forgeHtml ? null : splitMarkdownBlocks(text)), [text, forgeHtml]);
  const parts = blocks ?? [text];
  const body = (
    <div
      className={cn("stream-prose", forgeHtml && "md-forge", className)}
      onCopy={mathOn ? copyKeepingTex : undefined}
    >
      {parts.map((part, index) => (
        <StreamingBlock.Provider
          // Blocks only grow at the end, so a position names the same block.
          // biome-ignore lint/suspicious/noArrayIndexKey: see above
          key={index}
          value={streaming && index === parts.length - 1}
        >
          <MarkdownBlock
            text={part}
            components={components}
            rehypePlugins={rehypePlugins}
            thread={interceptHtmlLinks}
            math={mathOn}
          />
        </StreamingBlock.Provider>
      ))}
    </div>
  );
  // A message's images open in one viewer that steps between them.
  return interceptHtmlLinks ? <MessageGallery>{body}</MessageGallery> : body;
}
