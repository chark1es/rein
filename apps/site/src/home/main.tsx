import "../styles.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { Footer, Header } from "../shared/Chrome";
import { useRelease } from "../shared/release";
import { useTheme } from "../shared/theme";
import { Features } from "./Features";
import { Hero } from "./Hero";
import { Lifecycle } from "./Lifecycle";
import { Downloads, Harnesses, Phone, Routes, SelfHost } from "./Sections";

function Home() {
  const { pref, theme, cycle } = useTheme();
  const release = useRelease();
  return (
    <>
      <a className="s-skip" href="#main">
        Skip to content
      </a>
      <Header pref={pref} onCycleTheme={cycle} home />
      <main id="main">
        <Hero theme={theme} release={release} />
        <Lifecycle />
        <Features theme={theme} />
        <Phone theme={theme} release={release} />
        <Routes />
        <Harnesses />
        <SelfHost />
        <Downloads release={release} />
      </main>
      <Footer />
    </>
  );
}

const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>
      <Home />
    </StrictMode>,
  );
}
