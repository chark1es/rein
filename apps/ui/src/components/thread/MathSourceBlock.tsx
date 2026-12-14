/**
 * One block of a reply with math turned off on this device (ADR-149).
 *
 * Markdown would read `\(x\)` as `(x)` and `\[x\]` as `[x]`, losing the
 * formula's delimiters. This block takes the formulas out first, as the
 * typesetting block does, and puts each one back as the text the author
 * wrote. It loads only the formula scanner, never KaTeX.
 */
import { useMemo } from "react";
import ReactMarkdown, { type Components, type Options } from "react-markdown";

import { extractMath, rehypeFormulaSources } from "@/lib/math/markdownMath";

export default function MathSourceBlock({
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
    () => [...(rehypePlugins ?? []), rehypeFormulaSources(formulas)],
    [rehypePlugins, formulas],
  );
  return (
    <ReactMarkdown
      remarkPlugins={remarkPlugins}
      rehypePlugins={plugins}
      components={components}
      {...(urlTransform ? { urlTransform } : {})}
    >
      {replaced}
    </ReactMarkdown>
  );
}
