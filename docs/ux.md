# rein UX

How rein behaves for the person using it: the frame, the thread lifecycle, the keyboard, the
states every screen handles, and how rein talks. Tokens, type and component rules are in
[`DESIGN.md`](../DESIGN.md); product intent is in [`PRODUCT.md`](../PRODUCT.md); each feature's
own behaviour is in its page under [docs/](README.md). When this page and the code disagree, the
code wins and this page is wrong.

**Mode:** Operate. The user is in a task; familiarity is a feature. The product-specific grammar is limited to the thread lifecycle, the single-accent attention rule, the approval card above the composer, and provenance (host / harness / machine) shown at every decision.

**Three invariants**

1. **Nothing is silently stuck.** Every thread is in one section (Pinned, Active, Working, Snoozed or Settled), and anything that needs a human raises a hand in Active with an approval card above the composer.
   Approve is for this one call. When a harness can remember more, the card offers that as its own
   button, which says what is remembered: Claude's **Allow for this session: …** keeps a command
   pattern, a tool, or edits in one folder (for a file directly in the home folder, that file only)
   until that Claude session ends. A rule too long to show in full is not offered. It never changes the
   thread's permission mode, plan mode starts a session without it, and a turn an outside agent
   asked for neither offers nor inherits it (ADR-253).
2. **Where it runs is visible.** A harness name is always accompanied by its host; a subagent by its machine and harness; an MCP server by the targets that can actually receive it.
3. **Every automated action is reversible.** Resume, settle, snooze, revoke, disable, cancel and fail over all have a manual counterpart and a stated consequence.

## Visual language (Quiet native)

The visual grammar is the one in [`DESIGN.md`](../DESIGN.md):

- **One accent, and it only means "you".** 258° blue marks a needs-you dot, the primary answer action, focus and selection. Running, queued and done agents stay graphite; a screen with no blue is a screen that needs nothing from you.
- **Status colour is semantic and always paired with a word or glyph.** Amber is a limit or a pause, red is failure or an unreachable host, green is a pass or a healthy dot.
- **Hairlines, not boxes.** Panes are separated by 1 px lines and the sidebar/content tonal step. The only bordered objects are real objects: a change set, the composer, an approval request, a resume card.
- **Typography carries hierarchy.** Geist at 13/18 for UI, 14/22 for agent prose with a 720 px column, 15/17/20 for titles, weights 400/500/600. No uppercase eyebrows or numbered rows. Geist Mono only for code, paths, commands, model slugs, terminal output and diffs.
- **Provenance is one quiet line.** "atlas · Claude Code · claude-sonnet-5-5 · rein/fix-flaky-auth" sits under the title and drops items from the right on narrow widths; blobatars appear only where identity matters.
- **Liveness is truthful.** A 14 px orb moves only while work is happening; every terminal state is a static glyph; reduced motion freezes every orb without losing information.
- **Decisions get calm, competence gets density.** Tool rows are 28 px, table rows 40 px, phone list rows 66 px; approval, consent and resume surfaces keep whitespace.
- **Native before branded.** Desktop uses sidebar / list / detail / inspector / tabs; phone uses a large title, a tab bar, pushed screens and sheets. The wordmark is lowercase text, not a logo block.
- **The window frame.** The desktop app has no separate title bar, as in T3 Code: the sidebar's top row and each pane's header reach the window's top edge and move the window. On Windows a press there, while the button is held, starts Windows' own window move, so snapping to edges and corners and shaking work as on a native title bar (a quick click moves nothing, and does not move the window from a button pressed right after it, except in the rare case ADR-137 describes: the app stalls just as you click and you let go and press a neighbouring button within half a second); a finger moves it too, followed by the app, to where it lifts (no snapping by finger, a maximized window stays put until a double tap restores it, and a mouse or pen press ends the finger's drag); a double-click maximizes or restores (a triple-click's third press drags again), a right-click (not a keyboard context menu) opens the window's system menu where it landed, and resting on maximize opens the snap-layout menu ([ADR-137](decisions.md#adr-137-windows-drags-its-title-bar-by-script-as-linux-does-and-no-css-app-region-is-used)). On Windows and Linux, minimize, maximize and close are Windows-style caption buttons at the top right (46 px, full header height, close red on hover, dimmed while the window is inactive), set apart from the header's own buttons by a hairline. On macOS the native traffic lights sit inset at the top left, centred on the header row from the buttons' measured size, the row there keeps 90 px for them except in fullscreen, a double-click does what System Settings say, and the first press on an inactive window moves it in one go from the empty corner around the traffic lights (anywhere else it only brings the window forward) ([ADR-131](decisions.md#adr-131-the-desktop-windows-title-bar-is-the-apps-own-top-row-as-in-t3-code), [ADR-133](decisions.md#adr-133-macos-drags-from-a-remembered-mouse-down-and-measures-where-its-traffic-lights-go)). The demo banner across the top of the main column moves the window too; its button keeps its clicks, and it is as tall as the header row and shares its centre line. What arrives by itself is not a banner: a shared tool's approval, the connection, a new device and the WSL notice float as cards just under the header row, at the column's top end, so none of them ever moves the screen down (ADR-299). The connection's card can be dismissed; the next problem or the next outage shows it again. A tool approval says so to a screen reader as it arrives, leaves when it runs out, and can be put away with **Not now**: it then waits as one line above the sidebar's footer, still counted as needing you. It moves below the find bar, the IDE's file tabs and editor bar, and a maximized right panel's tool bar; it steps aside while the harness switch or a phone sheet is open; and over a maximized Browser tab the page is hidden while a card overlaps it (a native page would draw over the card), until the notice is answered or expires.

---

## 1. Surfaces and routes

The web app serves every route under `/app/`; the desktop and phone apps serve them at the root.

| Surface | Route | Job |
|---|---|---|
| Inbox | `/` | Decide what needs attention now, or start a thread. |
| Thread | `/t/:threadId` | Supervise one run: stream, tools, approvals, replies. |
| IDE | `/ide` (⌘E from a thread) | Read and edit the selected thread's project; review diffs ([diffs.md](diffs.md)). Desktop only. |
| Pull requests | `/pulls` | Pull and merge requests across forges ([forges.md](forges.md)). |
| Issues | `/issues` | Issues across forges ([forges.md](forges.md)). |
| Usage | `/usage` | Tokens, cost, speed, account limits ([metering.md](metering.md)). |
| Memory | `/memory` | Cross-harness memory, while that Labs feature is on ([memory.md](memory.md)). |
| MCP servers and skills | `/library`, `/library/skills` | Shared tools ([mcp.md](mcp.md), [skills.md](skills.md)); reached from Settings → Tools. |
| Workflows | `/library/workflows`, `/library/workflows/runs/:runId` | Multi-step runs and their questions, while that Labs feature is on ([workflows.md](workflows.md)); reached from Settings → Tools. |
| Settings | `/settings/:section` | `general`, `appearance`, `notifications`, `chat`, `shortcuts`, `threads`, `schedules`, `source-control`; for machines `hosts` (Hosts & devices, also at `/hosts`), `harnesses`, `worktrees`, `providers`, `resume`, `forges`, `memory`, `labs`; for the account `account`, `access`. |
| Code check | `/pairing` | Compare and confirm a pairing code ([mobile.md](mobile.md)). |
| Add a computer | `/add` | rein-connect first, then a QR, link or code (ADR-083). |

The command palette (⌘K) is an overlay, not a route. Deep links use `rein://` (`pair`, `connect`,
`callback`, `thread`); `h4rn://` is still accepted for 1.x links (ADR-066).

---

## 2. Navigation model

### Desktop (≥1024 px): one sidebar, one main area, one collapsible panel

```
+----------------------+---------------------------------------+----------------------+
| SIDEBAR 288px        | MAIN                                  | PANEL 400px          |
| (240-420, ⌘B)        | flex, min 560px                       | (320-640, ⌘⌥B)       |
|                      |                                       |                      |
| rein        [▢] [✎] | Thread header: title, provenance,     | Changes Files Sub-   |
| Search or run    ⌘K  |   state, actions | Thread|IDE >_ ▢    | agents               |
|                      |                                       |                      |
|                      | Stream ─or─ IDE editor                | file list + diffs    |
| api     atlas    ⌄   |                                       |                      |
|  Fix flaky auth  2m  |                                       |                      |
|  Claude Code  ⬤ you  |                                       |                      |
| relay   orion    ⌄   |                                       |                      |
|  Ship relay retry 18m|                                       |                      |
| Working 3         >  | Composer                              | Revert all… Open in  |
| Snoozed 2         >  |                                       |                      |
| Settled 14        >  |                                       |                      |
| ● 3 of 4 hosts ▾ ··· |                                       | IDE                  |
+----------------------+---------------------------------------+----------------------+
| IDE status bar: rein/fix-flaky-auth · atlas · Ln 49, Col 31 · UTF-8 · TypeScript          |
+-------------------------------------------------------------------------------------------+
```

- **One left column, always the sidebar.** Nothing else docks on the left. Secondary
  destinations either take over the sidebar (Settings, including MCP servers, Skills and Memory,
  swaps the thread list for a settings nav with a back button) or render their list in the main
  area (Pull requests, Issues, Usage).
- **Sidebar.** Header: wordmark, hide-sidebar and new-thread buttons. Then search/run, the
  thread list in T3 Code's sections (§3: Pinned and Active, then the folding Working, Snoozed
  and Settled sections at the bottom), and a footer with `● N of M hosts ▾` (presence, latency,
  route, WSL distros, pair a device, manage hosts) plus icon buttons for Pull requests, Issues,
  Usage and Settings (Memory opens from Settings → Memory, ADR-166). The list is one list by default; a row's second line leads with
  its project. **Settings → Labs → Group threads by project** (per device, off by default, T3's
  "boring sidebar") puts Active threads in project folders under a "Projects" heading: Pinned
  stays above the folders, Snoozed and Settled below, and the Working section is off. A project
  you added keeps its folder (with its menu and "New thread here") even when none of its threads
  is Active, for example when its only thread is pinned; it sorts by its threads' latest
  activity. A project is a folder on a host, so the same repo on atlas and orion is two folders; a folder header
  shows the name and a small grey host, collapses, and keeps a blue dot when one of its threads
  needs you. The sidebar is resizable and ⌘B hides and shows it, even while typing (the terminal
  keeps Ctrl+B); the choice survives a reload. When it is hidden, the thread and IDE headers start
  with Show sidebar and New thread, and every other page (inbox, pull requests, issues, usage,
  settings) shows the same two buttons in a 48 px rail on the left, as T3 Code keeps its toggle in
  the top bar. Show sidebar keeps the blue dot.
- **Main area** shows one thing: the selected thread, the selected thread's project in the IDE,
  or a page. The `Thread | IDE` toggle (⌘E) sits in the same place in both views, next to the
  terminal and right-panel buttons.
