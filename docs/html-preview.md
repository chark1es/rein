# HTML preview

Agents write HTML reports, charts and mockups. The right panel's **Preview** tab renders one
without leaving rein. This page describes what it shows and how it keeps the page sandboxed.

- Open it from the action on an `.html`/`.htm` row in **Files**, or from a relative `.html` link in
  an agent message. The tab names the file, has a reload button, and reloads itself when the file
  or one of its assets changes on disk, or when the daemon reports it lost changes in a burst
  (`rescan`, ADR-209). On Linux a file inside a folder the repository ignores (a build's `dist/`)
  is not watched, so use the reload button there.
- The file is read through the daemon's fs read request and drawn in an
  `<iframe sandbox="allow-scripts">` (never `allow-same-origin`) with a CSP of
  `default-src 'none'; img-src data: https:; media-src data: https:; object-src data:; style-src
  'unsafe-inline' https:; script-src 'unsafe-inline' https:; font-src data: https:; connect-src
  https:`. The prepared document always starts with a trusted `<!doctype html>` and that policy
  meta; the workspace document follows, with its own leading doctype dropped and any leading
  comments now after the policy. Nothing scans the untrusted file for a doctype or a comment
  terminator, so a malformed prefix (`<!-->`, `<!--->`, `<!-- x --!>`) cannot put workspace bytes
  ahead of the policy. Page scripts run; the page cannot read rein, its cookies, its storage or its
  origin.
- The desktop and mobile shells serve the prepared document from their own `rein-preview` origin
  with that policy as a response header, led by a CSP `sandbox allow-scripts` (an MCP App's,
  `sandbox allow-scripts allow-forms`) matching the frame's attribute. The document has an opaque
  origin however it is opened. The desktop's main window refuses to navigate to it, or anywhere
  but the app, as its top-level page; on macOS and Linux, where the navigation hook cannot tell a
  frame from the page, a foreign top-level page is replaced after it commits (best-effort, see
  ADR-231). A `srcdoc` frame would inherit the window's
  `script-src 'self'`, so page scripts would never run in a packaged build. The browser build has
  no such origin (and no CSP that blocks inline scripts), so it keeps `srcdoc`. The shell returns
  only the URL; the bridge token is the one already written into the document, so a frame has one
  token rather than two.
- Relative CSS, JS, images, fonts and media from the same folder or elsewhere inside the workspace
  are inlined as `<style>`, `<script>` or `data:` URLs. That covers `srcset` candidates, `<img>`,
  `<source>`, `<video>/<audio>/<track>`, `<object data>`, `<embed src>`, SVG `href`/`xlink:href` and
  `url()` in styles. A workspace stylesheet reached through CSS `@import` is inlined as CSS text,
  keeping its media condition. The HTML file is read at most 400 KiB, which leaves room for the
  response envelope inside the secure transport's 512 KiB frame. Escaping counts against that
  frame, so a smaller file whose quotes, newlines or control characters need more than 512 KiB
  once serialized is refused as too large instead of being sent. That bound applies to the secure
  (Noise) transport, which closes a session on an oversized frame; the plain loopback WebSocket has
  no frame bound of its own, so a large thread listing or the editor's full 2 MiB read is delivered
  whole there. Each binary asset may be up to 360 KiB; all embedded copies together may be up to
  10 MB. The budget covers the whole serialized document: the trusted prefix (doctype and CSP
  meta) and the bridge script are reserved up front, and every insertion is charged along with the
  markup it generates — the `<style>`/`<script>` wrapper, a `url("…")` pair, the bytes a rewritten
  tag adds (`target` and `rel` on an anchor, the quotes around a `data:` URL, escaped attribute
  text) and the backslash that escaping a `</script` or `</style` adds to inlined text. The budget
  is charged for every copy at the moment it is inserted, including a file reached again through
  an imported stylesheet, and the page is never built past the cap: a near-cap page renders with
  its last asset left out and reported as skipped instead of failing as too large. Assets are
  fetched until the budget is spent. A `srcset` keeps its `data:` and `https:` candidates as
  written and inlines (or removes and reports) each workspace candidate; a trailing comma ends a
  descriptorless candidate, so the workspace candidate after it is still rewritten. Anything
  missing, outside the workspace root, or over a size limit is removed from the page (it is never
  left as a relative URL that would hit the preview origin) and the tab says how many files were
  skipped. Absolute `https:` assets load from their CDN.
- A link clicked in the page never opens by itself. The tab shows an inline bar — "Open
  example.com in your browser?" with **Open** and **Cancel** — and only that click hands an
  `http:`/`https:` URL to the system browser. The page controls everything inside the frame,
  including its bridge token, so the app never trusts a message alone.
- A relative `.html` link in a thread message opens the preview. Modifier-clicks are left alone,
  and PR bodies and comments keep their normal links. An absolute path to a page in the workspace
  is a file reference and opens the preview too; see [thread-media.md](thread-media.md).
- **Expand** opens the preview full-width in the main area; **Back to thread** returns it to the
  panel. On a phone it opens in the existing panel sheet, which gains a Preview segment while a
  file is open.
- A missing file, a file that is not UTF-8, or one the daemon cannot fit in one transport frame
  (over 400 KiB of text, or under it but too large once escaped) gets a plain inline message with
  Reload. The selected file stays watched on every outcome, so recreating it (or fixing its
  encoding) reloads the preview without closing the tab; after a reconnect, a sign-in or a machine
  switch every held workspace watch is re-sent on the new connection, including one retained while
  that connection was still starting.
- **Android WebViews without document-start scripts.** Wry 0.57 injects the shell's
  initialization scripts into HTML served from a custom protocol when the WebView lacks
  `DOCUMENT_START_SCRIPT`, and prepends their hashes to `script-src`; a CSP with hashes ignores
  `'unsafe-inline'`, so the page's scripts and the link bridge never run. The shells report their
  platform and whether the WebView supports document-start scripts before the frame is created;
  on the phone that capability command runs off the main thread, so the platform's version lookup
  cannot freeze the window while the panel waits. The Android shell compares the reported WebView
  version with the feature's WebView 84 baseline (androidx.webkit maps
  `WebViewFeature.DOCUMENT_START_SCRIPT` to that version, and Wry checks the feature in
  `src/android/kotlin/RustWebView.kt`). A version that cannot be read, or a capability command
  that fails, is reported as unknown and treated as unsupported — never as supported. Only on Android without that support does the panel turn the
  preview off with a notice asking for an updated Android System WebView; that notice has its own
  **Reload**, which re-asks the shell once the person has updated the WebView. Unknown
  capabilities show the generic note instead. On every other device a missing bridge message is
  something else — an unclosed comment can swallow the bridge, or a policy can block inline
  scripts — so the panel shows a plain "Preview scripts didn’t start" note with Reload. Reload
  re-asks the capability question along with re-reading the file, so a notice clears when the
  WebView answers differently. That deadline scales with the prepared document (one second plus
  ten milliseconds per two KiB, capped at twenty seconds), so a large page that is slow to parse is
  not mistaken for blocked scripts. This was verified by reading Wry 0.57.2's Android
  `inject_scripts_into_html` path, by the shells' unit tests that the capability report and the
  served `script-src 'unsafe-inline' https:` header carry no hashes, by version-parsing tests
  (below 84 is unsupported, unreadable is unknown), and by the panel tests for Android with and
  without document-start support, for desktop, for unknown, and for Reload clearing the notice. It
  cannot be verified on an old WebView in CI.
