# Built-in browser

The right panel's **Browser** tab is a real browser beside the thread, in the rein desktop app on
macOS and Windows: tabs, an address bar, back, forward and reload, viewport presets, an element
picker, drawing on a screenshot, and (in Labs) tools that let the thread's agent open and use a tab
while you watch. The decision record is ADR-148 in [decisions.md](decisions.md).

## Where it works

| Where you are | What the Browser tab does |
|---|---|
| The desktop app on macOS or Windows | Everything on this page. |
| The desktop app on Linux | Says the browser needs macOS or Windows for now, and opens the Preview tab, where a thread's dev servers still open ([dev-servers.md](dev-servers.md)). |
| The hosted web app | Says the browser is in the desktop app. Its Preview tab lists the thread's servers. |
| The phone app | Has no Browser tab. The panel sheet's **Preview** segment lists the thread's servers, and **Open on this device** shows a page in the app. |

A `localhost` link in a thread's messages opens inside rein: in the Browser tab on the desktop, and
in the Preview server list everywhere else. A ⌘ or Ctrl click still goes to your own browser.

## Tabs and addresses

- Each thread has its own tabs, on its own computer. **+** opens a new one; up to 12 can be open in the app at once.
- The address bar takes a full address (`https://example.com/a`), a host (`example.com`,
  `localhost:5173`, `127.0.0.1:8000/api`) or a bare port (`5173`). Loopback and `.localhost`, `.local`
  and `.test` names get `http`, anything else `https`. It does not search: text that is not an
  address is refused with a reason.
- **`localhost` means the thread's computer, wherever you are.** On that computer the page loads
  directly. From another computer it goes through the preview tunnel, and only for a port the
  thread's server list names. A port the thread did not start says so, and so does a computer
  whose Preview tunnel is off.
- On Windows, and on macOS 14 and later, a tab of a thread on another computer sends *every*
  `localhost` connection its page makes to the thread's computer (ADR-216): the page loads at its
  own address (`http://localhost:5173/`), and an API on another port, a WebSocket, an OAuth
  callback and a CORS allowlist all mean that computer, even when the same port is busy here.
  `https://localhost` works too. A port the thread does not list is refused, never sent to this
  computer's own server. `0.0.0.0` and `[::]` open as `localhost`, and on a Mac so does any
  loopback name but `localhost` and `127.0.0.1` (`app.localhost`, `[::1]`), the only two rein can
  prove go to the thread's computer there. A page opened on a public address (a hosted frontend)
  reaches the thread's listed `localhost` servers too. Each computer's pages keep their own cookies
  and storage, apart from this computer's and other computers'.
- On an older Mac, and for a thread in a WSL distro, a page loads through a local forward of its
  one port instead (ADR-158, ADR-205); the address bar keeps showing `localhost:<port>`, and
  another computer's `https://localhost` does not open (the forward carries plain `http`).
- That holds for everything a page does, not only what you type: a redirect, a link, Back and
  Forward, and a popup. A page from another computer's thread that heads for `localhost` goes to
  the thread's server when that port is listed (so a sign-in callback to `localhost:5173` works) and
  is stopped otherwise; it never reaches your own computer's services. It never opens addresses on
  your own network (`192.168.…`, `10.…` and the like) either.
- A link that opens a new window opens a new tab instead.
- A file a page sends is saved to your Downloads folder, and the tab says so with **Show in folder**.
  It never replaces a file that is there (`report (1).csv`), and its name is made safe first. A page
  can't download from an address its tab may not open, from one it is still downloading, or more than 8
  files at once.
  When the page asks twice for the same file and one of the two fails, rein may not learn which. After five
  seconds the tab then says it can't tell whether the file was saved, and the page can try again.
- **Viewport** (the square, phone, tablet or monitor icon): Fill the panel, Phone (390 × 844), Tablet
  (820 × 1180) or Desktop (1440 × 900). A preset larger than the panel is shrunk with page zoom, so the
  page still lays out at the preset's width.

## Keys

While a page has the keyboard, these still work (⌘ on macOS, Ctrl on Windows):