- **One right panel, scoped to the selected thread.** Tabs: **Changes** (agent diff by turn or
  vs HEAD. Revert targets the selected turn on the computer that supplied the list. It writes
  back a pre-turn copy (the File rewind checkpoint, or a first look at a file the turn had not yet
  changed) and deletes only paths a checkpoint proves absent. Files it cannot undo keep a
  disabled Revert button with the reason, and Revert all covers only the files that qualify. It
  refuses linked paths, changed bytes and computers without `guarded_revert`. See ADR-222), **Files** (the thread's workspace tree), **Preview** (one HTML file, sandboxed), and
  **Subagents** (tree and details). While an agent works, Changes reads its list again when a tool
  call or the turn ends, at most every two seconds and only while it is on screen. The diffs shown
  stay until the new ones land, and only files that changed are read
  ([ADR-294](decisions.md#adr-294-the-changes-and-files-tabs-refresh-on-purpose-and-keep-what-they-show)). Closed by default; open/closed state, width and last tab are
  remembered in `localStorage`. Changes, Files and Subagents keep their scroll place per thread while
  the app runs; a reader who scrolls before the content is back goes where they scroll. The Files tree
  follows files that are made and deleted while it is on screen. It never holds a second thread, app navigation, or the terminal.
- **Terminal** stays a bottom drawer under the composer (<code>⌘`</code>), not a panel tab.
- **IDE.** ⌘E switches the main area to the IDE for the selected thread's project: tabs, the
  `Edit | Diff` segment with one source picker (Uncommitted, Turn, Branch, Commits), the base or
  commit picker while a wider source is open, the "Changes by <agent> in <thread> since …" scope
  strip, the editor/diff and the status bar. Selecting a thread in another project switches the
  workspace and restores that project's tabs ("Restored N tabs" appears quietly at the end of
  the tab strip). The file tree lives in the right panel's Files tab. The header names the
  workspace (monogram, host, path) and carries a thread chip; clicking it, or ⌘E, returns to
  the thread.

### Tablet (768–1279 px): the same frame, tighter

- The sidebar starts at its minimum width and the right panel opens over the main area rather
  than pushing it below 560 px.
- The `Thread | IDE` toggle, terminal drawer and right panel behave exactly as on desktop.
- Dialogs become 480 px sheets; the command palette stays centered and 560 px.

### Phone (<768 px): one column, grouped inbox, sheets

- The tab bar holds Inbox, Pull requests, Usage, Hosts and Settings. Memory opens
  from Settings → Memory (ADR-166). Settings opens a grouped list of every other Settings page, in the desktop
  sidebar's order, with MCP servers and Skills under Tools; each page has a **‹ Settings** back control.
- The Inbox badge counts threads with a pending decision or guest request, including approvals
  forwarded to settled parents. Failures and lost connections count until the person opens the
  thread. The badge also counts pending MCP approvals. Unread completions keep their marker on
  the row. The badge disappears when nothing needs attention.
- The inbox has the same sections as the sidebar (one list by default, project folders when this
  device groups by project), with the folding Working, Snoozed and Settled headings in thumb
  reach at the bottom. **New thread** floats at the bottom right, above the tab bar; it steps aside
  while you select threads.
- Back works on every screen: Android's button or gesture, a swipe from the left edge in the iPhone and
  iPad app, and a back control on each screen that has no tab. It closes what is open first, then
  returns to the screen before, or goes one level up when an alert or a link opened this one
  (ADR-288). While a device waits for approval it closes popups only.
- While the on-screen keyboard is up, the app ends above it: the field being typed in, sheets and
  dialogs stay in sight, and the tab bar leaves until the keyboard closes. Where little room is left,
  headers and notices give way to the field too.
- A thread is a full-screen push: back chevron, title, state word, overflow. Bottom navigation is
  hidden; the composer sits above the safe area and an approval is a sticky card above it.
- The right panel becomes **one** large-detent sheet over the thread with a `Changes | Subagents`
  segment (blue dot when a child needs you) and Done, plus **Preview** while an HTML file is open.
  Changes shows the file list and the first file's diff; Subagents shows the tree and details;
  Preview renders the page sandboxed. **Files and the IDE are desktop-only**, and the sheet says
  so.
- Terminal is a full-screen sheet with the key bar.
- **Touch**: 44×44 px minimum; no hover-only affordances; long-press opens the same context menu as right-click; swipe-back is supported but every screen also has a visible back button.

### HTML preview

The right panel's **Preview** tab renders one HTML file an agent wrote, sandboxed. What it loads,
what it refuses and how links leave it are in [html-preview.md](html-preview.md).

### Pane behaviour

| Event | Desktop | Tablet | Phone |
|---|---|---|---|
| Open thread | Main area replaces; sidebar selection persists | Main area replaces | Full-screen push |
| Back | Browser/app back returns to previous detail | Back returns to list | Back returns to list; Android's Back first closes what is open (a sheet, dialog, menu, the terminal, find, the draft), one layer a press |
| New thread | Project chooser (centred, like the palette), then the draft in the main area | Same | Full-screen chooser, then the draft full-screen |
| Delete/revoke | Alert dialog | Alert dialog | Confirmation sheet |
| Command palette | Centered 560 px | Centered 560 px | Full-height search sheet |
| Right panel | Third column or hidden | Overlay | `Changes \| Subagents \| Preview` sheet |
| Settings | Takes over the sidebar | Takes over the sidebar | Pushed page |

### Following the newest output

The thread view follows its end while you are there: any size change below (new output, the composer growing, an image decoding, a code block highlighting after the reply ends) brings the end back into sight. It stops following on your intent, not a distance: a wheel or finger moving up, Page Up, Home, Arrow Up or Shift+Space in the thread, or dragging the scrollbar up. However small the step, it counts. Scrolling back down to the end, End, or **Jump to latest** (a small button above the composer while you are away from the end) follows again. Find in thread and the turn shortcuts stop following too, so the next token does not pull you away from what they showed. Find moves only when you step or its match changes: scroll away while a reply streams and it leaves you there.

Two things you do yourself count as well. Opening a tool call, a fold or a prompt at the end stops following if it pushes the end out of sight, so the row stays under the pointer; closing it follows again. Sending a message goes to it and follows, wherever you had scrolled; a message from another device, or one kept from before a restart, does not. On a phone, dragging back through the thread closes the keyboard.

Nothing in the thread moves by itself (ADR-295). A reply has the row for its actions from its first word on, and the live line ("Thinking") sits in it, so the words stay put when the reply ends. The line that says when the thread finished has its room while the thread works, and your own message is as tall while it is sending as once it is sent. A suggested prompt does not change the composer's height: it stays on the box's one line, and the phone's **Use suggestion** floats over the empty end of the thread. None is offered while a message of yours is on its way.

When a panel or the window changes the width of the text, the line you are reading stays where it is, also inside a long reply (ADR-315). At the end the thread goes on following instead.

A question you answered stays in the thread, where it was asked: one line with the answer and the question, which opens to every question and its answer. It shows for answers from another device too, and stays when tool calls are hidden. A question that ended with nobody answering it, and an approval, leave no line.

A fork or a side chat that takes a moment opens only if you are still where you started it. Otherwise it waits in the list, and a toast offers to open it.

### Persistence

- Last route, last thread, last tab, context tab, pane widths and theme persist per device.
- A list comes back where you left it, for as long as the app runs: the inbox after a thread on a phone, the sidebar after Settings, and the phone's Settings list. The place is kept by row, so a thread settled or added above it meanwhile does not move what you were looking at.
- The sidebar brings the open thread's row into view only when you opened the thread from somewhere else: Next, Previous or the last thread from the keyboard, the command palette, an alert or a link. It holds still for a click on a row, a pin, a settle (also when settling opens the next thread), a drag, and a draft that becomes a thread when you send its first message.
- Device settings saved as one value (shortcuts, notification switches, the sidebar's project order and sorts, thread row items, tool call modes) save on top of what is stored now, not a copy read at load, and follow another tab's change, so two tabs of the web app never erase each other's settings. A change storage refuses holds in that tab and is made again on what is stored once it works. A shortcut whose chord another command has by then goes back, and its row in Settings says which command has it.
- Pane widths are per form factor, not global: a user can have a wide list on desktop and a default list on tablet.
- Selection is restored only if the object still exists.

---

## 3. Thread lifecycle and the attention model

Threads follow T3 Code's model (ADR-056). Settlement, pins and list order are **stored**: a thread is Settled because the person or the auto-settle sweep settled it, and it stays there until it gets new work. Every thread is in exactly one **section**, in this precedence: **Snoozed**, **Settled**, **Pinned**, **Working**, **Active**. A new thread, and one that never ran, is Active.

The sidebar and the phone inbox show the sections as one list (ADR-056; T3's `Sidebar.tsx`). An older client still reads the summary's legacy `tab` projection: Working when the thread is working, Settled when it is settled, and Done for everything else.

```mermaid
stateDiagram-v2
    [*] --> Active: created, imported as a fork
    [*] --> Settled: imported conversation
    Active --> Working: turn queued or running, or background work holds it
    Working --> Active: turn ended and no background work holds it (after the 2 s grace)
    Working --> Active: a hand raised (approval, question, guest message) or a failure to see
    Active --> Pinned: pin
    Working --> Pinned: pin
    Pinned --> Active: unpin
    Active --> Settled: settle (by hand)
    Active --> Settled: idle 7 days (sweep, backdated)
    Active --> Settled: linked pull request merged or closed after the last message (sweep)
    Working --> Settled: settle by hand while only background work holds it (ends its watches)
    Pinned --> Settled: settle (clears the pin)
    Settled --> Pinned: pin
    Settled --> Active: un-settle, or any new message
    Active --> Archived: archive
    Settled --> Archived: archive
    Archived --> Settled: restore, when it was settled before
    Archived --> Active: restore otherwise, any new message, or a raised hand
    Archived --> Pinned: pin
    Active --> Snoozed: snooze
    Pinned --> Snoozed: snooze (the pin stays)
    Settled --> Snoozed: snooze
    Snoozed --> Active: snooze ends, a typed message, or a raised hand shows it early
    Snoozed --> Pinned: pin, or the snooze of a pinned thread ends
    Snoozed --> Settled: settle (clears the snooze), or the snooze of a settled thread ends
```

The diagram names where a thread is listed, not every fact it carries: a pinned or settled thread can be working too, and shows in Pinned or Settled because those sections come first. Where the diagram says Active, a thread that is working at that moment is listed in Working instead.

### Rules

| Fact | Section | Needs you |
|---|---|---|
| Snooze in effect and no hand raised since it began | Snoozed | no |
| Stored override is Settled | Settled | no |
| Pinned | Pinned | if a hand is raised |
| Turn running or queued, or a watched pull request or working subagent holds it; no hand raised (or the 2 s grace after) | Working | no |
| Everything else, including a pending approval, question, guest message, failure or limit pause | Active | **yes** when a hand is raised or a turn finished since the last visit |

- **Working** is T3's predicate: a running or queued turn, or background work the thread waits on (a watched pull request, a subagent that is still working), with no raised hand. Background work does not hold a thread while a failure waits to be seen (a failed turn, a token or turn limit, or a raised failure); once the person has seen it, the background work holds it again. A rate-limited thread is not working, even with auto-resume armed. After a turn ends the row stays in Working for 2 s so a continuation does not flap it; the grace is skipped when the thread needs the person, was just moved, is pinned, settled or snoozed, or when the run completed 60 s or more ago.
- **Unread** means a turn completed after the person last opened the thread. Opening a thread records a visit on the daemon, so every device agrees.
- **Pins** are durable: a pin survives new turns and restarts, and a pinned thread never auto-settles. Pinning a settled thread brings it back to Active (pinned). Pinned threads have their own order; Active threads can be ordered too.
- **Settle** is refused while a turn runs, an approval or question waits, or a typed message is queued (the reason is shown). Settling cancels queued automatic runs, clears the pin, the order and the snooze, turns off limit auto-resume, ends the guest link and stops pull-request watches. A settled thread cannot start a pull-request watch; bring it back to Active first. Any new message un-settles the thread.
- **Snooze** hides a thread until its time. A raised hand (an approval, a new question, a guest message, a new failure) shows it early, but the stored snooze stays: once the hand is dealt with, the thread is snoozed again. Only a message the person types, or answering its question, ends a snooze; a scheduled run or a pull-request wake does not. Run completion never wakes it. Snoozing is refused while an approval or guest message waits or a turn is about to start.
- **Archive** takes a thread out of every section and count and keeps its whole history (ADR-274). It is refused when Settle would be, and ends the same things. It is never automatic, and settling a thread never archives it. **Archive thread** and **Restore from archive** are available in the thread menu and command palette. In an archived thread the Settle shortcut restores it. **Settings → Threads → Archived threads** lists every connected computer's archived threads with **Restore**, and the command palette's search still finds them. A restored thread returns to Settled if it was settled before, and to Active otherwise. A subagent or side chat is put away with its thread.
- **Auto-settle** runs on the daemon every minute, so it happens while the apps are closed. After **7 days** without activity (1 to 90 days, or Never; machine-wide) a thread settles, dated to when it went quiet. Activity means the last user message and the last turn's request, start and end; an early snooze wake or a snooze that ran out counts too. Placement changes and visits do not. Changing the setting, starting a watch or setting a thread to Never is ordered with a settle already being written: it either counts for that decision or waits until the settle is stored. A thread is skipped while it has a stored override, a pin, auto-settle set to Never, a raised hand, a running or queued turn, a limit pause with auto-resume armed, background work, a pull-request watch or an effective snooze; with **Keep threads with a pull request** on, any linked thread is skipped from inactivity settling. A linked pull request settles a thread too, as in T3: when it closes, or merges with **Settle threads whose pull request merged** on (the default), after the last message the person typed, the thread settles at the next sweep, dated to its last activity. A pull request linked after it had already ended does not count, and while any linked pull request is open, or rein could not read it, only inactivity can settle the thread. A reopened pull request is noticed: a close is read again before it settles anything. rein reads a linked pull request for this only while the thread could settle at all (no pin, no Never, nothing pending, no watch), at most every ten minutes, and waits longer after failed reads. When the last watch or working subagent lets go, the sweep runs at once. A subagent thread settles with its parent, in the same sweep however deep it is.
- **Nothing outlives its session or turn (ADR-196).** When an agent dies, is restarted or detached,
  its approval and question cards come down at once: nothing can answer them any more, so they do
  not keep the thread waiting, block a rewind or keep its next session from being ended when idle.
  A turn that ends takes the main agent's open cards with it, and the agent is told no so it is not
  left waiting. For ACP and Antigravity, rein cancels only that request, leaving future permissions
  unchanged. A card from one of the agent's own background subagents stays up and answerable
  while that subagent runs, and comes down when its session ends. Every tool call the turn still
  showed running is shown stopped ("Stopped when the turn ended."), also after a daemon restart; a late update from
  the agent does not bring the spinner back. A subagent's card shown on its parent keeps its own
  lifecycle. If rein itself hits an internal error while running a turn, the turn ends as failed with
  "rein hit an internal error; send again to retry", and the next message starts a fresh session.
- **Clock truth:** the server owns the reset time and settlement; the client renders with a measured clock offset and shows “just now / 2 min ago” plus an absolute time on hover. A sleeping phone never computes a countdown from stale local time.

### The sidebar's sections

- **Order.** Pinned threads come first: those with an order key by key, then the rest newest first; a new pin goes to the top. Active follows. With the Working section on, Active is ordered by when each thread came back to the person (created, un-settled, its last turn's request or end, or the moment it stopped working), newest first. With it off, threads without an order key come first (newest of created or un-settled, so new and un-settled threads land on top), then the arranged ones by key. Working is ordered by the last message sent; Snoozed by wake time, soonest first; Settled by when it settled, newest first.
- **Folding.** Working, Snoozed and Settled sit at the bottom of the list and fold away under a quiet heading with a count; they are closed by default and each remembers whether it is open on this device. Working and Snoozed are named only while they hold a thread; Settled is always named, so a closed shelf still says how much it holds. A closed section still shows the thread that is open (on screen, in the thread or the IDE view); back on the Inbox or on another page nothing is open, so it shows none, even though the last thread stays selected. Settled shows its newest 10 threads and **Show N more** for the rest, 25 at a time. A closed project folder also keeps showing the thread that is open, as T3 does. **Next / Previous thread** walk only the rows the list shows: the rest of a closed section or project folder and the Settled rows past **Show more** are skipped, and the open thread keeps its place; with nothing open, Next starts at the top and Previous at the bottom.
- **Rows.** A pinned row carries a small pin. Unread (a turn finished since the last visit) is the blue needs-you dot and the word Unread; opening a thread records the visit, and a thread stays read while it is open and its window is shown and focused. A turn that finishes in a minimised or background window, a background browser tab, or a phone app that is put away stays unread on every device until you come back to that window, as in T3. Settling a thread whose snooze has woken also marks it seen up to the wake, as T3 does: what finished while it slept is no longer unread, and anything after the wake still is. Hovering a row offers its one section action: **Settle**, **Un-settle** on a settled row, **Wake** on a snoozed one. A row whose turn is running or queued, that waits on an approval or a question, that has a message waiting to be sent, or whose usage-limit pause still holds a prompt to resend offers none, because the daemon would refuse the settle (a pause whose turn already ended may settle, which cancels its auto-resume); its menu still has **Settle**, and says why. A snoozed thread leaves Snoozed the moment its time comes.
- **Thread menu** (row menu, right-click, the thread header and the command palette): **Pin / Unpin thread**, **Move up** and **Move down** (where the section keeps an order: Pinned always, Active while the Working section is off and threads are not grouped by project; disabled at either end), **Settle / Un-settle thread**, **Snooze** with the configured options then **Custom…**, or **Wake thread**, and **Auto-settle behavior** (**Follow settings** or **Never**, the current one checked). While the open thread's worktree holds a fork's code that was not set up, it has **Run setup…**, which asks first because it runs somebody else's code. On a phone the menu also has **Arrange threads…**. Snooze is disabled while a guest message waits or a turn is about to start, including a message typed during a running turn, for the daemon's two minutes; the daemon refuses an approval-blocked snooze with its reason (the summary does not tell an approval from a question, and a question may be snoozed). On a phone the choices sit in the menu itself; while snoozing is refused there is a single disabled **Snooze** row. The command palette lists the same choices, each as **Snooze: …** with its wake time.
- **Undo.** Unpin, settle and snooze show a notice with **Undo** for five seconds. Undo puts the thread back where it was: undoing a settle un-settles it with its old un-settled time and restores its pin (with its place) or its Active place, then its snooze. Undoing a new snooze of a thread that was already snoozed brings its earlier time back. Several actions of the same kind undo together, and a newer action on the same thread cancels an older Undo that would fight it. A reconnect withdraws any Undo still on offer, since the list it was planned from has been reloaded. `⌘Z` triggers the latest Undo, even from the composer right after the action, until another key is pressed or text changes without a key (a paste from a menu, dictation, a drop); after that it is the field's own undo again. Holding `⌘Z` undoes once. The notice comes with the action, so Undo can be pressed before the computer has answered: the thread shows back in its place at once, the Undo is sent after that answer, and an action that was refused leaves nothing to undo.
- **Snooze options.** **Settings → Threads → Snooze options** edits what every snooze menu offers, up to eight: a duration (1 minute to 30 days) or a time on a day (today, tomorrow, or a weekday, meaning the next one after today). They default to T3's: in 1 hour, in 3 hours, this evening at 18:00, tomorrow at 9:00, next week on Monday at 9:00. The daemon stores them with its thread settings, so every device, the phone menu, the palette and `⌘⌥S` share them. Each row previews the menu entry it makes, or says why it makes none (passed for today, a duplicate, the same time as one above); rows re-sort by wake time once focus leaves the list, keeping a value typed just before. Menus list the options soonest first, one per wake minute, and leave out a today option whose time has passed; with none left they offer only **Custom…**. `⌘⌥S` takes the soonest. **Custom…** opens a dialog: a date and time in this device's time zone (a date that rolls over or a time the clocks skip for daylight saving is refused), or a duration in minutes, hours or days that starts when it is confirmed (a day is 24 hours); it shows when the thread will come back and links to the options. Several picked threads snooze together from the multi-select menu or the phone's Select bar (below).
- **Dragging** (desktop sidebar, T3's sortable list). Drag a row up into Pinned to pin it at the drop position (with no pins, bring the pointer to the list's top edge, wherever the row was grabbed), down into Active to unpin it (never asking first), onto the **Settled** heading to settle it, or out of Snoozed or Settled into Active to wake or un-settle it. Nothing drops into Working or Snoozed, and a Working row does not drag. Within Pinned, and within Active while it keeps an order (the Working section off), dragging reorders. The dragged row lifts and shows the drop's verb with its icon (**Pin**, **Unpin**, **Settle**, **Un-settle**, **Wake**) in place of its status and hover actions; reordering inside a section shows none. The other rows slide aside to open the gap, Pinned and Active are named at their boundary only while dragging (with no pins, a line on the top edge), and the section under the pointer takes the accent. Escape cancels, and so does the window losing focus, the app being hidden, the pointer being lost, or the dragged thread leaving its section on another device (any other change to the list mid-drag just moves the gap to where the rows now are); a pointer outside the list (beside, above or below it) has no target, and releasing there drops nothing. A drop is one request to the daemon, so it shows at once and goes back whole if the daemon refuses it; the list scrolls near its edges and keeps its scroll position after a drop, a pin or an unpin. Dragging is off while grouping by project (as in T3), while a search or filter is on, and on a daemon without the one-request drop (`thread_lifecycle` below 3), whose menu says to update rein. Dragging is by pointer (mouse or pen; the phone uses Arrange threads); the keyboard has Move up, Move down and the menu's section actions.
- **Range action.** Press a row's **Settle**, **Un-settle** or **Wake** button and drag up or down: every row of that section between it and the one under the pointer that the action applies to is highlighted with the accent's soft fill, and releasing applies it to all of them (a range settle shows one Undo, once, that restores every row). Escape, the window losing focus or the list closing cancels; a press without moving is the ordinary click. Unlike dragging, it works while several computers' rows are listed and on an older daemon, because each thread is settled, un-settled or woken on its own computer (ADR-146); it is off while grouping by project and while a search or filter is on.
- **Selecting several** (ADR-146, T3's multi-select). On the desktop and the web, `⌘`-click (`Ctrl`-click off a Mac) adds a row to the selection or takes it out, and `⇧`-click adds every row from the last one picked to the clicked one, in the order the list shows them. Another `⇧`-click from the same row replaces that range, so one that went too far shrinks; rows picked on their own stay. With nothing picked, the thread on screen counts as picked while the list shows it, so the first `⌘`-click selects both (a thread a search or filter hides, or a side chat, never joins). Picked rows take the accent's soft fill, also under the pointer and on the open row; while anything is picked, screen readers hear picked rows as selected and the open row as current. Right-clicking a picked row, or its **⋯**, opens the selection's menu instead of the thread's: a heading with the count, then **Pin**, **Unpin**, **Settle**, **Un-settle**, **Snooze** with the configured options and **Custom…**, and **Wake**, each only where it applies to a picked thread and with the number it applies to when that is not all of them ("Settle (3)"); a thread the daemon would refuse to settle right now (a running turn, a waiting approval or a queued message) is left out of Settle, as its row offers no Settle either. **Clear selection** ends it. A row outside the selection keeps its own menu. On a phone, a row's menu (a long press) starts with **Select**, which picks that row and puts a **Select bar** in the tab bar's place: a close button (**Clear selection**) and the count, then **Settle**, **Snooze** (the options and **Custom…**) and **Pin**, each turning into **Un-settle**, **Wake** or **Unpin** when that is all the picked threads allow; when none can be settled or un-settled right now, **Settle** stays, disabled. While the bar is up a tap picks or unpicks a row instead of opening it, and each row shows a tick in place of its project's letters. A selection clears after an action, on Escape (one an open menu or dialog does not take first), on a plain click that opens a row, on going anywhere else, and when another computer comes to the front; a picked thread that leaves the list (deleted, its computer gone) leaves the selection. Unpin asks first, once for all of them, when **Confirm before unpinning** is on; **Cancel** keeps the selection. Settle, Snooze and Unpin offer one Undo for every thread they moved, as one thread's would; Settle moves on past the open thread when it is among them, at the press. The picked threads can be on several computers: each thread is fixed to its computer when the action starts, so its requests and its Undo reach that computer even if another one comes to the front meanwhile, each request is shaped for that computer's own rein version, and every picked row shows its change at once, each computer gets its own threads' requests in the list's order, up to four at a time, and the computers are asked side by side, so a slow or unreachable one holds up no other. A thread that did not change raises no notice of its own: one notice says how many changed ("2 of 3 threads settled") and, for each computer, how many did not and why.
- **Arrange threads** (phone). A sheet with Pinned, Active, then Snoozed and Settled folded. Drag a card's handle within or between Pinned and Active to reorder, pin or unpin; drop on the Settled heading to settle; expand Snoozed or Settled to drag a parked thread back into a live section. Working threads are listed in Active here. The card under the finger says what the drop does before release, the other cards slide aside, and each drop saves at once. Dismissing the sheet, switching apps or losing the touch mid-drag cancels the drag. While the Working section is on, Active is ordered by return time, so only moves between sections apply, and the sheet says so. A handle's arrow keys move its thread one place.
- **Per device.** **Settings → Threads → Sidebar** has the Working section (on by default) and **Confirm before unpinning** (off by default); with it on, unpinning from a menu or the shortcut asks first.
- **Auto-settle settings** live in **Settings → Threads → Auto-settle** and belong to the daemon: settle after 1 to 90 inactive days or never, keep threads with a pull request, and settle threads whose pull request merged (on by default; a closed pull request settles a thread either way). With inactivity at Never and that switch off, nothing settles on its own. A daemon older than `thread_lifecycle` 4 stores the merge switch but never acts on it, so there it is shown off and locked with a note to update rein.
- **Subagent limit.** **Settings → Threads → Subagents** limits how many subagents each thread may have at work at once, 1 to 50, off by default and per computer (ADR-273). A Delegate past it is refused inside the dialog, which keeps what was typed. A computer whose rein predates it shows no control, only a note to update.
- **Older daemons.** A paired or relayed daemon older than ADR-056 (`hello.thread_lifecycle` below 2) sends only the legacy tab. The list derives its sections from that tab, the pin and the snooze; pin, settle, un-settle and snooze go through its `set_thread_tab` and `snooze` requests; undoing a settle moves the thread back to the tab it was in (Working, Done, or pinned in Working), and that move, like the settle, holds until its next turn starts, because the old requests cannot clear a move by hand. Such a daemon records no visits, so its rows say Done rather than Unread and carry no blue dot for it; Auto-settle behavior and the daemon settings are hidden with a short "Update rein on this machine" note.

**Conversations that could not be read** (ADR-302). While a computer that gives this device full access
has some, one line in `fg-3` says how many: above the folded sections while there is free room, else
after the end of the list, and on the phone beside New thread. It has no colour and no icon, since nothing is
lost and nothing is urgent. Its arrival, another number and its end move nothing. The dialog it opens is
described in [computers.md](computers.md).

### Notifications

Desktop and browser notifications, and when they stay quiet, are in
[notifications.md](notifications.md). Phone alerts go through Connect and are in
[mobile-notifications.md](mobile-notifications.md).

---

## 4. Keyboard and command palette

### Global rules

- Every action reachable by pointer is reachable by keyboard. Focus is always visible: a 2 px `focus` ring at 2 px offset.
- Every command is a chord: `⌘` on macOS, `Ctrl` on Windows and Linux, plus one key, optionally with `⇧` or `⌥`. There are no single-key shortcuts and no `G`-sequences, so typing never runs a command. The one exception is `⌥↑` (edit the newest queued message), which acts only when the caret is at the very start of the composer, where the key has no other use.
- `⌘/` opens the shortcut sheet. Shortcuts are discoverable in tooltips and the palette; no hidden modes.
- A command that does not apply right now (approve with nothing pending, settle with no thread) leaves the key alone, so the browser or the focused editor still gets it. Code editors and the terminal handle their own chords first.
- A shortcut never reaches what lies behind an open dialog, sheet or menu, nor the thread under a new-thread draft. Over them work only the palette, the shortcut sheet, the theme, the appearance reset and Undo. From the palette, a shortcut that goes to another page or thread works too, and closes it.
- Every shortcut is remappable in Settings → Shortcuts (stored per device). A new binding must include `⌘`/`Ctrl` and may not collide with another command. The registry in `apps/ui/src/lib/keybindings.ts` is the default. A saved binding this version cannot read, because another tab runs a newer one, does nothing here and is kept through an edit or a reset of another command. **Reset all** clears it too.
- On the web build, browser-reserved combinations (`⌘N`, `⌘T`, `⌘W`, `Ctrl⇧N` in some browsers) cannot be intercepted; use the palette there.

### Shortcut map

The defaults in `apps/ui/src/lib/keybindings.ts`. The web app at `/app/` swaps a few for chords the
browser does not keep for itself (last column, macOS keys; Ctrl replaces ⌘ elsewhere). Settings →
Shortcuts and the ⌘/ sheet show the bindings in effect on this device.

| Action | macOS | Windows / Linux | Web app | Group |
|---|---|---|---|---|
| Search or run | `⌘K` | `Ctrl+K` |  | General |
| Keyboard shortcuts | `⌘/` | `Ctrl+/` |  | General |
| New thread | `⌘⇧N` | `Ctrl+Shift+N` | `⌘⇧⌥N` | General |
| Settings | `⌘,` | `Ctrl+,` |  | General |
| Toggle light and dark | `⌘⇧L` | `Ctrl+Shift+L` |  | General |
| Reset theme and custom CSS | `⌘⌥⇧0` | `Ctrl+Alt+Shift+0` |  | General |
| Go to threads | `⌘⇧H` | `Ctrl+Shift+H` |  | Navigate |
| Go to pull requests | `⌘⇧P` | `Ctrl+Shift+P` | `⌘⇧⌥P` | Navigate |
| Go to issues | `⌘⇧I` | `Ctrl+Shift+I` | `⌘⇧⌥X` | Navigate |
| Go to usage | `⌘⇧U` | `Ctrl+Shift+U` |  | Navigate |
| Go to MCP servers and skills | `⌘⇧M` | `Ctrl+Shift+M` |  | Navigate |
| Back (the page visited before) | `⌘⌥←` | `Ctrl+Alt+←` | `⌘⌥[` | Navigate |
| Forward | `⌘⌥→` | `Ctrl+Alt+→` | `⌘⌥]` | Navigate |
| Focus next area (sidebar, conversation, composer, right panel) | `⌘F6` | `Ctrl+F6` |  | Navigate |
| Focus previous area | `⌘F7` | `Ctrl+F7` |  | Navigate |
| Next thread | `⌘⌥↓` | `Ctrl+Alt+↓` |  | Navigate |
| Previous thread | `⌘⌥↑` | `Ctrl+Alt+↑` |  | Navigate |
| Focus the composer | `⌘L` | `Ctrl+L` | `⌘'` | Thread |
| Find in thread | `⌘F` | `Ctrl+F` | `⌘⇧F` | Thread |
| Thread permissions | `⌘⇧A` | `Ctrl+Shift+A` |  | Thread |
| Approve pending action | `⌘↵` | `Ctrl+Enter` |  | Thread |
| Deny pending action | `⌘⌫` | `Ctrl+Backspace` |  | Thread |
| Interrupt turn | `⌘.` | `Ctrl+.` |  | Thread |
| Previous message | `⌘[` | `Ctrl+[` |  | Thread |
| Next message | `⌘]` | `Ctrl+]` |  | Thread |
| Settle or un-settle thread | `⌘⇧S` | `Ctrl+Shift+S` |  | Thread |
| Snooze (first option), or wake | `⌘⌥S` | `Ctrl+Alt+S` |  | Thread |
| Pin or unpin thread | `⌘⌥P` | `Ctrl+Alt+P` |  | Thread |
| Share with guest | `⌘⌥G` | `Ctrl+Alt+G` |  | Thread |
| Undo the last thread action | `⌘Z` | `Ctrl+Z` |  | Thread |
| Attach files | `⌘U` | `Ctrl+U` | `⌘⇧'` | Thread |
| Dictate (start or stop; `Esc` discards) | `⌘⌥V` | `Ctrl+Alt+V` |  | Thread |
| Steer the oldest queued message | `⌘⇧↵` | `Ctrl+Shift+Enter` |  | Thread |
| Edit the newest queued message | `⌥↑` | `Alt+↑` |  | Thread |
| Stash or bring back the prompt | `⌘S` | `Ctrl+S` |  | Thread |
| Start the new thread and draft another | `⌘⌥↵` | `Ctrl+Alt+Enter` |  | Thread |
| Choose the model | `⌘⌥M` | `Ctrl+Alt+M` |  | Thread |
| Choose the reasoning effort | `⌘⇧E` | `Ctrl+Shift+E` |  | Thread |
| Choose the new thread's branch | `⌘⇧G` | `Ctrl+Shift+G` | `⌘⇧⌥G` | Thread |
| Switch between local and a new worktree | `⌘⇧X` | `Ctrl+Shift+X` |  | Thread |
| Choose the new thread's host | `⌘⇧⌥H` | `Ctrl+Shift+Alt+H` |  | Thread |
| Toggle sidebar | `⌘B` | `Ctrl+B` |  | Panels |
| Toggle right panel | `⌘⌥B` | `Ctrl+Alt+B` | `⌘⇧⌥B` | Panels |
| Switch thread and IDE | `⌘E` | `Ctrl+E` |  | Panels |
| Toggle terminal | <code>⌘`</code> | <code>Ctrl+`</code> | `⌘⇧.` | Panels |
| Focus terminal controls | `⌘⇧F6` | `Ctrl+Shift+F6` |  | Panels |
| Show changes | `⌘⇧D` | `Ctrl+Shift+D` |  | Panels |
| Show subagents | `⌘J` | `Ctrl+J` | `⌘\` | Panels |
| Find a file | `⌘P` | `Ctrl+P` |  | Panels |
| Maximize or restore the right panel (opens it if closed) | `⌘⌥E` | `Ctrl+Alt+E` |  | Panels |

A held shortcut runs its command once, except Next and Previous thread, Next and Previous turn, and moving focus between areas, which keep stepping.

Focus previous area is `F7` rather than `⇧F6` because `⌘⇧F6` already takes focus out of the
terminal.

### Working through threads like an inbox (ADR-110)

- **Send and go to next.** In a thread with no turn running, `⌘↵` (`Ctrl+Enter`) sends and opens
  the next thread in the sidebar's order; after the last thread it opens a new draft in the same
  project (or a new chat after a chat). When the send key is already `⌘↵` (Settings → **Enter inserts a new line**), add `⇧`. While a turn runs, `⌘↵` keeps its meaning: the opposite of `↵`
  (queue instead of steer, or steer instead of queue). On a phone the send stays on the thread, and
  so does whoever writes on before the message has gone.
- **Settle and go to next.** Settling the thread on screen, by the shortcut, the thread menu, the
  row's Settle action, a sweep or the palette, opens the next thread once the daemon has settled
  it. Next means the rows after it as the sidebar shows them, then the rows above it, skipping
  settled and snoozed threads; with nothing left it opens a new draft. If the computer refuses,
  rein goes back to the thread, unless you pressed a key or anything else meanwhile: then you stay,
  and the notice offers **Open thread**. A lost answer never takes you back.
  On a phone the settled thread stays on screen; it does not move on.
- **Return to a thread.** `⌘⌥R` (`Ctrl+Alt+R` on Windows and Linux) switches to the last
  thread you visited across connected computers. Press it again to switch back. The command
  palette puts your recent visits first, ahead of background activity.
- **Model defaults.** In **Settings → Threads → New threads**, choose a default model for the
  current computer. In a new thread's model picker, save a different model for a project.
  Rein tries the project choice first, then the computer choice, then an optional fallback.
  **Automatic** follows the harness. A manual selection wins for that draft. Defaults and the
  order of favorite models are saved on this device.
- **Find in thread.** `⌘F` in the conversation opens a find bar that searches every loaded
  message, plan and tool call, including rows scrolled out of view and folded tool output (the
  matching call opens while find is on it, even with tool calls hidden; close it, or its group, and
  it stays shut until you step to a match again). `↵` and `⇧↵` step through
  matches, as do `⌘G` and `⌘⇧G` from anywhere in the thread but a terminal, and `Esc` closes. The IDE's editor keeps its own `⌘F`. Where the webview cannot highlight
  (older WebKitGTK), the current match is selected instead. Opened from a search result, it reads
  back until the quoted message is there and stands on the quoted words. Until then, and when the
  message has been rewound away, no other match is chosen (ADR-325). Typing, `↵`, a rewind and
  another thread end that.
- **Copy and quote.** Every message has a Copy button (the Markdown source). Selecting text in a
  reply or plan offers **Quote in composer**, which adds it below the draft as a `>` quote with
  the caret after it, ready for your comment. On a phone, long-press to select and drag the
  handles; once they rest for a moment the action appears under the selection, clear of the
  system's own Copy menu above it, at thumb size (ADR-118). With a mouse it follows the selected
  words as the thread scrolls, and hides only while they are out of view. A selection may run
  through any number of turns: its rows stay on the page until it is gone. Copy on a code block
  stays in reach while a long block scrolls, and always shows on touch.
- **Share a reply.** On the phone apps, and in a browser on a phone or tablet, a finished turn's
  last reply has a Share button that opens the system share sheet with its Markdown source. The
  desktop app and desktop browsers keep Copy only.
- **Images.** A message's image opens full screen on a dark ground: pinch or double-tap to zoom,
  drag to look around a zoomed image, swipe sideways for the message's other images and swipe down
  to close. On a computer, a trackpad pinch or `Ctrl` + wheel zooms, double-click zooms, and the
  arrow buttons or `←`/`→` move between images; `Esc` closes. Download stays in the top bar.
- **The sidebar by keyboard.** `↑` and `↓` move between thread rows without opening them; `↵`
  or `⌘↵` opens one (on a focused row `⌘↵` opens it, never approving the open thread's
  request); `⇧F10` or the context-menu key opens its menu.

The picker chords follow T3 Code's `⌘⇧M/E/G/X/H` where rein has the chord free. `⌘⇧M` is already MCP servers and skills and `⌘⇧H` the threads list, so the model picker is `⌘⌥M` and the host picker `⌘⇧⌥H` (`⌘⌥H` hides other apps on macOS). Branch, workspace mode and host apply to the new-thread draft; elsewhere the key is left alone. T3's start in background is `⌘↵` in a draft; rein's `⌘↵` already sends and approves, so it adds `⌥`.

The desktop app quits with `⌘Q` (the macOS app menu) or `Ctrl+Q` (Windows and Linux, which have no app menu). Quit is not a rebindable command: it belongs to the app, not the view, and a command someone binds to `Ctrl+Q` wins over it. Closing the window never quits. While agents work on this computer, any quit asks first ("Quit rein?"): **Keep running** has the focus and puts the window where closing does, **Quit** stops them, `Esc` changes nothing, and the quit shortcut pressed again quits (holding it does not).

A shortcut's letter is the one the keyboard layout types, so `⌘V` is paste on Dvorak and `Ctrl+A` is select all on AZERTY; the same goes for punctuation without Shift or Option. The key's place on a US keyboard counts where the layout has no Latin letter (Cyrillic, Greek), where Shift or Option changes the character, and for digits (ADR-261). On macOS the window-capture shortcut goes by place, as the system registers it.

Keys that edit text rather than run commands: `↵` sends, `⇧↵` adds a line (with Settings → Chat → **Enter inserts a new line**, `↵` adds a line and `⌘↵` sends; an on-screen keyboard's `↵` always adds a line and the Send button sends, ADR-180), `↑` on the first line recalls an earlier prompt (`↓` walks forward and restores what you were typing), `@` opens the mention picker (files, threads, projects, models), `/` at the start of the box opens the command menu, `#` at the start of a word opens the pull request picker, `↑`/`↓` move inside a menu, `↵` or `Tab` inserts the highlighted row or runs the highlighted command, and `Esc` closes a menu or overlay (or leaves Settings). The new-thread draft is the same composer and takes the same keys ([composer.md](composer.md)). In the IDE, `⌘S` saves and `⌘⇧F` searches files. Another search there keeps the last matches on screen, dimmed and out of reach, until its first ones arrive.

### Command palette

⌘K opens one search over threads, hosts, files and commands. Results are grouped **This thread**
(approve, deny, changes, subagents, interrupt, switch harness, link a pull request, fork, pin,
settle, snooze, auto-settle behavior, copy the thread link), **View** (the project in the IDE, the
right panel, terminal and sidebar), **Threads** (search, recent threads, new thread in a project)
and **Navigate** (pull requests, MCP servers and skills, usage, memory, hosts, pair a device,
settings, reconnect). Every row shows its shortcut, and the footer names the hosts being searched.
One Escape closes it, even with a query typed, and focus returns to where it was. Typing searches every thread by title, branch, project, host and
model, and, on a daemon that reports `thread_search`, message text and linked pull requests;
`"exact phrase"` keeps words together, and accents on Latin letters are ignored. With ADR-314, straight and curly
apostrophes match each other, as do the two lowercase forms of Greek sigma. Excerpts keep
the original spelling. Message search
reads the newest messages first; when older ones remain, **Search older messages** continues.
While messages are still searched the palette says so rather than that nothing matches, and when
they could not all be read, **Search messages again** goes on from where it failed.
A message that **Edit from here** removed is never found (ADR-263).
Recent searches show while the box is empty (per device, until you sign out), and a message match opens the thread
with find on the matching words (ADR-110).

---

## 5. Key flows

Each feature page has its own flows: pairing in [mobile.md](mobile.md) and
[self-hosting.md](self-hosting.md), subagents in [subagents.md](subagents.md), MCP sharing in
[mcp.md](mcp.md), CLIProxyAPI in [cliproxyapi.md](cliproxyapi.md), worktrees in
[worktrees.md](worktrees.md). The two below cross several features.

### (a) Start a thread

**Goal:** go from “I have a task” to a running agent turn on a named host and harness in under 15 seconds, keyboard-first.

**Preconditions:** at least one reachable computer with at least one installed harness.

New thread works like T3 Code's: choose where, then type. Three keys from
anywhere to typing the first message: `⌘⇧N`, `Enter` (the most recent project
is highlighted, the current thread's project first), then the task.

```mermaid
flowchart TD
    A["New thread (⌘⇧N, sidebar, palette)"] --> C["New thread in…: projects, recent first"]
    P["A project's own New thread"] --> D
    C -- "a project" --> D["Draft in the main view"]
    C -- "No project" --> E["Chat draft: its own new folder"]
    C -- "Add project…" --> F["Add project dialog"] -- "project added" --> D
    D --> G["Composer: task, harness, model, effort, mode"]
    E --> G
    G --> H["Row under the composer: computer, Local or New worktree (git projects), From origin, permission"]
    H --> I["Start ⌘⏎"]
    I -- "remote unreachable" --> J["Stays in the draft: Try again / Start from local branch"]
    I --> K["Thread opens; draft closes"]
```

**Chooser** — a palette-style list (search, ↑↓, ↵, Esc). Rows show the project
name and its path; with projects on more than one host, the host too:

```
+---------------------------------------------------------------+
| Search projects…                                              |
+---------------------------------------------------------------+
| [folder-git] api            Current   ~/code/api              |
| [chat]       No project               A chat in its own folder|
| [folder-git] web                      ~/code/web              |
| [folder]     scratch                  ~/code/scratch          |
| [folder+]    Add project…  Open a folder or clone a repository|
+---------------------------------------------------------------+
| ↑↓ Move   ↵ Choose   Esc Close                                |
+---------------------------------------------------------------+
```

**Draft** — the main view, laid out like T3 Code's draft hero (ADR-139). The
header reads "‹project› / New thread". The heading asks "What should we build
in ‹project›?"; the project in it is the picker (a searchable list under it on
a desktop, the chooser on a phone), and "or start without a project" sits
under it. The composer's top sits 5rem above the middle of the view, with the
heading above it and notices below it, so neither moves it. The row under the
composer holds the computer, Local or New worktree, From origin and the
permission mode. The model control is one picker (harness logo, model,
reasoning level) that starts on what the harness reports as its defaults; an
untouched draft sends neither, so the harness's own configuration decides:

```
+-- api / New thread -------------------------------------- [x] --+
|                                                                 |
|              What should we build in api?                       |
|                 or start without a project                      |
|  +-----------------------------------------------------------+  |
|  | Ask anything. @ files and hosts, / commands               |  |
|  |                                                           |  |
|  | [clip] [@] [wand]          [(C) Opus 5.5 · High v] [mic] (^)|
|  +-----------------------------------------------------------+  |
|   [atlas v] | [Local v]                  From origin [on] [mode]|
+-----------------------------------------------------------------+
```

When the heading does not fit on one line (or the window is under 1024 px), it
stacks: "What should we build?" over the project. A chat reads "What should we
work on?" over a **No project** picker. In a narrow box the composer's
trailing controls (the stash, the model, the mic and Start) move together to a
second row on the right; Start never shrinks, and the stash keeps only its
icon. While a start runs, the desktop composer slides to the bottom of the
view, where the thread's composer will be.

On a phone the nav bar's back button names the screen under the draft:
"‹ Inbox" over the inbox, "‹ Back" over a thread. The heading sits a third of
the way down the free space with "on ‹machine› ›" under it (a monitor icon, as
on T3's phone app). Local or New worktree sits over the composer at the
bottom, as one tap that switches between them (its icon and the mode, no
menu; it is named by the word it shows, and it and its chords are locked
while a start runs). The box asks "Ask anything" and attaches with a plus. Like T3's, the
draft measures the room the heading has between the nav bar and the dock (the
keyboard, files and a long prompt all take from it): when the heading, its
row and its padding would not fit, it goes compact (no heading; the project
and machine sit over the composer) and it comes back only with room to spare,
so the two never alternate. The first paint guesses from the window (440 px
or less is compact). Everything over the box (notices, the project and
machine when compact, where the agent works, attached files and reference
chips) scrolls in one area that takes what the box and its controls row
leave; those never shrink, so Start is never covered. When a start from
origin is refused, its Retry and Start from local branch scroll into view.
A long project name is shortened inside the heading's sentence, with the "…"
right against the words after it (its full name in a tooltip). A refused
start's actions scroll into view on the desktop too, without taking the
cursor out of the box. The phone's model and permission row, when wider than
the screen, fades at its trailing edge to show it scrolls sideways.

On a phone the chooser and the draft are full screen, and the composer's
controls are one row that scrolls sideways so Start stays in reach.

**Rules**

- New thread asks where first. A project's own New thread action (its sidebar row, or the composer's New thread command inside a thread) skips the chooser. "No project" starts a chat: the daemon gives it its own new, empty folder in the `chats` folder of the rein-managed folder (`~/rein/chats/<slug>` by default; it follows Settings → Cloned repositories, and chats already started keep their folders). Chats have no worktree or branch and sit together in the sidebar's and the phone inbox's **Chats** group. "Add project…" opens Add project and continues into the new thread in the project that add made, once Add project closes: the folder it opened or created, or the clone that finished while Add project still showed it. A project another device adds meanwhile is never opened. A clone sent to the background ends the wait: it does not open a draft when it finishes later, and its completion notification offers **Start a thread** instead. A worktree start waits for the host's fetch (up to five minutes); if even that runs out, the start is not reported as failed: the draft stays busy, a notification says it is still starting, and the thread opens when the host announces it, so starting again never makes a second worktree.
- Add project lists numbered folders in numeric order before limiting the list to 500.
  A slow link or Git badge may appear only on a later visit. A folder whose name ends
  in whitespace cannot be registered because the app could confuse it with its sibling.
- Add project opens a folder path exactly as typed, spaces at its ends included; an empty field opens the home folder. The button waits while the folder is being read, and stays off when it could not be. A folder's answer never replaces a path typed since.
- The empty inbox is a way into this flow, not a second composer: its four most recent projects open the draft there in one click, then **No project**, **Add project…**, and **New thread…** (`⌘⇧N`, the full chooser).
- The draft's composer footer has the same compact controls as a thread's composer: harness (detected harnesses, then configured ACP agents), model (grouped under the harness, with search and "Use “…”" for an id the list lacks), thinking level with the fast tier, and permission mode.
- The draft's box is the thread's composer (ADR-119, [composer.md](composer.md#the-new-thread-draft)), with **Start in background** (`⌘⌥↵`) to start a thread and draft the next one.
- The permission mode starts on this device's default for new threads (Settings → Threads → New threads), and the draft shows which mode it is.
- Worktree: **Local** (the project's own checkout) by default; **New worktree** is offered for a registered git project and names its branch `rein/<slug>` unless one is typed. **From origin** (on by default, remembered per device) fetches the remote's default branch first and starts the new branch there, as T3 Code's `startFromOrigin`; a local thread never fetches, as in T3. When the remote is missing or unreachable, nothing is created and the draft offers **Start from local branch**.
- Attachments: paste, drop, or `⌘U`; images get thumbnails, text over 32 KiB becomes a text-file attachment, and every attachment shows a size. A failed upload keeps the draft and shows a retry per file.
- Starting is idempotent per draft: double-Enter does not create two threads.
- The Task box keeps an unsent draft per computer, host and folder on this device (a chat has one slot per host; two computers whose hosts share a name never share a draft, ADR-323), so leaving the draft and coming back does not lose what you typed; choosing another project shows that project's own text, and the old project's text stays saved there. Its attachments are kept the same way, per host and folder: leaving the draft keeps them, a reload brings them back, and only Start (which takes out just the files it sent, checked with the daemon as Start is pressed) or removing them clears them (ADR-075). The box stays disabled with a quiet “Connecting…” until a host is known, so text is never typed into a slot that does not exist yet. Start sends exactly what is on screen to the folder on screen, and clears only the draft the text came from.

### (b) Resume after a usage limit

**Goal:** turn a hard stop into a scheduled, cancellable, visible state, and never let a limited
thread pass as finished. Account limits and the Usage page are in [metering.md](metering.md);
the per-machine policy is Settings → Auto-resume.

**Rules**

- **A scheduled limit waits in Active, not Working** (T3's predicate: a rate-limited thread is not working). The state word says the thread is limited; the countdown is text, never implied by the animation. A cancelled or unknown-reset limit is Active with `Needs you`, because a decision is required.
- **The server owns the clock.** The client renders `resetAt` with a measured offset and updates the countdown at most once every 30 s (once a minute is enough); it never runs a local timer that can drift while the phone sleeps.
- **Auto-resume is explicit and off-by-default only where the host says so.** The thread and the resume card both state whether it is on. Toggling it is a real action with immediate feedback.
- **Resume now may fail.** If the window has not reset, the thread stays Limited and the copy names the next reset; it does not silently retry in a loop.
- **Failover is opt-in.** **Fail over…** offers only models the machine can actually route to, and says so when there is none; trying a failover model on an automatic resume is a switch in Settings → Auto-resume.
- **Cancel is reversible.** Cancel leaves the thread in Active (`Needs you`); `Resume now` re-arms it. There is no state where the user has to delete and recreate the thread.
- **Unknown reset is honest.** If the provider does not return a reset time, show `Reset time unknown`, do not arm auto-resume, and leave the thread in Active with a `Resume now` action and a link to the provider’s usage page.
- **App-closed resume works.** The daemon resumes even if every client is closed; on return the thread is Working or Active with a timeline entry (“Resumed automatically at 14:32”).
- **One retry after a reset.** If the automatic resume fails (credential expired, model removed), rein retries once, then returns to Active with the actual reason and a `Retry` action. It never leaves a thread “Working” forever with no timer.

### (c) Continue after a restart (ADR-117)

**Goal:** an update, a crash or a reboot pauses work instead of ending it, like T3 Code's
**Continue threads after restarts**.

**Rules**

- **On by default, per machine and per thread.** Settings → Threads → Restarts holds the switch; a
  thread opts out from its menu (**Continue after restarts**).
- **It continues on its own only when that is safe:** the agent resumes its own conversation, nothing
  waited on the person, no usage limit holds the thread, it is not snoozed or settled, and fewer than
  four restarts in a row cut the same work short. The continuation is a short message from rein in
  the transcript, never a repeat of the person's prompt.
- **A question can still be answered.** When the interrupted turn was waiting
  for its agent's own question, the card keeps this device's choices and notes.
  **Send answer** starts a new message with the questions and answers. **Dismiss**
  leaves Continue available. A new turn retires the card on every device.
  Permission requests, secret requests and questions from child agents stay closed.
- **Otherwise it waits for Continue.** A strip above the composer says rein restarted while the turn
  ran, with **Continue**. For an agent that cannot resume, it says Continue sends the thread so far.
- **Once.** Whoever continues first (rein, any device) wins; every other ask answers with that
  continuation. A message the person sends instead clears it. Editing away the interrupted turn
  clears Continue too. A side question cannot retry from a turn that an edit removed.
- **Queued messages wait for the continuation,** then run in order.
- **Updates say turns pause.** Remote updates and **Restart to update** say the running turns pause
  and continue, instead of asking to stop them, when the machine continues them.

---

## 6. Settings that shape the frame

- **Shortcuts:** the full map, searchable, with reset-to-default and conflict warnings on rebind.
- **Notifications:** per-device switches for approvals and questions, finished and failed turns,
  and host offline; see [notifications.md](notifications.md).
- **General:** Open at login reads the OS login item back, so the switch shows the real state; while that read is in flight no switch is drawn, and a desktop build that answers with a missing autostart plugin or command hides the row rather than offering a switch that cannot work. A capability denial from an installed plugin keeps the row and shows the error, because the setting exists and failed. Closing the window never quits rein: the daemon and running threads keep going. With Keep running in tray on, the close button hides the window to the tray (the Open rein / Quit tray icon); otherwise it hides the window to the Dock on macOS and minimizes it on Windows and Linux, and the row says which. A Linux window manager that cannot minimize gets the window hidden to the tray when a tray icon exists; without one the window stays open, and the row says Quit rein closes it. Launching rein again shows and focuses the window (and a macOS dock click does the same), because a Linux AppIndicator can exist without a tray host ever showing it. Keep running in tray is disabled with an explanation when the tray icon could not be created, because hiding the only window would leave no way back; the window is minimized instead. Quit rein (a button, the tray menu, the macOS app menu's ⌘Q, Ctrl+Q on Windows and Linux) is the one way to stop rein. These rows are desktop-only; the browser and phone hide them.

The composer's controls, mentions, commands and queue are in [composer.md](composer.md).

---

## 7. Empty, loading, error and offline states

Rules for every screen:

- **Loading is shaped like the result.** Skeletons mirror the real layout (row heights, pane widths, chart boxes); no centered spinner, no bouncing dots in content. A skeleton has an accessible name (“Loading threads”) and `aria-busy`.
- **Empty states teach and offer exactly one next action.** They state what would appear here and why, then a button plus the shortcut. They never say “Nothing here”.
- **Errors are inline where the action failed**, and persistent errors that block a decision use the card above the composer. A lost connection uses the floating notice (below). In a thread, a computer that can't be reached and a stale transcript are said over the composer, where a reader further up sees nothing move, and the sidebar's own notice sits under its list. Never a toast for an error that needs action.
- **Offline is not an error.** It is a neutral state: what still works, what is stale, and how to reconnect. Actions either queue (with a count) or are disabled with the reason; never optimistically pretend a write succeeded.
- **While a computer is online, a thread action shows at the press** (ADR-296). Settle, un-settle, pin, unpin, snooze, wake, rename, archive, restore, a group change and the cleared unread mark show before the computer answers. If it refuses, the thread goes back to how it was, with the action's error notice. If the computer meanwhile says something newer about the same thing, that wins. Nothing shows early on a computer that is not online, nor for a settle, archive or snooze it may refuse: a thread whose agent works, waits for you, has a message queued or is about to start stays put until the answer. A thread that newly needs you shows again at once, even while a snooze of it is on its way. What you press on one thread reaches its computer in the order you pressed it.
- **A permission mode never looks in force before the computer has said so** (ADR-319). It decides what an agent may do without asking, so it is not one of the actions above. A mode picked in a thread shows at once as on its way. The control keeps its width and the real mode's name: the busy mark takes the place of its icon, and a dashed line, which needs no motion, goes round it. Its tip and its name for a screen reader add "Changing to Plan…". The menu, on a phone too, names the picked mode after an arrow and rounds it with the same dashed line, and the check stays on the real one until the thread itself has the new one. A refusal takes the mark away and says why. Picking the real mode again takes the change back. A turn that runs already can keep the mode it began in (ADR-322). Until it ends the control names that turn's mode, with the dashed line, and its tip and menu say "Approval required from the next turn". The computer says which mode the turn has, so every device shows it, also after a reload (ADR-325). An older computer does not: there the control names the mode the turn may still have, and the looser one where rein does not know when a harness takes a mode up. When rein was disconnected while a turn ran from an older computer and missed a part of it, the control says "Maybe Full access" until that turn ends, and its tip says why. A message sent right after the pick goes out right after it and does not wait for its answer. The computer handles the two in that order, so a turn the message starts runs in the new mode, or in the old one if the change was refused. If the connection drops in between, the message is sent again but the change of mode never is: a notice says that it may not have arrived, and the control shows the mode the thread has.
- **Cached data is labeled.** “Showing cached … from 12:04” appears wherever stale data is visible, with a refresh action.
- **A partial failure says what is missing.** “3 of 4 hosts answered” is better than a blank screen.

**Terminals shared by several viewers.** A desktop and a phone attached to one terminal look the
same on both, and both can type. Only one viewer answers the terminal's automatic device, cursor and
colour reports, so a shell or TUI receives each answer once instead of one per viewer. Closing a
terminal gives jobs time to clean up on Unix, then ends the managed process tree.
`nohup` and `setsid` do not exempt a process from the workload budget. On hosts using
sampling, a process that detaches before observation can survive. Leaving the
thread or closing the app leaves the terminal running, and it is there again when you
come back (ADR-258, see [terminal.md](terminal.md)).

**Terminals across a reconnect.** When the connection drops, an open terminal keeps its screen
and shows a quiet "Reconnecting" line under it; typing is paused. When a new connection is up, the
view attaches to the same terminal again with its current size and redraws from the computer's
screen, so nothing typed in the meantime goes to a dead viewer. A terminal that ended while the
view was away is shown as closed and is never replaced by a new shell. A secure session that kept
its connection (degraded, then back) only clears the line. Input goes out in order, a paste in
pieces of at most 32 KiB on character boundaries; when the connection refuses input, a toast says
what was not sent, and a bracketed paste cut short is closed with its end marker before anything
else is sent.

### Why the connection is down (ADR-092)

The client names every failure the way T3 Code's connection model does: a **reason**, whether rein
keeps trying on its own (**transient**) or needs the person (**blocked**), and the **hop** where
the link stopped: this device → rein-connect → the computer (a direct route has no middle hop).
The desktop's floating notice (called the banner below) and the phone's line under Inbox read the same model and say the same words.

| Reason | Kind | Headline | Action |
|---|---|---|---|
| `network` | transient | “This device is offline · showing threads from 12:04” | none; shows at once on the desktop, after 10 s on the phone |
| `relay_unavailable` | transient | “Can't reach rein-connect” | Retry now |
| `relay_restarting` | transient | “Reconnecting to **atlas**” (rein-connect closed with 1012) | Retry now |
| `host_offline` | transient | “**atlas** is offline · since 14:02” (the time only when rein-connect says it) | Retry now |
| `host_unreachable` | transient | “Can't reach **atlas**” | Retry now |
| `approval_pending` | transient | “Waiting for **atlas** to let this device in” | Retry now |
| `signed_out` | blocked | “Sign in again to reach **atlas**” | Sign in (Settings → Account) |
| `auth_expired` | blocked | “**atlas** no longer accepts this device · its threads are hidden here” (a computer in the background says it after the thread list, with **n unsent** for what was written for it: replies, drafts, stashed prompts, answers, edits of queued messages, side chats and forms, and work in the IDE. A computer that left the account, or whose pairing was replaced, stands there only for such words, also with no computer connected. So does text an older version kept by a host's name, until its thread or a new thread in its folder is opened; ADR-297, ADR-321, ADR-323) | Open settings (Hosts & devices) |
| `host_disabled` | blocked | “**atlas** is switched off” | Open settings |
| `unsupported_version` | blocked | “**atlas** runs a rein version this app can't use” | Retry now (after updating) |

The open thread waits before it says anything too (ADR-297). For the first 3 s of a drop, the live
line, Stop, the composer, the approval buttons and Usage stay as they are: a Stop, a steer or an answer
pressed meanwhile is held until the link is back, and names the turn or question it is for. A thread that
only waits has no turn to name, so its Stop goes at once. A steer whose turn is over by then is not sent:
it stays in the thread as Not sent, with Retry. The 3 s start
over when the page is shown again, so coming back to the phone does not flash a paused thread. A client
that stopped retrying shows at once.

Connecting is loading, not a failure, so it never uses the banner. While rein reconnects on its own a
blip shows nothing; after 3 s a loading toast says "Reconnecting to **atlas**", on the desktop and the
phone. If that has not worked after 10 s, the desktop banner names the problem. A blocked problem or
a client that stopped retrying shows at once, and so does this device being offline on the desktop; the
phone shows no loading toast for that and says it in the 10 s toast, without Retry now. On the phone only a
problem that needs the person (a blocked reason, approval pending, or a client that stopped
retrying) shows as a line; while rein is still retrying it shows the loading toast, then a "Can't reconnect
to **atlas**" toast with Retry now after 10 s, cleared when the link is back (ADR-160). **Details** opens the
steps that fix it, the hops with where it stopped (“This device ✓ › rein-connect ✓ › atlas ✕”), and
the facts (reason, last error, attempts, next retry, down since, route, app version) with **Copy
details**. While a rein-connect computer is unreachable the app re-reads its presence every 15 s, and
a presence push saying it is back retries at once.

**Recovery.** The first retry starts about 25 ms after a drop (how long the connect then takes depends
on the network), then the jittered backoff (capped at 8 s for a remote computer, 3 s for the desktop's
own daemon). A link that drops within 30 s of its handshake keeps its backoff, so a
flapping link slows down. The app coming to the foreground, the window gaining focus, the network
returning and the phone app resuming all reset the backoff and retry at once; on a socket the
client still believes is open they send one cheap request with a 3 s deadline instead, asking the
transport to re-dial its paths first on a network change (including a handoff the browser reports
only as a new `type` on `navigator.connection`) or resume. A `navigator.connection` change that only
brings new speed estimates leaves a dial alone and at most probes an established session. With nothing received for
10 s the client asks the same; 15 s with nothing at all and it asks the transport to re-dial,
then replaces the connection if that does not answer within 3 s. A liveness check that runs far
later than planned means the device slept, so it probes rather than dropping. While the transport
reports `degraded` it is re-dialing inside its resume grace, so the client shows Reconnecting and
leaves it alone. Any frame that arrives after a probe went out proves the link, so a
slow answer never closes a working connection. A rein-connect restart (close 1012) retries after
0–3 s without growing the backoff. A sign-out with no other path stops retrying until this device
signs in again or the person presses Retry. A computer that refuses this device is asked again by
itself, at most every 10 minutes while the app is in view (ADR-297). **Retry now** keeps showing the problem, with
"retrying", until the attempt succeeds. A failure seen now (rein-connect not answering) wins over
presence read earlier, and a hop known only from stale evidence shows as not checked. Beside the
thread list, a blocked reason shows in the banner and the sidebar's generic notice stands down. While the
threads on screen come from this device's cache and no live daemon has reconciled them (ADR-094),
the loading toast says "Showing saved threads from 13:58" under "Connecting to **atlas**" when a first
connect takes over 3 s, and the banner adds "· showing saved threads from 13:58" after a problem's
headline, in place of the last sync time. Pages that show no threads (Settings, Usage, Pull
requests) leave threads out of both.

---

## 8. Error-copy rules

### The formula

**What happened (named object) → what it means for the work → one next action.**

- Two sentences maximum in the primary message. Put the technical detail behind `Details`, never in the headline.
- Name the object: host, thread, harness, server, device, PR. “It failed” is not an error message.
- Say whether work is still running. The user’s first question is “did I lose anything?”
- One primary action. A secondary action may be `Details` or an alternative route; never three equal buttons.
- Preserve the user’s input on failure. Retrying must be idempotent.
- Use sentence case and a period. No exclamation marks, no “please”, no “sorry”, no “oops”.

### Good and bad

| Situation | Bad | Good |
|---|---|---|
| Host unreachable | “Failed to fetch.” | “Can’t reach **atlas**. It may be asleep or off the tailnet. The last update was 2 minutes ago.” [`Reconnect`] |
| Relay down | “Network error.” | “The relay is unreachable. Direct connections on your tailnet still work.” [`Use Tailscale`] |
| Approval failed | “Action failed.” | “Couldn’t send **Approve** to atlas. The approval is still pending.” [`Retry`] |
| Limit hit | “Rate limited.” | “Claude Code hit its usage limit on atlas. It resumes at 14:32 (2h 10m).” [`Resume now`] [`Cancel`] |
| MCP conflict | “Conflict.” | “**orion** already has a server named **playwright**. Rename this server or replace the existing one.” |
| Unsupported MCP | “Unsupported.” | “Codex on orion can’t receive HTTP MCP servers. Use the stdio bridge or pick another harness.” |
| Pairing expired | “Invalid token.” | “This pairing link expired. Generate a new one on **atlas**.” |
| Missing secret | “Auth error.” | “The credential for **linear** isn’t stored on **orion**. Add it there to enable this target.” |
| Offline write | “You are offline.” | The reply stays in the thread as *Waiting for connection* and sends when **atlas** reconnects; after two minutes it is *Not sent*, words kept, with Retry. It only ever goes to the computer it was written for (ADR-321). |
| Permission | “Forbidden.” | “You can view this thread but not approve. Ask the owner of **atlas** for approval access.” |
| File moved | “404.” | “Couldn’t open `src/auth/session.ts`. It may have moved or been deleted.” [`Reveal in tree`] |
| Model missing | “Invalid model.” | “**sonnet-5.5** isn’t available on **atlas**. Pick another model or refresh the list.” |
| Partial search | “Some results failed.” | “Search is partial: **orion** didn’t answer. Results from **atlas** are shown.” |

### Banned phrases

- “Something went wrong.” / “An error occurred.” / “Unknown error.” / “Oops.”
- “Failed to fetch.” / “Request failed.” / “Invalid input.” as the whole message.
- “Please try again later.” with no object and no action.
- “You entered…” blame framing. Describe the value and the constraint instead.
- “Contact your administrator.” when the user *is* the administrator.
- Anything that echoes a secret, token, key, full credential or raw upstream body containing one.

### Destructive confirmations

Name the consequence and the count; never “Are you sure?”.

- One that asks in place, without a dialog, uses `useTwoStep` (`components/common/twoStep.tsx`, ADR-266): the
  second press counts only after a pause, and a `TwoStepNote` says what it does.
- Revoke: “Revoke **Pixel 9**? It loses access to 3 hosts immediately. Running turns continue on the hosts.”
- Settle needs no confirmation: it is undoable for five seconds (“Settled 1 thread · Undo”), and the daemon refuses it with a reason while a turn runs or an approval waits.
- Delete MCP: “Delete **playwright**? It stops on 5 targets. Running sessions keep the server until they end.”
- Interrupt: “Interrupt the running turn on **atlas**? The current tool process group is stopped; the transcript is kept.”

### Details panel

Every error can expand to: correlation ID, time, object IDs (host/thread/server), attempted route, HTTP status if any, and `Copy diagnostics` (redacted). The details panel is never the only place the plain-language cause appears.

---

## 9. Accessibility and motion behaviour

- **Landmarks and skip links.** Sidebar = `navigation` with `aria-label` (“Threads”), main area = `main`, right panel = `complementary`. A skip link goes to the composer; another goes to the approval card when one exists.
- **Focus stays where the person left it.** When a button goes busy, or away after it was used, the focus waits at the place it was in: `Tab` goes on from there, `Esc` still closes the dialog, and `Enter` does nothing. A field or a switch that was only busy gets the focus back. One watcher does this for the whole app (`keepFocus` in `lib/focus.ts`), and never against a focus or a press the person made since (ADR-299).
- **rein never puts the focus on an answer.** No code moves the focus to a button that approves, denies, sends, merges, deletes or reverts: the element may by then belong to another request. Key a request's card by the request, open a dialog or sheet on a field, on Cancel or on itself, and use `focusPlace` where a control goes away. `Esc` on a notification folds the notifications and does nothing else.
- **Focus management.** On a desktop with a mouse or trackpad, opening a thread puts the caret in its composer, after any draft, and a side chat's field takes it when the side chat opens and after its question is asked. Typing a character while focus is nowhere (or on a button in the thread that was only clicked) goes to the composer too. When the window gets the focus back and a button that was only clicked still has it, anywhere in the window, the composer takes it, so typing and pasting go on there; a row of the thread list, which the arrow keys use, keeps it. So does the composer when a click on a button closed the right panel (ADR-319). Both follow the rules for opening a thread, and give way to selected text and picked rows too. Focus is never taken from a field, a terminal, a dialog, a menu or an approval, nor from a control reached with the keyboard; arrow keys move through the thread list without opening anything, and `↵` opens the row. A thread that waits for an answer, and one nobody opened (a restart, a link that waited for its computer), leave focus where it is. `⌘↵` and `⌘⌫` answer an approval only while the focus is in no text field, not even an empty one (ADR-310): there the same keys send and delete words. They act on the approval whose card is on screen and waits for an answer, never on one being answered, and never while a draft, a dialog, a sheet, a menu, the composer's suggestions or the find bar lies over the thread, nor from any control that could have a use for them: only from the page itself, the card, a tab, or what merely unfolds in the transcript. What the card asks has to be readable where it is, with nothing over it; otherwise its own buttons remain. A command or plan longer than its box has a shaded lower edge while more of it is below, and approving it by key or from the palette needs all of it to have been scrolled into view, and a plan with a table too wide for the card needs its button; denying does not. The palette's Approve and Deny are for the request whose card was on screen, with nothing over it, when the palette was asked for, and go once that one is settled. A press on an answer counts for the request it began on: when another takes its place under the finger, nothing is answered and a notice says so (ADR-322). A double click is one answer, too: its second press never answers the request that came up in the same place. The same goes for Send, Save and Stop, which share a spot in the composer, for a workflow's question, and for the review of a project's `rein.json`, whose commands can change while it is open. If an approval arrives while the caret is in the composer only because rein put it there, and nothing was typed or clicked since, rein takes its focus back and the shortcuts work at once. Whoever clicked into the box or typed keeps the caret, and presses `Esc` or clicks the card first. A plan's feedback and a question's answer keep their own `↵`. On a phone the dock shows only a summary, so an approval is answered in its sheet. A send, a stash or a pick from the menu runs once per press, however long the key is held. On a phone or tablet nothing takes focus by itself, since that would open the keyboard. Opening a dialog traps focus and returns it to the trigger; closing a sheet returns focus to the row. Closing the right panel while it holds the focus returns it to where it was before it entered the panel, or to the message box when that is gone or was a button, and no approval waits. Closing Find does the same: what gives the focus back without knowing to what never gives it to a button, since that may be Approve (ADR-322). And `Enter` or `Space` held down presses only what it was pressed on: when the focus moves meanwhile, as when a dialog closes, the key does nothing until it is pressed again. Opening a file from the panel, a message or a diff focuses the editor once the file is there, unless the person moved on meanwhile. Neither of these two happens on a touch screen, where it would raise the keyboard. Approvals take focus only when the user navigates to them, never by stealing focus mid-typing.
- **Live regions.** Turn state changes (“Claude Code is waiting for approval on atlas”), section count changes and connection loss use `role="status"` / `aria-live="polite"`. Only a lost connection mid-write may use `assertive`. Never announce streaming tokens. A shared tool's request is read out when its card shows it, so what is heard is what the buttons answer; the ones behind it follow in turn. The open thread has one region for what the agent does (`ThreadAnnouncer`, ADR-315): each reply once it is whole, the end of a turn, an approval, and the running step at most every 10 s. It reads the log, so it speaks also when the reader is further back; the stream itself is `aria-live="off"`. A counter that changes by itself, as Find's does under a reply, is not in a live region: only the person's own search or step is read out.
- **Orbs.** `role="img"`, `aria-label="Claude Code on atlas: working"`; the adjacent state word is the accessible source of truth, so a decorative orb can be `aria-hidden` when the word is already in the row. State changes update the word; the canvas itself is not focusable.
- **Blobatars.** `title` is always the human label (“atlas”, “Claude Code”, “Reproduce CI failure”). When a text label is adjacent, mark the avatar `aria-hidden` to avoid duplicate announcements. Never encode meaning only in the face.
- **Diffs.** Use table semantics: file header, hunk header, old/new line numbers, and a sign column with literal `+`/`−` text. Announce “3 files changed, 18 additions, 4 deletions” when a diff opens. Inline comments are reachable in reading order.
- **Terminal.** Provide xterm’s screen-reader mode and a “Terminal output” text alternative for the last screen; announce attach/detach/exit. The phone key bar uses labelled buttons (`Escape`, `Tab`, `Control`, `Arrow up`), not glyph-only.
- **Charts.** Every chart has a data-table alternative reachable by a “View as table” toggle; keyboard arrows move point by point; the summary is text (“tokens rose 12% over 7 days”), not color.
- **Keyboard.** Every flow in §5 is completable without a pointer. No keyboard trap; `Esc` always closes the top overlay; the palette restores focus on close.
- **Touch.** 44×44 px minimum; 8 px spacing between adjacent destructive and primary actions; swipe actions always have a menu equivalent; sheets have a visible close/back.
- **Motion.** Three durations (120, 180, 200 ms) on one fast-start curve, exits shorter (ADR-102); transform/opacity only; interruptible; a surface and its scrim move together. Navigation and selection change at once: only popovers, dialogs and sheets move, to show where they came from. Reduced motion cuts transitions, freezes orbs, static blobatars, and disables smooth scroll and skeleton shimmer. No information is motion-dependent.
- **Contrast.** Text pairs are AA (see DESIGN.md’s checked pairs). The focus ring and control borders meet ≥3:1 non-text contrast (the checked pairs are in DESIGN.md). Diff add/remove also carry signs; state badges carry words.
- **Zoom and reflow.** At 200% zoom the layout reflows to the next form factor (3-pane → 2-pane → 1-pane) rather than introducing horizontal scrolling. Code, terminal and diff may scroll horizontally; prose and forms may not.
- **Forms.** Visible labels, `aria-describedby` for help and error, `aria-invalid` on error, no placeholder-as-label. Secret fields are `type="password"` only when the user is entering a new value; stored secrets are never rendered.
- **Time limits.** No approval or question has a timeout. Pairing codes expire (5 minutes by default on a relay, `REIN_CONNECT_PAIRING_TTL_SECS`) with a visible countdown and a regenerate action. Session expiry re-authenticates without losing the draft.

---

## 10. Voice and content

- **Status vocabulary is fixed.** The sections are Pinned, Active, Working, Snoozed and Settled (T3's words); the row states are Done, Unread, Limited, Queued, Needs you, Offline, Host unreachable. A row whose agent was running when this device lost its computer says **Reconnecting** after three seconds, and **Last seen running** once the app gives up on it, because Running may be long over; it stays in its section, and a waiting approval keeps its own word. Do not substitute Archived, Finished, Pending, or Error. Section names are always capitalized as proper names; the orb’s state word is lowercase (`running`, `thinking`, `waiting for approval`) because it describes the turn.
- **Buttons are verb + object, sentence case.** “Start thread”, “Resume now”, “Cancel auto-resume”, “Hand to agent”, “Revoke device”. No “OK”, no “Submit”, no “Yes”.
- **No anthropomorphism beyond the harness’s real state.** “Claude Code is waiting for approval on atlas,” not “Claude is thinking hard and needs your help.” `thinking` is a state label, not a personality.
- **Numbers.** `18.4k tokens`, `$0.42`, `61 TPS`, `412 ms`, `2h 10m`, `3 files · +18 −4`. Tabular figures; unit after the number; no fake precision (`$0.42`, not `$0.4217`).
- **Time.** Local 24-hour time in the UI (`14:32`), relative for recency (`2 min ago`), absolute on hover or in the details. “Today” and “tomorrow” only when the local date makes them unambiguous.
- **Provenance.** Always “harness on host” (`Codex on orion`); for a subagent, add the parent (`child of Fix flaky auth`). Model names are mono and exact (`claude-sonnet-5-5`).
- **Secrets.** “Stored on atlas” / “Add on orion”. Never a masked value that looks copyable, never a “show” toggle, never in diagnostics.
- **Tone.** Calm, specific, brief. No hype, no encouragement, no exclamation marks, no emoji. A successful destructive action says what changed, not “Done!”.

---

## 11. Open decisions

These need a product call; nothing in the code decides them yet.

1. **Failover defaults.** Failover is opt-in; decide whether a host owner can define an ordered fallback list and whether automatic failover is ever on by default.
2. **Phone terminal policy.** Decide whether a host policy can make phone terminals read-only by default.
3. **Pricing source.** Cost is estimated from the built-in price table ([metering.md](metering.md)); decide whether rein should read prices from the provider instead.
4. **Phone file-edit scope.** Phones can edit files (with a key bar); decide whether writes need a separate per-device Files scope and whether "Open on desktop" should be the default for large edits.
5. **Settled visibility.** Settled pages its tail (Show more). If it becomes very large, decide whether the daemon pages it, as T3's server does.
