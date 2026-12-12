import "../styles.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { Footer, Header } from "../shared/Chrome";
import { useTheme } from "../shared/theme";

/** The address PRIVACY.md gives for questions and requests. */
export const CONTACT = "cnguyen@spwnd.dev";

export type TocEntry = { id: string; title: string };
export type Section = TocEntry & { body: React.ReactNode };

type LegalPageProps = {
  title: string;
  date: string;
  toc: TocEntry[];
  summary?: React.ReactNode;
  children: React.ReactNode;
};

function LegalPage({ title, date, toc, summary, children }: LegalPageProps) {
  const { pref, cycle } = useTheme();
  const links = toc.map((entry) => (
    <a key={entry.id} href={`#${entry.id}`}>
      {entry.title}
    </a>
  ));
  return (
    <>
      <a className="s-skip" href="#main">
        Skip to content
      </a>
      <Header pref={pref} onCycleTheme={cycle} />
      <main id="main" className="s-wrap s-legal">
        <nav className="s-legal-toc" aria-label="On this page">
          <p>On this page</p>
          {links}
        </nav>
        <article>
          <h1>{title}</h1>
          <p className="s-legal-date">{date}</p>
          <details className="s-legal-jump">
            <summary>On this page</summary>
            <nav aria-label="On this page">{links}</nav>
          </details>
          {summary && <div className="s-legal-summary">{summary}</div>}
          {children}
        </article>
      </main>
      <Footer />
    </>
  );
}

export function mountLegal(props: LegalPageProps) {
  const root = document.getElementById("root");
  if (!root) return;
  createRoot(root).render(
    <StrictMode>
      <LegalPage {...props} />
    </StrictMode>,
  );
}

/** Renders JSX sections under their headings, for pages written here. */
export function SectionList({ sections }: { sections: Section[] }) {
  return (
    <>
      {sections.map((section) => (
        <section key={section.id} aria-labelledby={section.id}>
          <h2 id={section.id}>{section.title}</h2>
          {section.body}
        </section>
      ))}
    </>
  );
}

/** GitHub's heading anchors, so `/privacy/#contact` matches the repo's links. */
export function slug(text: string): string {
  return text
    .toLowerCase()
    .replace(/[^\p{L}\p{N}\s-]/gu, "")
    .trim()
    .replace(/\s+/g, "-");
}