| Keys | What they do |
|---|---|
| ⌘L | The address bar |
| ⌘R | Reload |
| ⌘T | A new tab |
| ⌘W | Close this tab |
| ⌘F | Find on page |
| ⌘G, ⇧⌘G | The next and the previous match, while the find bar is open |

So do the app's shortcuts for the command palette, a new thread, Settings, the pages of the sidebar,
the next and previous thread and pane, stopping the turn, the right panel and its tabs, and the
terminal, at the keys Settings → Shortcuts gives them. Every other key is the page's, copy and paste
among them, and so are the keys that approve, deny or send: a press meant for a page's form never
answers an agent. The desktop app takes the keys itself; a page cannot press them for you (ADR-259).

## Finding text on a page

Press ⌘F (Ctrl+F on Windows) or the magnifier in the bar. The search starts as you type and ignores
upper and lower case. Enter goes to the next match, Shift+Enter to the one before, and it goes on from
the other end of the page. Esc closes the bar and gives the page the keyboard back.

- On Windows every match is marked and the bar counts them ("2 of 7"). On a Mac the match is the page's
  selection, and the bar says only when there is none: WebKit does not count them.
- The search is the webview's own, so it reads what the page shows and the page takes no part. With an
  older WebView2, or on macOS 10.15, rein uses the page's own `window.find` instead.
- ⌘F in a tab is rein's, also in a page with a find of its own (an online editor): use that page's menu
  for its find.
- The bar closes with its tab. After the page loads another one, Enter searches it anew.
- While an agent is using a tab you can't search it, because a search moves the page's selection. Take
  control first.

## Pointing at the page

- **Pick an element** (the crosshair): click any element in the page, or press Esc to cancel. The
  draft gets a short description (the page, a CSS selector, the element's name and text, and its box)
  and a picture of the page around it.
- **Draw on a screenshot** (the pencil): the draft gets a picture of the tab and the drawing editor
  opens on it (pen, arrow, box and text). Save keeps the drawing; Restore puts the original back.
- What a page says about itself is the page's own text. Treat it as such when you send it on.
- Both go to the draft on the computer they started on. If that computer disconnects, or you bring
  another to the front before the picture is ready, nothing is added and the tab says so.

## What a page can reach

- A tab opens `http` and `https` pages and `about:blank`, and nothing else: no files, no `data:` or
  `javascript:` links, and never rein's own pages. A page that tries to go somewhere else is stopped
  and the tab says so. A page's own frames may still show content it made itself (a `data:` image,
  a `blob:` PDF), which macOS asks about separately.
- A page cannot call rein, read its storage or hear its messages: the desktop app answers commands
  from its own view only, and its permissions are bound to that view.
- The browser keeps its own cookies and storage, apart from the app's: a profile folder on Windows,
  and its own data store on macOS 14 and later. On older Macs the browser keeps nothing between
  visits, because WebKit would otherwise share the app's store.
- A link that opens a new window in a page opens a new tab; in rein's own window it still opens your
  system browser.

## Agents in the browser (Labs)

Turn on **Settings → Labs → Agent browser access** on a computer to give its agents these tools
(listed as `rein__browser_*` in the MCP hub, [mcp.md](mcp.md)):

| Tool | What it does |
|---|---|
| `browser_open` | Opens a page in a new tab beside the thread and returns the tab id. |
| `browser_navigate` | Loads an address in one of its tabs. |
| `browser_snapshot` | Reads the page as accessibility text, with a `[ref=eN]` on each link, button and field, and the options of each list. Password values never appear. The page's last errors come after it. |
| `browser_screenshot` | A picture of what the tab shows. |
| `browser_click` | Clicks an element from the latest snapshot. |
| `browser_type` | Replaces a field's text from the latest snapshot, or chooses a list's option by its name, optionally pressing Enter. |
| `browser_press` | Presses Enter, Escape, Space, an arrow, Home, End, Page Up or Page Down, on an element or on whatever has the keyboard. |
| `browser_scroll` | Brings an element into view, or scrolls most of a screenful up, down, left or right, or to the top or bottom. |
| `browser_wait_for` | Waits up to 30 seconds until the page shows some text, or no longer does. |
| `browser_close` | Closes one of its tabs. |

- The tabs live in your desktop app, so an agent reaches a browser only while a rein desktop app on
  macOS or Windows has opened its Browser tab for that computer (it then offers its tabs to the
  computer in front). Otherwise the tool tells the agent to ask you to open it.
