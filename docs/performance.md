# Performance budgets

rein should feel instant: a thread opens without a wait, streaming tokens cost the screen almost
nothing, and the phone's WebView starts quickly. This page lists what keeps it that way. Each item
is a test or a CI check that fails when a change makes it worse (ADR-114).

## What is measured

| Budget | Where | Fails when |
| --- | --- | --- |
| Folding a thread's journal | `apps/ui/src/lib/store/projection.perf.test.ts` | Folding 64,000 events (800 turns) one at a time takes over 1.5 s, or a streamed token changes any turn or item other than its own. |
| Streaming render | `apps/ui/src/components/thread/streamRenders.dom.test.tsx` | A token redraws the sidebar, another turn's message, an earlier reply or tool call of its own long turn, or anything for a thread that is not on screen; or an agent state change redraws a turn that is not running. |
| Typing and the composer | `apps/ui/src/components/thread/composerRenders.dom.test.tsx` | Typing 20 characters redraws the model and permission pickers or any turn of the stream, or 20 streamed tokens through `ThreadPane` redraw the composer (ADR-215). |
| Steady thread | `apps/ui/src/styles/streamSteady.sweep.test.ts` | In Chromium, the last words move when a reply ends, a sent message moves when it is confirmed, or a row overlaps the one below it in the frame it grows (ADR-295). |
| Blocks kept across visits | `apps/ui/src/components/thread/Markdown.kept.dom.test.tsx`, `apps/ui/src/lib/blockCache.test.tsx` | A finished reply mounted again is parsed again, or its page differs from a fresh one; the cache passes its budget. |
| Composer menu | `apps/ui/src/components/thread/ComposerMenu.test.tsx` | A move of the highlight redraws more than two rows, or a list of 500 draws more than 50 at first. |
| React Compiler coverage | `apps/ui/src/reactCompilerCoverage.test.ts` | The compiler bails out of a component in a covered file, skips one marked `"use memo"`, or a component or hook in a covered file has no directive (ADR-215). |
| Thread views released | `apps/ui/scripts/memory-retention.mjs` (`bun run --cwd apps/ui memory`, CI on the site's mock build) | After six demo threads are opened for eight rounds and a forced garbage collection, live DOM nodes grew by more than 1,500 or the JS heap by more than 4 MB (ADR-215). |
| Chunk import cycles | `chunkCycleGuardPlugin` in `apps/ui/vite.config.ts`, tested by `apps/ui/src/chunkCycles.test.ts` | The built chunks import each other in a cycle; `vite build` fails. |
| Shell around the pages | `apps/ui/src/components/shell/AppShell.renders.dom.test.tsx` | Another thread's summary changing, or opening the palette, draws the sidebar, the page, the thread or the right panel again from the root. |
| Sidebar rows | `apps/ui/src/components/inbox/ThreadRow.renders.dom.test.tsx` | Any thread row redraws for 20 tokens and 100 terminal chunks through the client or for another computer's stream, the sidebar redraws for that stream, or one thread's change, a selection change or half a minute passing redraws a row it does not concern. |
| Markdown while streaming | `apps/ui/src/lib/markdownBlocks.test.tsx` | Splitting a reply into blocks renders anything different from the whole reply, at any point of a stream; a split resumed from its checkpoint differs from a full one, character by character; a delta re-reads lines it already read; or a run of 50,000 `]` takes 5 s to parse. |
| Streaming reveal | `apps/ui/src/hooks/use-smooth-text.dom.test.tsx` | A streaming reply hands Markdown a new text more than 30 times a second on a 120 Hz display, or a big open block is typed out instead of shown as it arrives. |
| Layout shifts | `apps/ui/src/styles/layoutShift.sweep.test.ts` | In Chromium with classic scrollbars, a button, tab, row or heading moves by itself while a main route loads at desktop or phone width; or the thread header moves through a commit or an approval, anything moves when the link drops and returns, the Commit dialog's title, message or buttons move as it fills in, the pull request list moves when its skeleton gives way, or a list or centred content moves when a scrollbar appears (ADR-299, ADR-318). Routes not there yet are listed in the test as `MAY_STILL_SHIFT`. |
| First open of a screen | `apps/ui/src/components/shell/lazyPanes.dom.test.tsx` | A lazy screen is still on its skeleton 250 ms after it was asked for, with its code there after 20 ms. |
| Thinking orbs | `apps/ui/src/components/agent/AgentGlyph.orbs.dom.test.tsx` | An orb repaints more than 24 times a second, orbs use more than one timer or any animation frame, or one keeps painting while the page is hidden or with reduced motion. |
| Big code and text | `apps/ui/src/components/thread/Markdown.perf.dom.test.tsx`, `apps/ui/src/lib/theme/codeTheme.test.ts` | A code block past 1,500 lines or 200 KB is sent to Shiki, a long block is highlighted in one go or differently from one pass, or a huge or bracket-heavy streaming block is parsed as Markdown on every flush, or a finished one is not parsed. |
| Changes tab and long diffs | `apps/ui/src/components/panel/usePanelChanges.diffs.test.ts`, `FileDiff.test.tsx`, `apps/ui/src/features/ide/DiffView.test.tsx`, `SearchPanel.dom.test.tsx` | A change of agent state requests a list or a diff or empties the ones shown, a burst of tool calls reads the list more than once in two seconds, a file that did not move is read again, a file mounts over 2,000 lines unasked, a letter typed in a review comment draws any line, an arrow key draws more than two, or a letter typed in the editor draws the search results again (ADR-294). |
| Daemon write path | `crates/rein-daemon/src/threads/tests/write_path.rs` | A reply streamed as 10,000 chunks costs over 100 journal commits, 20 thread-row writes or 20 summaries, or the journaled text differs from what was streamed (ADR-124). |
| Idle threads on the tick | `write_path.rs` (`a_quiet_settled_thread_is_left_to_the_slow_lane`) | A settled thread that waits on nothing is re-checked on a tick between slow-lane passes. |
| Journal storage | `crates/rein-core/src/store/sqlite.rs`, `crates/rein-daemon/src/journal.rs` tests | The journal opens without write-ahead logging, an unchanged thread row is rewritten, a replaced summary below the horizon survives compaction, or the auto-resume check decodes finished schedules. A settled reply keeps more than its first streamed piece after compaction or rebuilds differently, or a tail-first read splits a turn, misses an event or returns one twice (ADR-229). |
| Journal upkeep | `crates/rein-daemon/src/journal/upkeep.rs`, `crates/rein-daemon/src/threads/tests/upkeep.rs`, `crates/rein-core/src/lifecycle/tests.rs` | A thread's restored state differs from a full replay of its lifecycle log, or a start reads more of the log than what follows the stored state. A finished tool call keeps more than its first and last row (or loses something only an older row held), a card at the end of a long thread costs more to find than in a short one, or a start after a crash reads a whole transcript (ADR-263). |
| Worktree listing git | `crates/rein-daemon/src/worktrees/tests.rs` (`a_burst_of_worktree_listings_runs_git_once`) | Ten concurrent listings run more git than one, a repeat with nothing changed runs any, or a workspace probe takes more than one git (ADR-125). |
| Git status reads | `crates/rein-daemon/src/git_actions/tests.rs` (`a_burst_of_status_requests_shares_its_git_reads`) | Ten concurrent status requests cost more than two reads, or a write right after a read is missed. |
| Restore git | `crates/rein-daemon/src/threads.rs` (`restoring_fifty_threads_runs_no_git`) | Restoring 50 threads over 5 checkouts runs any git. |
| Helper deadlines | `process_tree.rs`, `fs/git_diff.rs`, `worktrees/tests.rs`, `tests/daemon.rs` (`a_wedged_git_status_never_holds_the_file_tree`) | A git, `kill` or streaming listing outlives its deadline, or a folder listing waits on a stuck `git status`. |
| Background starts | `rein-harness` `versions.rs`, `rein-mcp` `upstream/mod.rs`, `account_limits/poller.rs` | A session start re-runs `--version` within a minute, a broken MCP server restarts more than 5 times on its own, or account limits are read with no client connected. |
| Hidden-window event queue | `apps/ui/src/lib/store/appStore.flush.test.ts` | A hidden window waits for an animation frame to fold live events, or its queue passes 512 events. |
| Unclaimed binary frames | `apps/ui/src/features/attachments/frames.test.ts` | Terminal output is held for no listener, or held frames pass 2,048 frames, 32 MB or 10 seconds per connection. |
| Saving a streaming thread | `apps/ui/src/lib/store/cache/threadCache.test.ts` | A save redacts more than the turns that changed, or its byte count differs from the saved JSON. |
| Saving the thread list | `threadCache.test.ts` (`saving a list`), `appStore.cache.test.ts` (`saving a live view`) | A list save encodes a summary that did not change, its byte count differs from the saved JSON, or the timed save writes a log whose turn is still running. |
| Per-update store work | `appStore.cache.test.ts` (`works the followed set out again…`), `features/notifications/tabTitle.test.ts` | A store update that leaves the logs alone works out the followed thread set again, or one that leaves the thread map alone recounts unread threads for the tab title. |
| Pull request files | `apps/ui/src/features/forge/PullRequestsPage.test.tsx` (`reads no patch again…`), `apps/ui/src/features/forge/discussion/discussion.test.tsx` (`a long diff`) | A change to an unrelated thread, or marking a file as viewed, parses a patch again, or a file of 10,000 lines mounts more than one page of them. |
| Fork lookup | `apps/ui/src/lib/fork.test.ts` | Finding the newest forkable turn reads each row more than a fixed number of times. |
| Secure transport tick | `apps/ui/src/lib/client/secure.test.ts` | A quiet connection ticks faster than every 250 ms (500 ms hidden), or traffic does not bring the 50 ms tick back. |
| Startup bundle | `apps/ui/scripts/bundle-report.mjs`, budget (524 KB gzip) and `forbiddenInStartup` module-ID / startup-i18n / per-screen namespace guards in `apps/ui/scripts/bundle-budget.json`; tested by `apps/ui/src/test/bundleReport.test.ts` | What `index.html` loads before the app draws passes the 524 KB gzip budget, a forbidden heavy module or lazy locale catalogue leaks into the static startup graph, a startup module references a non-startup i18n namespace, a lazy screen reads a namespace its loader does not await, or the report could not find the files it names. |
| Idle connection pings | `crates/rein-transport/tests/multipath.rs` (`an_idle_session_pings_its_active_path_only_when_silent_and_standbys_rarely`, `traffic_on_the_active_path_replaces_its_pings`) | An idle minute pings the active LAN path more than once per 500 ms of silence or a standby more than once per 3 s, or a busy path is pinged beyond its 3 s RTT refresh (ADR-127). |
| Idle connection wake-ups | `multipath.rs` (`a_caller_sleeping_until_the_next_deadline_wakes_rarely_when_idle`), `crates/rein-transport/src/server.rs` (`an_idle_path_sleeps_until_its_deadline_instead_of_ticking`) | A client driven by `next_deadline` wakes more than 200 times in an idle minute (a 25 ms tick is 2,400), or a daemon path task wakes more than twice in four idle seconds (it was 160). |
| Failover with slow pings | `multipath.rs` (`failover_driven_by_deadlines_alone_stays_under_two_seconds`) | A LAN path that goes silent fails over in 2 s or more, or the promoted standby is failed for having been quiet between its pings. |
| Release build profile | `crates/rein-transport/tests/release_speed.rs`, `packaging/scripts/stage-sidecar.sh`, `packaging/scripts/build-daemon-archives.sh` | `Cargo.toml` builds a third-party crate, or one the browser wasm contains, for size, or a daemon release is built with `CARGO_PROFILE_RELEASE_OPT_LEVEL` set. The speed itself is measured by hand, and has a floor only on x86-64 with AVX2: `CARGO_PROFILE_RELEASE_LTO=off cargo test --release -p rein-transport --test release_speed -- --ignored --nocapture`. |

Run the bundle report after a build:

```sh
bun run --cwd apps/ui build
bun run --cwd apps/ui bundle:check
```

For a build made under a sub-path, pass its base, as in
`node apps/ui/scripts/bundle-report.mjs <dist> --base /app/` (`./` for relative URLs). It prints
every startup file with its raw and gzip size. It fails when the entry script or any file
`index.html` names cannot be found, instead of passing with nothing measured. CI runs it after the UI build. When new
code has to load at startup, raise the budget in the same change and say why in the pull request;
otherwise load it lazily (see below).

## How the app stays fast

- **Stop and terminal input can pass slow reads.** The daemon handles file
  operations, folder browsing, forge reads, MCP tool discovery and older
  history pages outside the connection's command loop. Git actions and
  workspace searches wait for earlier saves in the same folder tree. Saves
  in separate workspaces can proceed independently. Older history arrives in pages
  even on the same computer. A folder can appear before Git reports which
  entries changed (ADR-301). The Files tab keeps the badge's place in every
  row, takes late badges only for the latest listing of their folder, and
  leaves the earlier ones up to 3 s while a folder is read again, so they do
  not blink.
- **Slow mounts have separate limits (ADR-314).** Editor reads and project browsing
  have a 15-second deadline, including the wait for earlier saves. Up to four workers
  check linked folders and four check Git badges, with 160 ms for each group. Clients
  that support progressive results can search the previous file list during a refresh.
  Comparison branch queries can page over one shared, case-folded snapshot.
- **Independent reads can overlap.** Git reads the index and working tree
  alongside branch information. A commit diff reads both blobs from one
  bounded stream and checks missing paths against the pinned tree. GitHub
  checks run against one head commit. A later GitHub read can share pending
  requests, but it refreshes completed reviews. MCP discovery starts up to four servers
  at once and assigns tool names in registry order.
- **Daily cleanup takes one preliminary inventory.** It compares project
  folders, schedules and all thread checkouts with the candidate worktrees.
  Removal repeats the checks under the folder lock and after moving the
  worktree aside.
- **The thread projection is copy-on-write.** Folding an event copies only the turn it touches, and
  a page of a replay folds into one draft, so a replay costs time proportional to its events, not
  events × turns. Turns an event did not touch keep their identity.
- **On slow links, the conversation on screen comes first.** At a measured round trip of 400 ms
  or more, the app skips speculative thread reads and drops subscriptions for unpinned threads
  read ahead but never opened. Relay and Tailscale connections also use this behavior when the
  browser reports data saver, a 3G or slower connection, or at most 1 Mbps of download bandwidth.
  Relay sessions also share recent evidence of a slow connection, such as a stalled dial.
  If the first page is short, older messages wait for the reader to scroll back or tap the
  button. After a reconnect, the app requests the visible conversation before other retained
  transcripts.
- **A long thread opens at its newest turns (ADR-229).** The client asks for the newest 20 turns,
  or 6 on a slow link, with `get_thread` and `tail_turns` when the daemon advertises `hello.thread_tail`.
  To find the cut, the daemon reads small event headers without parsing discarded tool
  output (ADR-300). Background upkeep fills these in for older journals. Until then the
  daemon reads missing headers from the stored events. It cuts where no turn was running,
  so each turn arrives whole, and says where older events end (`earlier`). A quiet line at the
  top of the thread reads the previous 20 turns when it scrolls into view. The store puts them
  in front of what is shown. So opening a thread costs what is on screen, not the thread's age.
  The newest turns always include any card still waiting for an
  answer. An older daemon sends the whole thread, as before.
- **The journal can serve reads during a write.** Recall, pull request links and discovery of
  replies ready for compaction use a separate reader on disk. Each compaction batch checks
  the cursor again on the writer before deleting any streamed pieces. A fork reads the
  retained replies, including late updates to earlier turns. An edit reads prompt order and
  earlier cuts and loads the selected message with its attachments. While an edit is waiting
  to reach the provider, forks start with the history still visible in rein.
- **A search far back takes few round trips.** Find reads older pages until its text turns up, and
  each page asks for twice as many turns as the last (20, 40, 80, then 160). On a slow link the pages
  stay at 20, so a changed query does not wait behind a long answer.
- **Rows redraw only when they change.** Each turn row is memoised and the store keeps the thread
  map's identity for events that only change a log, so a streamed token redraws its own turn and
  nothing else. Components read the fields they draw (`useApp((state) => state.threads)`, never the
  whole state); the inbox reads through `useInboxInput`.
  The client tracks the last incoming frame privately and publishes latency in whole milliseconds.
  The sidebar budget sends 20 text updates and 100 binary frames through the client.
- **The shell does not follow the thread list.** `AppShell` selects the one thread its panel and
  dialogs follow, its dialogs read their own open flags, and the sidebar, page, panel and thread it
  holds are memoised. So another thread's news, or opening the palette, draws no page.
- **A row's age ticks alone.** Rows take no clock. Each age and "wakes in" label reads one shared
  half-minute clock (`useClockText`) and draws again only when its own words change.
- **Rows out of sight are not laid out.** `.q-inbox .q-row` has `content-visibility: auto`, its
  contents at the height in `--q-row-h` inside the row's padding, and
  `styles/threadRowHeight.sweep.test.ts` compares rows that were never drawn with the same rows drawn. The rule is off while a row is dragged. Sort stamps and folded search fields are
  kept per summary, so one thread's news or one typed letter does not read every thread again.
- **Sidebar rows are memoised too.** A row takes its thread, host and computer by identity and opens
  or reads ahead by its own thread id, and a list's drag handlers are one stable object, so one
  thread's change redraws one row and a selection change redraws two. The inbox reads the merged
  rows (`mergedRows`), not `elsewhere`, so another computer streaming into its open threads does not
  redraw the sidebar at all.
- **Pull requests and Issues draw before they read (ADR-298).** Both pages keep a bounded copy of what they
  showed last, in memory and per computer, and read it again behind it. Workspace remotes are read four at a
  time, and a resumed connection reads nothing. In a pull request's Files tab each file is memoised, parses its
  patch only while unfolded and mounts 2,000 lines at a time. The page reads threads through a selector
  (`features/forge/prThreads.ts`), so an agent working elsewhere does not redraw it.
- **A pull request's comments, commits and files are always laid out (ADR-319).** They have no
  `content-visibility`: nobody knows their height before they are drawn, so a jump to a file and scrolling
  back up would pass guessed heights and move. A thread row has it because its height is known.
- **Saving costs what changed.** The saved list is sized from each summary's remembered size, so a
  save encodes only the summaries that changed and never the whole list. A thread whose turn is
  still running is saved when the turn ends, or when the app is put away, a computer switched or the
  connection rebuilt, not on every timed save.
- **A streaming reply parses only its open tail.** `splitMarkdownBlocks` cuts a reply at blank lines
  that close every block; finished blocks render once. It resumes from the last complete line it
  read, so a delta costs its new lines, not the whole reply. Code in the block still being written
  is highlighted once it stops changing, and highlighted code is kept (`highlightCache.ts`), so a
  row scrolled back into view is coloured at once.
  Syntax that ties distant blocks together (an HTML block, a link or footnote definition) keeps the
  whole reply in one piece; inside a fence it is only code and does not.
- **A finished block is parsed once per app run, not once per visit (ADR-295).** `lib/blockCache.ts`
  keeps the elements each finished block rendered to, up to 300,000 characters of source, least
  recently used first out, so going back to a thread or scrolling back does not parse again. What is
  kept is `react-markdown`'s own result, and only for blocks without math whose components are the
  shared sets in `Markdown.tsx`: a block's element depends on its text and nothing else, and
  components that need their thread read it from context.
- **A row that grows moves the rows below it in the same frame (ADR-295).** The stream's virtualizer
  writes positions and the column's height itself (`directDomUpdates`), without a render, and the end
  is pinned from its `onChange`. Do not set `top`, `transform` or `height` on `.q-vrow` or
  `.q-col-v`.
- **A long turn redraws only what changed.** Inside a turn, each reply, tool call and run of calls
  is memoised, so a flush into a 200-item agentic turn redraws the one item it touched. A turn
  gets the summary fields it draws, and only a running turn gets the agent's state, so a state
  change redraws that turn alone. A delta finds its message from the end of the turn.
- **The typing effect is paced, not tied to the display.** A streaming reply reveals at most 30
  times a second on any screen; an open block over 2 KB, or a burst over 4 KB, shows as it
  arrives, so it is parsed once per delta.
- **A running tool paints nothing.** Its highlight is a copy of the words behind a masked window, and
  only transforms change. `styles/toolRows.test.ts` fails if an endless animation in `quiet.css`
  changes anything the compositor cannot move by itself.
- **Typing measures nothing where the browser sizes the box.** The desktop's message box is as tall
  as its text through `field-sizing: content`. A browser without it, and the phone's two layouts,
  measure as before, with the box's room kept so the thread above does not scroll.
- **The composer's menu is drawn by the page.** Fifty rows at first, fifty more as the list or the
  highlight nears the end, and a move of the highlight redraws two rows.
- **Find folds what changed.** Its folded text is kept per item while the bar is open, so a flush of
  a running reply folds that reply and not the thread.
- **Thinking orbs share one clock.** Every orb on screen repaints from one 24 fps timer using
  `thinking-orbs/engine`, which stops while no orb is visible or the page is hidden; reduced
  motion and a paused orb draw one still frame.
- **Big input stays cheap.** A code block over 1,500 lines or 200 KB is shown plain with its
  language; one over 300 lines is highlighted 300 lines at a time in idle moments, carrying the
  grammar's state between batches. A block over 200 KB, or a block still streaming that is over
  32 KB or has more than 4,000 brackets outside code fences and code spans, is not parsed: its
  prose shows as text and its fences as code wells with their language. A finished block is
  parsed once whatever its brackets. `micromark-extension-gfm-footnote` is patched (`patches/`,
  which every `bun install` needs, the site image included) so a long run of `]` parses in linear
  time.
- **The thread view is compiled (ADR-215).** `ThreadPane`, `ThreadHeader`, `Composer` and
  `ThreadControls` go through the React Compiler in annotation mode (a `"use memo"` directive per
  component and hook), so a keystroke redraws the composer's text, not its pickers, and a streamed
  token does not redraw the composer. A compiled component must not read anything mutable during
  render, since the compiler caches a plain call on its arguments: use `useLatest` for a value a
  callback needs later, a store selector (as `useProxyModels`) rather than a read of a store's
  state, `useNow` rather than
  `Date.now()`, `useShortcutTitle` for a shortcut in a title and `useFormat()` for figures and
  times. Hand memoisation elsewhere (turn items, sidebar rows and their comparators) is unchanged.
- **A new block restyles only itself.** No stylesheet puts a `:has()` on the app's root
  (`.q-app`, the phone's `.q-ph`, `#root`, `body`, `html`): Chromium (the Windows and Android webviews, the web app in Chrome)
  re-checks such a root on every insertion and, not knowing which rule changed, restyles every
  element any `:has()` rule names further right, so each streamed block used to restyle the
  sidebar rows and every button in the thread. AppShell marks the open sidebar and the panel
  beside the thread (`.q-app[data-sidebar="open"]`, `[data-panel="beside"]`) and WindowControls a
  headerless pane, and the chrome rules read those. `styles/hasScope.test.ts` keeps root `:has()`
  out, and `styles/streamRestyle.sweep.test.ts` appends blocks to a reply in Chromium and fails if
  each restyles more than 5 elements.
- **The page has its shape before its scripts.** `index.html` draws the sidebar, or the phone's tab
  bar, from the stylesheet alone (`.q-boot`, which shares the real parts' rules), at the width and in
  the theme this device last had (`public/theme-boot.js`). React's first render replaces it in place.
  The desktop and phone apps load from the device and skip it.
- **Large screens, dialogs and non-startup translations load on first use.** Everything not needed
  to paint the app shell and thread list is split out of the startup bundle
  (`components/shell/lazyPanes.tsx`, `components/shell/lazyDialogs.tsx`,
  `features/attachments/LazyMedia.tsx`, `components/thread/ForgeMarkdown.tsx`, `bootWatchers.ts`,
  `features/ide/highlightGrammar.ts`):
  - Pages and panels: IDE (CodeMirror), Terminal (xterm), Usage, Settings, Pull requests, Issues,
    MCP servers, Skills, Memory, Pairing / Add computer / Approve computer, Welcome, Right panel
    (Changes, Files tree, Preview, Subagents, Side chat) and `ForgeMarkdown` (`rehype-raw` /
    `parse5`).
  - Conversation and draft views: `ThreadPane` and `NewThreadView` load with skeletons matching
    their own loading state and preload automatically once the shell is idle (or when `InboxStart`
    mounts), so navigating never flashes blank.
  - Dialogs, sheets and media overlays: Command palette, New thread chooser, Shortcuts, Add
    project, Custom snooze, conversations that could not be read, Arrange threads, Link PR, Guest share, Rewind, Rename thread /
    computer, Git actions, Phone sheets, `ImageViewer`, `ImageAnnotator` and the BLAKE3 upload
    hasher (`@noble/hashes`).
  - The shell keeps menu triggers, project run events, draft summaries, MCP approvals and library
    counts live. The thread dialogs warm at idle. Settings warms the MCP and Skills pages when idle.
    Attachment downloads and dictation register their own sign-out cleanup when first loaded.
    The phone push watcher starts after paint, while sign-out can turn off alerts immediately.
  - Screen-specific CSS loads with its owning views. The shell and loading skeletons keep their
    styles in the startup sheets. What several screens share is in `styles/viewParts.css`,
    `conversation.css`, `panels.css`, `pages.css` and `connect.css` (ADR-320).
  - Translations: only the four startup English namespaces (`common`, `shell`, `sidebar`, `threadShell`)
    ship in the startup bundle; all other namespaces load in parallel with the lazy pane or dialog
    that uses them (`ensureNamespaces` in `lib/i18n/index.ts`), and non-English locales fetch only
    the active namespaces.
  - While a screen loads it shows a skeleton of its shape. If its code does not arrive (offline, or
    a deploy renamed it while the window was open), the page reloads once
    (`lib/platform/staleChunks.ts`); after that the screen says it did not load and offers Retry,
    and the rest of the app keeps working. Code fetched ahead of need never reloads the page: only
    a screen somebody opened does, and not while a field holds words that are saved nowhere.
  - If the web app's own script, or one it needs to start, does not arrive, `public/theme-boot.js`
    loads the page again, once per build in a tab, and then says so with **Retry**.
- **Memory is bounded.** The logs of the 16 most recently opened threads stay in memory and follow
  live events (`OPEN_LOGS_MAX`); threads read ahead on hover are capped separately at 6
  (ADR-101). A thread waiting on the person (an approval, a question, a guest, a queued edit, a
  message not yet confirmed) is never dropped. A dropped thread opens from the device's saved copy
  while the live copy loads.
- **The daemon's helper processes are bounded (ADR-125).** Every git, `wsl.exe`, `kill` and
  `taskkill` it waits on runs as its own process tree with an empty stdin and a deadline
  (`process_tree::run_bounded`); a streaming one (a `cat-file` batch, an untracked listing) has a
  watchdog. A timeout ends the whole tree. Work that runs git answers from its own task, never the
  connection's loop. A burst of identical requests shares one computation
  (`coalesce::Coalescer`); the worktree listing is reused for 20 s while nothing it reads outside
  git changed.
- **Nothing grows while the app is left open (ADR-126).** A hidden window folds live events on a
  timer instead of waiting for frames it never gets. Binary frames, IDE workspaces, the saved
  copy's bookkeeping and the small per-thread memories are capped or dropped with what they
  describe, and clocks, polls and the secure transport's tick slow down or stop when nothing is
  shown or moving.
- **A thread opens where you left it.** The stream is keyed by thread: another thread opens at its
  end, and one you go back to lands on the turn you left, measured rows included. Places are kept
  per computer and anchored to a row, so a thread whose log changed meanwhile never lands on
  another turn or past its end.
- **The daemon writes in batches.** Streamed text is gathered for up to 50 ms before it is
  journaled, so a reply costs a few commits a second; the journal runs in write-ahead-log mode
  and does not wait for the disk on every commit; a thread row and its summary are written only
  when they change. A stream batch compares summary inputs before copying the model list, and
  leaves earlier provider turns in the journal (ADR-300). Replaced summaries are compacted
  (ADR-124). Once a reply's whole text is journaled, its streamed pieces are folded down to
  the first (ADR-229). A finished tool call keeps its first and last row, and an agent that
  reports the same running call again writes nothing (ADR-263). The tick checks a settled,
  idle thread every 4 seconds instead of four times a second. Between those passes, the tick visits
  active threads and their ancestors. Finished children leave the supervisor’s tick once
  their results have been delivered. A periodic pass rebuilds both sets.
- **A start does not replay the past (ADR-263).** The background pass stores the state each long
  thread's lifecycle log folds to, and a start reads that and the events after it. The log itself
  is kept whole: a stored state that is missing, damaged, behind another version of the rules or
  does not fit the log is ignored, and the log is replayed. After a crash, the turn that was running
  is read from the end of its thread, once. Startup reads lifecycle snapshots and their tails
  in groups of 64. A thread whose recovery data cannot be decoded stays offline until repair
  (ADR-302). An interrupted lifecycle upgrade remembers the threads it migrated. Thread and project
  folders share a three-second startup check. Late answers are revisited after ten seconds,
  a minute, then every five minutes while the folder still belongs to the configuration,
  a thread or a project. Each path has at most one outstanding check. A delayed Git answer
  updates the thread summary. The supervisor saves changed
  children in batches and retries failed writes.
- **Storage and file work stay bounded (ADR-209).** Every SQLite store shares one set of settings
  (`rein_core::wal_store_options`): write-ahead log, no disk wait per commit, the log cut back to
  128 MB after a checkpoint, and `checkpoint_fullfsync` so a checkpoint really reaches a Mac's
  disk; each store refreshes its planner statistics on open, and the journal every six hours.
  Attachment range reads read only their bytes on the blocking pool. A workspace search stops at
  the next file once nobody listens (cancelled, replaced, or its connection closed), skips files
  over 8 MB and stops reading a file at the result cap. Regex anchors treat CRLF as one
  line ending. A minute without a batch ends the search with an incomplete result. File watches send one batch per ~100 ms
  per connection, each path once, at most 1,000 paths, with `rescan` when changes were lost.
- **The daemon and relay build only rein's own crates for size.** `Cargo.toml` builds most of the
  large ones at `opt-level = "s"` (not those the browser wasm contains), which keeps releases quick to
  compile. Third-party crates are built at 3, though their generic code follows the crate that uses
  it. While whole releases were built at "s", encrypting 65 KB records ran at 78 MB/s instead of about
  850 on one x86-64 Linux machine. Other processors were not measured. The desktop and phone shells
  do not contain that code and are still built at "s" throughout.
- **Reads name their columns.** A store whose tables can gain a column (an upgrade's migration)
  never reads `SELECT *` or `RETURNING *`. SQLite re-prepares a statement whose table changed
  after its connection read the schema, and a `*` that grew then has more columns than sqlx
  counted when it prepared it: sqlx's worker thread panics and the read comes back short with no
  error. This applies to every table that gains columns, on old and new files alike: a fresh
  meter or guest database still adds columns when it opens. Only `mcp_servers` is created in its
  final shape. A source-scan test (`crates/rein-core/tests/sqlite_reads_name_columns.rs`) fails
  on a new wildcard in the SQLite stores (WP66).

### Bounded background retries

Automatic thread titles retry a timeout at most twice. All three attempts,
waiting for a place and the delays share 45 seconds. The delay frees the
place for another thread. A title the person chose stays theirs. A checkout
that missed two file checkpoint deadlines gets a single foreground probe
after two minutes, or returns to normal when its background warm-up succeeds.
The daemon keeps the last timeout for at most 128 checkout paths (ADR-313).

## Keeping the startup bundle small

Follow these rules whenever you add a screen, dialog, viewer, library or translation namespace so
first paint stays fast across desktop, phone and `/app/`:

1. **Every new page or secondary panel goes through `lazyPanes.tsx`.** Export a wrapper backed by
   `lazyPane(loader, namespaces)` with a skeleton matching its shape (never a blank fallback) and
   a `PaneLoadBoundary`.
2. **Every dialog, sheet or modal overlay goes through `lazyDialogs.tsx` (or a feature-local lazy
   wrapper).** Latch mounted on first open and keep it mounted across close so exit transitions
   (`data-ending-style`) and state lifetimes stay intact while `@ui-sdk` primitives remain out of
   startup; show `PendingModalFrame` with Retry/Close while loading or on error.
3. **Keep tiny helpers out of heavy modules.** Never import a 10-line helper from a large page or
   feature file (for example, `gitBadge` from `useIdeSession.ts`, `openMemory` from `MemoryPage.tsx`,
   or `previewPathFromLink` from `htmlPreview.ts`): static imports pull the whole file and its
   dependencies back into startup. Put shared routes and predicates in small leaf modules. It holds the
   other way round too: startup loads a module whole, so what only a later screen calls goes in a file
   beside it (`lib/snoozeChoices.ts` beside `lib/snooze.ts`, `features/memory/changes.ts` beside
   `store.ts`). What sends, answers, signs out or removes stays where startup has it.
4. **Never import heavy parsers, editors, viewers or mock fixtures statically on the startup path.**
   Vite emits every chunk's module IDs and static imports into `dist/.vite/bundle-modules.json`, and
   `bun run --cwd apps/ui bundle:check` walks the static startup graph against `forbiddenInStartup`
   in `apps/ui/scripts/bundle-budget.json` (CodeMirror, xterm, Shiki, Mermaid, `parse5`, `react-markdown`,
   `qrcode-generator`, `@tanstack/react-virtual`, `@ui-sdk/core/tree`, `ImageAnnotator` and
   `lib/client/mock.ts`), and rejects every locale catalogue other than the four startup English
   files, even one imported without a `t()` call. The startup budget sits at **524 KB gzip**.
5. **Keep startup i18n limited to `STARTUP_NAMESPACES`** (`common`, `shell`, `sidebar`, `threadShell`).
   `bundle:check` fails if any `src/` module in the static startup graph reads a lazy namespace:
   `i18n.t("<ns>:…")`, `t("key", { ns: "<ns>" })`, `getFixedT(lng, "<ns>")` or
   `useTranslation("<ns>")`. Put boot/shell/error copy in a startup namespace, or use
   `translateNamespace` in async paths.
6. **Declare every lazy namespace a screen reads on its loader.** Each loader takes its list from
   `PANE_NAMESPACES` (`lazyPanes.tsx`) or `DIALOG_NAMESPACES` (`lazyDialogs.tsx`) and awaits it with
   the screen's code, so the first render never shows a raw key: an imperative `t()` never re-renders,
   and a hook re-renders only after a flash. Vite also emits the app's module-level static import
   graph, and `bundle:check` follows each loader's own graph: every lazy namespace read anywhere in it
   (all the forms above) must be in the loader's list. A read in a module the screen imports for
   something else goes in `lazyNamespaceAllowlist` in `bundle-budget.json`, with the reason. For a
   string needed only after a click, prefer `await translateNamespace(...)` over making every open of
   the screen fetch a large catalogue. Tests preload a screen's namespaces from these lists, never
   from a hand-written superset.
7. **A lazy screen shows as soon as its code is there.** Draw it with `LoadedPane`, which loads from
   state: a screen that suspends stays on its skeleton for at least 300 ms, because React holds a
   Suspense fallback that long once it has shown (ADR-299). Code that is already in (an idle preload, a
   first open or Retry) renders on the first frame, so the first keystroke after the shortcut reaches
   the field. The right panel and the terminal are warmed at idle on the desktop, and the IDE and the
   footer's pages when a pointer or the focus reaches their button (`warmOn`), never for someone who
   saves data. The lazy modal wrappers keep the element that opened them for the
   modal's whole life and return focus to it after every close, through the pending frame, an error
   frame, Retry and the real dialog.
8. **Put a rule where the first frame needs it, or with its screen.** `quiet.css` and `phone.css` load
   before the app draws, so a rule goes there only when a module of the static startup graph uses its
   classes, skeletons included. Otherwise it goes in the sheet of its feature, or in one of the five
   shared ones above, which each lazy screen, dialog or panel imports itself: `import()` waits for the
   sheet, so nothing shows unstyled. A component drawn on several screens imports a small sheet of its own,
   as `ImportPanel.tsx` and `Markdown.tsx` do. `styles/screenSheets.test.ts` fails when a screen uses a rule
   of any sheet that loads later and does not load it. It does not look inside `:is()`. A sheet that loads later wins a tie, and two of them load in no fixed order. So
   a rule that must lose to one in `quiet.css` with the same specificity stays there, and two rules that
   tie on one element share a file.
9. **Defer post-paint background watchers.** Subscriptions that only react to daemon/relay events
   after `startConnection()` belong in `apps/ui/src/bootWatchers.ts`, not statically in `App.tsx`.
   Keep handshake-sensitive listeners (such as local-daemon identity seeding) eager or seeded from
   `currentConnectionReady()`.

## Measured on this change

Numbers from ADR-114, on a desktop (Node 24, jsdom for the UI), plus the startup bundle diet. The
phone's WebView is slower in absolute terms; the ratios hold.

| | Before | After |
| --- | --- | --- |
| Fold a 400-turn journal (32,000 events) | 1,141 ms | 63 ms |
| One streamed token into that thread | 75 µs | 2 µs |
| Sidebar redraws while 20 tokens stream | 20 | 0 |
| Message bodies redrawn for 20 tokens, 4 turns on screen | 80 | 20 |
| Render per flush, 15.6 KB reply streaming | 40 ms | 3.3 ms |
| Startup bundle (gzip, ADR-114) | 1,100.6 KB | 843.7 KB |
| Startup bundle (gzip, startup bundle diet) | 896.4 KB | 448.3 KB |

Sidebar and saving, measured by their budget tests (7 rows listed; 100 summaries saved):

| | Before | After |
| --- | --- | --- |
| Row renders: 20 tokens + 100 terminal chunks + another computer streaming 20 events | 140 | 0 |
| Sidebar commits for that stream | 20 | 0 |
| Row renders when one thread's state changes | 7 | 1 |
| Rows redrawn when the selection moves | 7 | 2 or fewer |
| Summaries encoded by one list save | 200 | 100 (first save), 1 (after one summary changed) |
| Running thread's log written by four timed saves | 4 | 0 (written once when the turn ends) |

Streaming costs measured by WP21's tests and benches (jsdom with a 120 Hz frame clock; Bun for
the parser and splitter):

| | Before | After |
| --- | --- | --- |
| Message bodies redrawn for 20 tokens into a 200-item running turn | 2,020 | 20 |
| Turn renders for 10 agent state changes, 7 turns on screen | 70 | 10 |
| Item reads to find the live message, 20 deltas into a 500-item turn | 10,000 | 0 |
| Streaming reply renders a second on a 120 Hz display | 141 | 50 (30 with new text) |
| Renders a second while a big open block streams | 141 | 24 |
| Orb repaints a second, each of 3 orbs | 125 (3 loops) | 24 (1 timer) |
| Block split, 829 deltas into a 16.5 KB reply | 89 ms | 2.2 ms |
| Parse 8,000 `]` / 32,000 `]` | 304 ms / 13.1 s | 30 ms / 112 ms |

Git spawned, measured by ADR-125's tests (a repository with three linked worktrees, one thread in
each; the status repository has an `origin`):

| | Before | After |
| --- | --- | --- |
| One worktree listing | 18 | 12 |
| Ten concurrent worktree listings | 180 | 12 |
| Settings reopened, nothing changed | 18 | 0 |
| One git status | 26 | 19 |
| Ten concurrent git statuses | 260 | at most 38 |
| Restore of 50 threads over 5 checkouts | 150, one after another on the async workers | 0 (files read once per checkout, 8 at a time, off the workers) |
