import { useMemo } from "react";
import type { Components, Options } from "react-markdown";
import rehypeRaw from "rehype-raw";
import rehypeSanitize, { defaultSchema } from "rehype-sanitize";

import { cn } from "@/lib/utils";
import { Markdown, markdownComponents } from "./Markdown";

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

/**
 * PR and issue Markdown from a forge: renders the HTML a forge allows
 * (`<details>`, `<sub>`, `<br>`…), sanitized with GitHub's schema.
 *
 * Kept in its own module so `rehype-raw` (`parse5`) and `rehype-sanitize` stay
 * out of the startup bundle and load only with Pull requests and Issues.
 */
export function ForgeMarkdown({ text, className }: { text: string; className?: string }) {
  const components = useMemo(() => forgeComponents(markdownComponents(false)), []);
  return (
    <Markdown
      text={text}
      className={cn("md-forge", className)}
      rehypePlugins={FORGE_REHYPE}
      components={components}
      whole
    />
  );
}