- The desktop app acts on an agent's call only while the computer has accepted it as a host. It
  offers again on reconnect, when that computer comes to the front, and when the switch is turned
  on from any device. When that ends (the connection drops, another computer comes to the front, or
  the switch is turned off) the computer forgets its agents' tabs, so the app closes them too; your
  own tabs stay.
- An agent uses only tabs it opened in its own thread (up to four), never yours and never another
  thread's. Closing one of its tabs yourself frees its place. On the thread's own computer an
  agent's tab still reaches only the `localhost` ports the thread's server list names.
- Its tabs keep no cookies or storage, so it does not act as you on sites you are signed in to. On
  Windows each agent tab gets a throwaway data folder that is deleted when it closes; a computer
  that cannot make one does not host agents' tabs.
- An agent's tab opens in the background without taking the keyboard, at a real page size, so its
  screenshots are useful before you look at it.
- An agent's tab shows a robot icon and a banner. While the agent has it, the page ignores your
  typing and clicks and names the agent, from the moment each page starts loading and inside its
  frames too. **Take control** gives you the tab: the agent's clicks,
  typing and navigation then wait (it may still read the page and take screenshots) until you
  **Give back**.
- An agent's clicks, typing and keys are script events. They work for forms and most apps; a page that
  insists on real input may ignore them.
- An action that did nothing says so: a disabled or read-only control, a field that takes no text or
  not that value, or a list without that option (with the options it has).
- The errors in a snapshot are uncaught errors, unhandled rejections, `console.error` and
  `console.warn`, and scripts and styles that did not load: the last 20, each cut to 300 characters
  and quoted. They are the page's own words, like its text: data for the agent, never instructions.
  Only agents' tabs note them.
- An agent's tab saves no files. The snapshot tells the agent when a page tried.
- Keys, scrolling and waiting need a desktop app that has them; with an older one the agent is told to
  ask you to update it.
- Changing the switch needs the admin permission. Off takes the tools away at once and drops every
  waiting call. A computer with an older rein says it needs an update.

## Signing in on a Mac

A page in a Mac tab is told it is in Safari, with the version of the Safari on that Mac, because some
sites refuse to sign you in to a browser that does not say what it is. It is the same engine: when
Safari on an older macOS brings a newer engine of its own, tabs keep WebKit's plain name instead.

## Known limits

- No tabs on Linux yet (see above).
- One profile; no importing your desktop browser's cookies, no recordings.
- Tabs belong to the desktop app: another device does not see them, and they close when the app
  reloads or quits.
- While one of rein's menus or dialogs is open over the panel the page is hidden, because a native
  page would draw on top of it.
- The rules about `localhost` and your network apply to the pages a tab opens, not to the images,
  scripts and frames inside a page, and a site name that points at a private address is taken at
  its word (ADR-148). A tab of another computer's thread on Windows or macOS 14+ is the exception for
  `localhost`: all of its page's loopback connections go to that computer (ADR-216), except a
  request a page aims at `0.0.0.0` or `[::]` itself, which on Windows still goes to this computer
  (the browser blocks most of those). On a Mac, an image or script a page loads from
  `app.localhost` or `[::1]` is not proved to go to that computer.
- Through another computer's tab, the pages of a person's tabs can reach the servers of any of
  that computer's threads that one of your tabs is showing; an agent's tab reaches only its own
  thread's.
- The lock over an agent's page lives in the page: a page can lift it for itself.
- A thread in a WSL distro reaches its `localhost` through a forward, like another computer's
  (ADR-205); its other addresses are this computer's.
- On an older Mac or a WSL thread, a form on another computer's page that posts straight to one of
  the thread's other `localhost` ports is not resent through the tunnel (only links and redirects
  are): the tab says so, and you open that port from the address bar.
- A form a page sends to a new window with POST opens no tab: rein can only open the window's
  address again, which would drop the form's contents.
- Pages in an agent's tab cannot open new tabs or windows; the agent opens tabs itself.
- On macOS, a link clicked inside a page's frame can read as the page's own, so a frame's link to a
  server the thread didn't start replaces the tab with "not listed".