- MCP Apps use the same frame paths (the shells' `rein-preview` origin, the hosted loader,
  `srcdoc` in the browser build) with a stricter policy of their own: only the origins the app
  declared, and no network when it declared none. They render inline in the thread, not in this
  tab; see [mcp.md](mcp.md#mcp-apps) and ADR-149.
- A thread's own dev servers are listed in the same tab under **Servers** and open there, on any
  device, through the preview tunnel; see [dev-servers.md](dev-servers.md). An HTML file is still
  read from the workspace and never served by them.
- The tab has no headless browser. An agent checks its own page in one with `html_preview`; see
  below.

## Pages an agent shows in the thread

An agent has two tools for a page of its own
([ADR-277](decisions.md#adr-277-agents-check-a-page-in-a-headless-browser-and-show-it-in-the-thread)):

- **`rein__html_preview`** draws the page in a headless browser on the thread's computer and gives
  the agent a picture, the content's width and height, and the console with line numbers. `width`
  (240 to 1600, 720 by default) and `appearance` (`light` or `dark`) choose the frame. You see
  nothing of it.
- **`rein__html_render`** puts the finished page in the conversation, under the call, interactive.
  It is named by its `title`. The frame follows the content's height up to 2000 px, and stands behind a placeholder until that is known; a longer page
  scrolls inside it.

Both take the page as `html`, or as a `path` to an `.html` file inside the thread's folder (a link
that leads out of it is refused), at most 512 KiB. They come with rein's tools: turning those off
for an agent in **Settings → Sharing & access** turns these off too. Neither changes the workspace, so an
agent that is only planning has them.

**What holds the page.** It runs in the frame [MCP Apps](mcp.md#mcp-apps) have, with less behind it:

- a sandbox with an opaque origin, so it cannot read rein, its storage or its cookies, and gets
  none of the desktop app's commands;
- a policy that allows only what the page carries itself (inline styles and scripts, `data:` and
  `blob:` media) and no network. A CDN script or a web image does not load;
- no tools and no device features. The computer refuses any it asks for, because the page belongs to
  no server;
- a link to a web address, and a message to the thread, each wait for your yes under the page.

One gap is the browser's own: no policy stops a script from sending its own frame to another
address. The desktop and phone apps let their frames load only rein's previews and local servers;
the web app has no such rule. rein stops the page as soon as it leaves.

**The headless browser** is one already on the computer: Chrome, Chromium, Edge, Brave, or the
Chromium that Playwright keeps. Set `REIN_HTML_BROWSER` to a path in the daemon's environment to
choose one. Without any, `html_preview` says so and `html_render` still works. Each check starts its
own browser with an empty profile that is deleted afterwards, keeps the browser's own sandbox, and
stops every request but the one for the page. Two run at once, and a check ends after 40 seconds. A
container or Linux system that does not allow that sandbox cannot run a check.

**Where pages are kept.** In `html-pages` in the daemon's data folder: the newest 1000, or 256 MiB.
An older one, or one in a thread moved to another computer, says that it is no longer there. A
secret from a secret card is taken out of a page before it is drawn or kept. Guests of a shared
thread do not see pages, as with apps.
