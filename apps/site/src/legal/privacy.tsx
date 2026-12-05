import Markdown from "react-markdown";
import remarkGfm from "remark-gfm";

// PRIVACY.md is the policy the app stores link to; the page renders it as is,
// so the website can never say something different.
import policy from "../../../../PRIVACY.md?raw";
import { mountLegal, slug } from "./Legal";

const lines = policy.split("\n");
const title = (lines.find((line) => line.startsWith("# ")) ?? "# Privacy policy")
  .slice(2)
  .replace(/^rein /, "")
  .replace(/^./, (first) => first.toUpperCase());
const date = lines.find((line) => line.startsWith("Effective:")) ?? "";
const body = lines
  .filter((line) => !line.startsWith("# ") && !line.startsWith("Effective:"))
  .join("\n");
const toc = [...body.matchAll(/^## (.+)$/gm)].map((match) => {
  const text = match[1] ?? "";
  return { id: slug(text), title: text };
});

function text(children: React.ReactNode): string {
  if (typeof children === "string" || typeof children === "number") return String(children);
  if (Array.isArray(children)) return children.map(text).join("");
  return "";
}

mountLegal({
  title,
  date,
  toc,
  children: (
    <Markdown
      remarkPlugins={[remarkGfm]}
      components={{
        h2: ({ children }) => <h2 id={slug(text(children))}>{children}</h2>,
        h3: ({ children }) => <h3 id={slug(text(children))}>{children}</h3>,
      }}
    >
      {body}
    </Markdown>
  ),
});
