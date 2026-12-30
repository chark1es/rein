// First: a build under a sub-path (`/app/`, `/demo/`) gets storage of its
// own, so the website's demo and the web app never share it (ADR-098).
import "./lib/platform/storageBoot";
// Then finish entering or leaving demo mode, which swaps this origin's
// storage, and carry 1.x `h4rn.*` settings over before any module reads one.
import "./features/demo/boot";
import "./lib/legacyStorage";
import "@fontsource-variable/geist";
import "@fontsource-variable/geist-mono";
import "./styles/globals.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
// UI translations: reads the saved language (or the system's) and loads its
// catalogue before the first render, so a non-English reader never sees an
// English flash. English is bundled; never rejects.
import { prepareI18n } from "./lib/i18n";
// Back closes what is open before it leaves a screen (ADR-260).
import { bootBackButton } from "./lib/platform/goBack";
// The on-screen keyboard never covers what is being typed in.
import { bootKeyboardInset } from "./lib/platform/keyboardInset";
// Mobile-only deep-link/safe-area adapter; inert everywhere else. It also
// primes the platform secret store before the first synchronous config read,
// so no credential has to live in localStorage.
import { preparePlatform } from "./lib/platform/mobile";
// A screen loaded on first use whose code a deploy since renamed reloads the
// page once, instead of failing (ADR-114).
// The desktop main view opens its own new-window links (the shell keeps the
// opener plugin's handler out of browser tabs, ADR-148).
import { bootExternalLinks } from "./lib/platform/openExternal";
// How much room a scrollbar takes, before the first layout reserves it.
import { bootScrollbarRoom } from "./lib/platform/scrollbarRoom";
import { recoverFromStaleChunks } from "./lib/platform/staleChunks";
// The Windows desktop app draws its own title bar (ADR-131): marked on
// <html> before the first render, so the layout never shifts under it.
import { bootWindowChrome } from "./lib/platform/windowChrome";
// The threads this device saved are in the first frame (ADR-297).
import { primeSavedThreads } from "./lib/store/appStore";

const container = document.getElementById("root");

if (!container) {
  // i18n-ignore-next-line: index.html ships the root, and no catalogue is loaded yet
  throw new Error("Root element #root is missing from index.html");
}

recoverFromStaleChunks();
bootWindowChrome();
bootExternalLinks();
bootBackButton();
bootKeyboardInset();
bootScrollbarRoom();
// Forwards to dev servers belong to the page that started them: a reload or
// an interface update stops the ones the last page left (ADR-158). Loaded
// after first paint; the shell's first listen waits for it anyway.
void import("./lib/platform/portForward")
  .then((module) => module.resetShellForwards())
  .catch(() => undefined);
const languageReady = prepareI18n();
// The secrets and the link that opened the app decide which computer's.
const threadsReady = preparePlatform().then(primeSavedThreads);
void Promise.allSettled([threadsReady, languageReady]).finally(() => {
  createRoot(container).render(
    <StrictMode>
      <App />
    </StrictMode>,
  );
});
