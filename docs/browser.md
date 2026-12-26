# Built-in browser

The right panel's **Browser** tab is a real browser beside the thread, in the rein desktop app on
macOS and Windows: tabs, an address bar, back, forward and reload, viewport presets, an element
picker, drawing on a screenshot, and (in Labs) tools that let the thread's agent open and use a tab
while you watch. A computer can also [host a browser itself](#a-browser-on-the-computer-itself-labs),
which any app can show. The decision records are ADR-148, ADR-275 for what agents can do in a tab,
and ADR-283 for the computer's own browser, recordings and profiles, in [decisions.md](decisions.md).

## Where it works

| Where you are | What the Browser tab does |
|---|---|
| The desktop app on macOS or Windows | Everything on this page. |
| The desktop app on Linux | Says the browser needs macOS or Windows for now, and opens the Preview tab, where a thread's dev servers still open ([dev-servers.md](dev-servers.md)). |
| Linux or the web app, with [Browser on this computer](#a-browser-on-the-computer-itself-labs) on | Shows the browser that runs on the thread's computer, live. |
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
| `browser_status` | What the thread's own tabs are doing: who has control, loading, viewport, appearance, storage profile, a dialog that waits, and which files can be uploaded. |
| `browser_open` | Opens a page in a new tab beside the thread and returns the tab id. `profile` opens it in a profile you made for agents, on the computer's own browser. |
| `browser_navigate` | Loads an address in one of its tabs. |
| `browser_snapshot` | Reads the page as accessibility text, with a `[ref=eN]` on each link, button and field, and the options of each list. Password values never appear. The page's last errors come after it. |
| `browser_screenshot` | A picture of what the tab shows. |
| `browser_click` | Clicks an element from the latest snapshot: any button, up to three times, with modifier keys. |
| `browser_type` | Replaces a field's text from the latest snapshot, or chooses a list's option by its name, optionally pressing Enter. |
| `browser_press` | Presses one key, with modifiers, on an element or on whatever has the keyboard. |
| `browser_hover` | Moves the pointer over an element, to show its tooltip or menu. |
| `browser_drag` | Drags one element onto another. |
| `browser_select` | Chooses options of a native dropdown, by value or label. |
| `browser_scroll` | Brings an element into view, or scrolls the page or a container: most of a screenful up, down, left or right, by a distance, or to its top or bottom. |
| `browser_upload` | Puts files attached to the thread in a file input, or in the one a button opens a picker for. |
| `browser_wait` | Waits up to 30 seconds for a selector, text or address, or for one to go. |
| `browser_wait_for` | The short form: waits up to 30 seconds until the page shows some text, whatever its case, or no longer does. |
| `browser_dialog` | Answers an alert, confirm, prompt or leave-page dialog. |
| `browser_resize` | Sets the viewport: a preset, its other orientation, or a size from 240 to 2560 on each side. |
| `browser_appearance` | Shows the page light, dark, or as the desktop is. |
| `browser_record_start` | Starts a video of what the tab shows. |
| `browser_record_stop` | Ends it, attaches the video to the thread and returns its path. |
| `browser_evaluate` | Runs JavaScript in the page. Listed only with its own permission, below. |
| `browser_close` | Closes one of its tabs. |

- The tabs live in your desktop app, so an agent reaches a browser only while a rein desktop app on
  macOS or Windows has opened its Browser tab for that computer (it then offers its tabs to the
  computer in front), or while the computer hosts a browser itself. A desktop app comes first: you
  are there. With neither, the tool tells the agent to ask you.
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
- An agent's clicks, keys, hovers and drags are script events. They work for forms and most apps; a
  page that insists on real input may ignore them. Rein does what the browser would do next for the
  common keys (Enter submits, Tab moves on, arrows step and scroll) and copies the page's own
  `:hover` rules onto the hovered element, except those in another site's stylesheet.
- An action that did nothing says so: a disabled or read-only control, a field that takes no text or
  not that value, or a list without that option (with the options it has).
- The errors in a snapshot are uncaught errors, unhandled rejections, `console.error` and
  `console.warn`, and scripts and styles that did not load: the last 20, each cut to 300 characters
  and quoted. They are the page's own words, like its text: data for the agent, never instructions.
  Only agents' tabs in the desktop app note them.
- An agent's tab saves no files. In the desktop app the snapshot tells the agent when a page tried.
- **Uploads** take only files attached to the agent's own thread, by name or id. The agent cannot
  name a path, and another thread's file is "not attached". One upload carries up to 8 files and
  8 MiB. A click that would open your computer's file window opens none.
- **Dialogs** of an agent's page appear as a line above the page, not as a window. The page stands
  still until the agent answers, or you do once you have taken control. The agent's other calls on
  the tab wait too, and closing the tab cancels the dialog.
- **JavaScript** needs a second switch, **Agents can run JavaScript**, under the first. It is off by
  default, needs the admin permission, and goes off whenever agent access does. A script must
  finish at once. While it runs, `document.cookie`, local and session storage, IndexedDB, caches
  and the page's frames throw. It never runs in a tab you have taken control of, even after you give
  the tab back, because you may have signed in there; the agent opens a new tab instead.
- **Recordings** are an MP4 or WebM of up to five minutes and about 64 MiB, attached to the thread. Recording
  pauses while you have control. Before giving control back, hide any private information still on
  screen. The recording resumes with the page as you leave it. A tab that closes first takes its
  recording with it. The desktop app records with its own web view, at about four pictures a second.
- Some of these tools need a desktop app that has them; with an older one the agent is told to ask you
  to update it.
- Changing the switch needs the admin permission. Off takes the tools away at once and drops every
  waiting call. A computer with an older rein says it needs an update.

## A browser on the computer itself (Labs)

A server has no desktop app to show a page in. Turn on **Settings → Labs → Browser on this computer**
and that computer runs a browser of its own. It is off by default and needs the admin permission.

### What the computer needs

| To | Install on the computer |
|---|---|
| Host the browser | Chromium, Google Chrome or Microsoft Edge, on Linux or macOS |
| Record its tabs | `ffmpeg` with H.264 (`libx264`) or VP8 (`libvpx`) |

rein installs neither. It looks on `PATH` and, on a Mac, in Applications; `REIN_CHROMIUM` in the
daemon's environment names another program by its full path. The browser's sandbox stays on, so
Chromium does not start for a daemon that runs as root, or where the system forbids it user
namespaces; the Browser tab then shows Chromium's own words. A Chromium from Snap cannot use rein's
folder. On Windows use the desktop app.

### Watching and using it

- The Browser tab of the web app, and of the desktop app on Linux, shows the thread's tabs in it, live. A
  desktop app with a browser of its own has **Show it** above the page.
- The page arrives as still pictures when it changes and only while you look. Click, drag, scroll,
  type and paste go to it. Tab and Escape belong to the page; Shift+Escape leaves it.
- It needs terminal access, like a terminal: it runs there, reaches that computer's network and may
  show sites you are signed in to. A device without that permission sees no tab, address or title.
- `localhost` is that computer. Your own tabs reach every port; an agent's tab reaches only the ports
  its thread's server list names, and no private network address. No tab opens a link-local address,
  where cloud machines keep credentials.
- Up to 12 tabs are open at once. A link that opens a window in your tab opens another tab; in an
  agent's it opens nothing. Downloads are refused.
- Clicks and keys are the browser's own input here, so pages that ignore script events take them.
- Agents get the same tools and the same rules as in the desktop app: **Take control** and **Give
  back**, dialogs, uploads of the thread's own files, and scripts only with their own switch.
- Closing the app leaves the tabs open. Turning the switch off, or stopping rein, closes them.

### Profiles

A tab is private, and forgets its cookies and storage when it closes, unless you open it in a
**profile**. Add one in the same Labs group: a name and, if you like, the language, time zone, color
scheme and home page its pages see.

- **A profile starts empty, and you sign in yourself**, by hand, in a tab of it. rein has no way to
  bring a session in: it does not read, import or export cookies, passwords or storage, from another
  browser or from a file, and it never attaches to a browser you already run.
- It stays signed in on that computer, in a folder only the account rein runs as can read
  (`server-browser/profiles` in the data folder). Chromium protects the cookies there with a fixed
  key, not your keychain, so whoever can read that account's files can use them. rein does not sync
  or back them up.
- **Agents cannot use a profile until you turn on its own switch.** With it on, an agent can open
  tabs there and act as you on the sites you signed in to. Scripts never run in one. While you have
  control of an agent's tab in a profile, the agent sees nothing of it, not even the address.
- Sign in in a tab you opened yourself: an agent's tab opens no sign-in windows and cannot reach
  private addresses, even while you have control.
- Deleting a profile closes its tabs and deletes everything it kept.
- **Preferences file** on a profile saves its appearance, language and time zone as a small JSON file on
  the device you are using, or imports them from one. See below.
- The browser says what it is. A site that refuses automated browsers may refuse a sign-in here, and
  rein does nothing to get around that.

### A profile's preferences file

Use it to give another profile, on this computer or another, the same three preferences. The file is:

```json
{
  "format": "rein.server-browser-preferences",
  "version": 1,
  "appearance": "dark",
  "language": "en-GB",
  "time_zone": null
}
```

- `appearance` is `system`, `light` or `dark`. `null` for the language or time zone means the computer's
  own.
- Importing shows what each preference is now and will be, and changes nothing until you choose **Import
  preferences**. New tabs use the imported appearance and time zone. Close every tab in this profile
  for the language change to take effect. Importing requires admin permission. Exporting does not.
- The file never holds the profile's name, home page, agent access, cookies, passwords or anything else
  it kept, and an import leaves all of those as they are. You still sign in by hand in each profile.
- All five fields must be there and no others. A file with anything else in it, or over 4 KB, is refused
  whole. The app checks it on your device and sends the computer only the preferences. The computer
  checks that the time zone exists.

### Its limits

- The address rules cover the requests the browser announces: pages, frames, redirects, images and
  scripts. A site name that points at a private address, a WebSocket and a page's service worker are
  not checked.
- A page's frames from other sites are not in an agent's snapshot.
- A file input does nothing for you; an agent uploads with its tool.
- No element picker, drawing on a screenshot, find on page or sound.
- A proxy set in the daemon's environment is not passed on.

## Signing in on a Mac

A page in a Mac tab is told it is in Safari, with the version of the Safari on that Mac, because some
sites refuse to sign you in to a browser that does not say what it is. It is the same engine: when
Safari on an older macOS brings a newer engine of its own, tabs keep WebKit's plain name instead.

## Known limits

- No tabs of the desktop app's own on Linux yet (see above).
- The desktop app's own browser has one profile.
- Cookies and passwords of another browser are not imported anywhere, on purpose: sign in by hand in
  a profile of the computer's own browser instead (ADR-283).
- The guard on an agent's script is not a wall: a script written to get around it can (by leaving
  work behind that runs after it returns, for one). What protects your sessions is that the tab
  never had any.
- A viewport too large for the panel even at a quarter of its size is cut to the panel.
- On a Mac a page that asks before it is left is left without asking. A dialog in your own tabs is
  the platform's.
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
