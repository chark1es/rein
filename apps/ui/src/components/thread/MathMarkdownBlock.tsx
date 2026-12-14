/**
 * One block of a reply that holds math (ADR-149), typeset with KaTeX.
 *
 * This module and KaTeX (with its stylesheet and fonts) are their own chunk:
 * `Markdown.tsx` loads it only for a block that `mayContainMath` let through,
 * and shows the block as plain Markdown until it arrives.
 */
import "katex/dist/katex.min.css";
import "@/styles/math.css";
import katex from "katex";
import { useMemo } from "react";
import ReactMarkdown, { type Components, type Options } from "react-markdown";

import { extractMath, type Formula, rehypeFormulas } from "@/lib/math/markdownMath";
import { cn } from "@/lib/utils";

/** Typeset formulas, so a block that re-renders while streaming reuses them. */
const typeset = new Map<string, string>();
const TYPESET_MAX = 500;

function renderTex(tex: string, display: boolean): string {
  const key = `${display ? "D" : "I"}${tex}`;
  const cached = typeset.get(key);
  if (cached !== undefined) return cached;
  const html = katex.renderToString(tex, {
    displayMode: display,
    // A formula KaTeX cannot read shows its source, marked, instead of
    // breaking the reply.
    throwOnError: false,
    errorColor: "var(--danger)",
    output: "htmlAndMathml",
    strict: "ignore",
    // No \href, \url, \includegraphics or \htmlClass: a reply cannot add
    // links or markup through a formula.
    trust: false,
    maxSize: 50,
    maxExpand: 500,
  });
  if (typeset.size >= TYPESET_MAX) {
    const oldest = typeset.keys().next().value;
    if (oldest !== undefined) typeset.delete(oldest);
  }
  typeset.set(key, html);
  return html;
}

/** Test seam: how many typeset formulas are cached. */
export function typesetCount(): number {
  return typeset.size;
}

export function FormulaView({ formula }: { formula: Formula }) {
  const html = useMemo(() => renderTex(formula.tex, formula.display), [formula]);
  return (
    <span
      className={cn("rein-math", formula.display && "rein-math-display")}
      data-tex-source={formula.source}
      // KaTeX escapes the TeX it typesets, and `trust: false` keeps commands
      // that would add links or attributes out.
      // biome-ignore lint/security/noDangerouslySetInnerHtml: KaTeX output from escaped TeX
      dangerouslySetInnerHTML={{ __html: html }}
    />
  );
}

type HastProperties = { properties?: Record<string, unknown> };

export default function MathMarkdownBlock({
  text,
  remarkPlugins,
  rehypePlugins,
  components,
  urlTransform,
}: {
  text: string;
  remarkPlugins: Options["remarkPlugins"];
  rehypePlugins: Options["rehypePlugins"];
  components: Components;
  urlTransform?: Options["urlTransform"];
}) {
  const { text: replaced, formulas } = useMemo(() => extractMath(text), [text]);
  const plugins = useMemo(
    () => [...(rehypePlugins ?? []), rehypeFormulas(formulas)],
    [rehypePlugins, formulas],
  );
  const withMath = useMemo<Components>(
    () => ({
      ...components,
      span: ({ node, className, children, ...rest }) => {
        const index = (node as HastProperties | undefined)?.properties?.dataMath;
        const formula = typeof index === "string" ? formulas[Number(index)] : undefined;
        if (formula && className?.includes("rein-math")) return <FormulaView formula={formula} />;
        return (
          <span className={className} {...rest}>
            {children}
          </span>
        );
      },
      code: (props) => {
        const { className, children } = props;
        // A ```math fence is display math.
        if (/\blanguage-math\b/.test(className ?? "")) {
          const tex = String(children ?? "").replace(/\n$/, "");
          return (
            <FormulaView formula={{ tex, source: `$$\n${tex}\n$$`, display: true }} />
          );
        }
        const base = components.code;
        if (typeof base === "function") return base(props);
        return <code className={className}>{children}</code>;
      },
    }),
    [components, formulas],
  );
  return (
    <ReactMarkdown
      remarkPlugins={remarkPlugins}
      rehypePlugins={plugins}
      components={withMath}
      {...(urlTransform ? { urlTransform } : {})}
    >
      {replaced}
    </ReactMarkdown>
  );
}
