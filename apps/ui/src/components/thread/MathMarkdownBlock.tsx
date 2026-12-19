/**
 * One block of a reply that holds math (ADR-149).
 *
 * This module (the formula scanner, no KaTeX) is its own chunk: `Markdown.tsx`
 * loads it only for a block that `mayContainMath` let through, and shows the
 * block as plain Markdown until it arrives. With math on each formula is
 * typeset by `katexRender.ts`, a further chunk with KaTeX; until that arrives,
 * and always with math off, a formula shows the source its author wrote
 * (Markdown alone would turn `\(x\)` into `(x)`).
 */
import "@/styles/math.css";
import { useEffect, useMemo, useState } from "react";
import ReactMarkdown, { type Components, type Options } from "react-markdown";

import { copyKeepingTex } from "@/lib/math/copy";
import { setMathCopyHandler } from "@/lib/math/detect";
import {
  extractMath,
  type Formula,
  rehypeFormulaSources,
  rehypeFormulas,
} from "@/lib/math/markdownMath";

type Katex = typeof import("@/lib/math/katexRender");
let katexModule: Katex | null = null;
let katexLoad: Promise<Katex> | null = null;
/** Fetches KaTeX's chunk; replaced in tests. */
export const katexLoader = { load: (): Promise<Katex> => import("@/lib/math/katexRender") };

/** KaTeX, loaded the first time a formula is typeset. */
function useKatex(): Katex | null {
  const [module, setModule] = useState(katexModule);
  useEffect(() => {
    if (module) return;
    let live = true;
    if (!katexLoad) {
      katexLoad = katexLoader.load().then((loaded) => {
        katexModule = loaded;
        return loaded;
      });
    }
    const load = katexLoad;
    load.then(
      (loaded) => {
        if (live) setModule(loaded);
      },
      () => {
        // A failed fetch is not kept: formulas show their source, and the
        // next one to mount asks for KaTeX again.
        if (katexLoad === load) katexLoad = null;
      },
    );
    return () => {
      live = false;
    };
  }, [module]);
  return module;
}

// Copying across formulas gives back their TeX from now on.
setMathCopyHandler(copyKeepingTex);

/** A formula: typeset once KaTeX is here, its source until then. */
export function FormulaView({ formula }: { formula: Formula }) {
  const katex = useKatex();
  const html = useMemo(
    () => (katex ? katex.renderTex(formula.tex, formula.display) : null),
    [katex, formula],
  );
  const className = formula.display ? "rein-math rein-math-display" : "rein-math";
  if (html === null) {
    return (
      <span className={className} data-tex-source={formula.source}>
        {formula.source}
      </span>
    );
  }
  return (
    <span
      className={className}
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
  typeset,
  remarkPlugins,
  rehypePlugins,
  components,
  urlTransform,
}: {
  text: string;
  /** Typeset with KaTeX; `false` keeps every formula as its source text. */
  typeset: boolean;
  remarkPlugins: Options["remarkPlugins"];
  rehypePlugins: Options["rehypePlugins"];
  components: Components;
  urlTransform?: Options["urlTransform"];
}) {
  // With math off a ```math fence stays the code block Markdown makes.
  const { text: replaced, formulas } = useMemo(
    () => extractMath(text, { fences: typeset }),
    [text, typeset],
  );
  const plugins = useMemo(
    () => [
      ...(rehypePlugins ?? []),
      typeset ? rehypeFormulas(formulas) : rehypeFormulaSources(formulas),
    ],
    [rehypePlugins, formulas, typeset],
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
          return <FormulaView formula={{ tex, source: `$$\n${tex}\n$$`, display: true }} />;
        }
        const Base = components.code;
        if (Base && typeof Base !== "string") return <Base {...props} />;
        return <code className={className}>{children}</code>;
      },
    }),
    [components, formulas],
  );
  return (
    <ReactMarkdown
      remarkPlugins={remarkPlugins}
      rehypePlugins={plugins}
      components={typeset ? withMath : components}
      {...(urlTransform ? { urlTransform } : {})}
    >
      {replaced}
    </ReactMarkdown>
  );
}
