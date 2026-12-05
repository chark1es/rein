import "../styles.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { Footer, Header } from "../shared/Chrome";
import { useTheme } from "../shared/theme";

export const UPDATED = "4 December 2026";
export const ISSUES = "https://github.com/chark1es/rein/issues";

export type Section = { id: string; title: string; body: React.ReactNode };

function LegalPage({
  title,
  summary,
  sections,
}: {
  title: string;
  summary: React.ReactNode;
  sections: Section[];
}) {
  const { pref, cycle } = useTheme();
  return (
    <>
      <a className="s-skip" href="#main">
        Skip to content
      </a>
      <Header pref={pref} onCycleTheme={cycle} />
      <main id="main" className="s-wrap s-legal">
        <nav className="s-legal-toc" aria-label="On this page">
          <p>On this page</p>
          {sections.map((section) => (
            <a key={section.id} href={`#${section.id}`}>
              {section.title}
            </a>
          ))}
        </nav>
        <article>
          <h1>{title}</h1>
          <p className="s-legal-date">Last updated {UPDATED}</p>
          <div className="s-legal-summary">{summary}</div>
          {sections.map((section) => (
            <section key={section.id} aria-labelledby={section.id}>
              <h2 id={section.id}>{section.title}</h2>
              {section.body}
            </section>
          ))}
        </article>
      </main>
      <Footer />
    </>
  );
}

export function mountLegal(props: Parameters<typeof LegalPage>[0]) {
  const root = document.getElementById("root");
  if (!root) return;
  createRoot(root).render(
    <StrictMode>
      <LegalPage {...props} />
    </StrictMode>,
  );
}
