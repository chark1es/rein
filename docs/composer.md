# The composer

The box at the bottom of a thread (and of the new-thread draft). This page covers drafts, the
model, thinking and permission controls, `@` mentions, `/` commands and skills, `#` pull
requests, reference chips, the prompt stash, the new-thread draft, and what a reply does
while the agent is working or the computer is out of reach. The keys are listed in
[ux.md §4](ux.md#4-keyboard-and-command-palette).

## Drafts and sending

The composer auto-grows 1–6 lines, keeps drafts per thread on this device (they survive a reload, an app restart or Android killing the webview; each draft is its own key, so one tab never erases another thread's draft, and for the same thread the most recent edit wins, including when two tabs type within one debounce window: the tab whose queued edit lost shows the winning text instead of a stale box; drafts untouched for 30 days are dropped, a write that failed on a full quota does not count against the 200-draft cap; attachments are kept with the draft too, so leaving the thread or reloading keeps a pasted image: a committed file comes back as a reference and is sent without uploading it again, a small file still uploading comes back with its bytes and finishes, and pressing Send takes a snapshot of the chips (and, for a steer, the turn on screen): a committed file the daemon has not confirmed in the last 10 minutes is checked then, so one it has since swept shows as not attached and nothing is sent; a chip removed during the check is not sent; and a send clears exactly the chips it carried, even after switching threads, keeping a second copy of the same screenshot pasted meanwhile, ADR-075), shows attachments as removable chips, and states the target (“Reply to Claude Code on atlas”). With the caret on the first line, `↑` recalls an earlier prompt sent in this thread and `↓` walks forward to the text you were typing; recalling never replaces the stored draft, so a reload keeps what you were writing, and sending a recalled prompt unedited puts that preserved draft back when the send finishes unless you recalled again while the send waited, in which case the newer recall stays on screen. Anything else that changes the box while a recall shows (typing, a rewound prompt, a quote, dictation, a stash, opening or cancelling a queued-message edit) makes the box the draft again, so sending it clears it like any other draft. A draft for a thread the daemon is still creating stays in memory under its temporary id and moves to the real id when the daemon returns it. Send is disabled only with a reason (“Files wait here until atlas is back, then press Send”), which a phone shows above the box; while atlas is offline a text reply still sends, through the outbox (ADR-093).

**`↑` goes back through the whole thread.** Past the oldest prompt loaded it loads older messages and goes on from the same prompt. If you type, move the caret or leave the box meanwhile, nothing lands in it.

**Undo outlives the box (ADR-310).** `⌘Z`/`Ctrl+Z` is the browser's own first. When that has nothing left, because you opened Settings or another thread and came back, rein goes on with the edits it remembers of this draft, and `⌘⇧Z`/`Ctrl+Shift+Z` redoes them. It remembers the last 100 steps of the 20 drafts edited last, in memory only. A message that was sent, stashed or changed in another window is not brought back. Signing out forgets all of them, and removing a computer those of its drafts.

**Send does not wait for you to watch an upload.** Pressing it while files still upload is the send: the box says **Sending when uploads finish**, with **Cancel**, and the message goes with its files once they are up (ADR-260). It carries what the press saw, so words typed meanwhile stay as the draft, together with any thread or pull request chip added after them, a chip removed meanwhile is left out, and a steer still belongs to the turn that was on screen. A connection that drops and is back within 30 seconds changes nothing. A failed upload, or a computer that stays out of reach longer, ends the wait and keeps the draft; a notice then names the thread and opens it, wherever you are. Only your own **Cancel** ends it silently. Opening another thread or page does not: that thread can send on its own, and this one still shows the wait, with **Cancel**, when you come back. The new-thread draft still waits for its uploads before Start.

An upload cut by a dropped connection waits and goes on from the last byte the computer has once the connection is back. It shows as failed, with **Retry**, only after three drops in a row with nothing getting through, or when the computer refuses it. Files picked, pasted or dropped into a thread while its computer is out of reach wait in the draft and upload when it is back. Keep rein open until they upload. A reload can lose files larger than 768 KiB or beyond the draft’s 1 MiB total storage limit. Press **Send** once connected, or remove the files to send the text alone. A long paste stays text meanwhile.

A paste attaches files, but text copied from Word, Excel or Pages pastes as text: those apps put a picture of it on the clipboard too. A chat message copied with its picture gives both: the words go into the box and the picture into the tray. An image copied in a browser and files copied in a file manager still attach.

In the Android app the attach button offers **Photos and files** or **Take photo**. iOS has Take Photo in its own picker.

Nothing you add disappears without a word. A message holds at most 10 attachments: a long paste (over 2,000 characters) into a full tray lands in the box as text instead of becoming an eleventh file, and files dropped, picked or captured past the limit are named in a toast ("2 files were not attached"). An empty or too large file never takes the last place from one that can be sent: with room left it shows on a chip why it cannot, else a notice names it. A message's text can be at most about 8 MiB, the most the computer takes in one request; a longer one says it is too long and keeps the draft, so attach it as a file instead. A committed file up to 768 KiB keeps its bytes with the draft, within the tray's 1 MiB budget (files still uploading come first): the daemon sweeps unsent uploads after a day while drafts live 30 days, so a draft reopened later uploads those bytes again, on the same chip, instead of showing it as not attached. These spare copies share one 1.5 MiB budget across all drafts (the most recently changed trays keep theirs; older ones keep only the reference), any draft text or setting that would not fit in the browser's storage pushes them out first, and signing out forgets them while the drafts keep their references. A larger file, or one whose bytes did not fit, still asks to be attached again. `/btw` and `/side` clear only the draft they asked, in their own thread: switching threads while a side chat starts leaves the other thread's box alone.

**Keys, as in T3 Code (ADR-180).** `↵` sends and `⇧↵` adds a line; with Settings → Chat → **Enter
inserts a new line**, `↵` adds a line too and `⌘↵`/`Ctrl+↵` sends. There `⌘⇧↵`/`Ctrl+Shift+↵` sends
with the other of queue and steer; it steers the oldest queued message only while the draft has no
text, no files and no chips (ADR-322).
On a touch screen the on-screen keyboard has no reliable Shift, so its `↵` always adds a line and
the **Send** button sends; `⌘↵`/`Ctrl+↵` still sends, an open `@` or `/` menu still takes `↵`, and
a hardware keyboard on a tablet follows the setting like a desktop's. Rein tells the two apart the way T3 does: the
screen's primary pointer is coarse and either the key event has no `code` (what on-screen keyboards
send) or the keyboard covers part of the viewport. `⌥↵`/`Alt+↵` never sends. `↵` that confirms an IME composition (Japanese,
Chinese) never sends, and a blank box (spaces and new lines only, nothing attached) is never sent.

**Stop sits in Send's place**, on a desktop as on a phone, while a turn runs or a wait Stop can end
and the box is empty (no text, files or chips) with no queued message being edited: a dark circle
with a square, named **Stop** (on a desktop its tooltip shows the `⌘.` shortcut). It stops the turn
(`interruptThread`, as `⌘.` and `/stop` do) and keeps the caret in the box; Send comes back when the
turn ends, the moment it ends rather than after the daemon's short exit grace, or as soon as the box
has something in it, since `↵` then queues or steers a follow-up instead (T3's rule). `↵` in an empty
box never sends and never stops. While the stop is on its way the button is disabled and a
**Stopping…** line sits above the box. The thread's header no longer has a Stop of its own; when the
thread could not be loaded, and so has no composer, its error offers Stop beside Retry.

## On a phone

Inside a thread the phone's composer looks and works like T3 Code mobile's (ADR-165). It is one
rounded box floating over the bottom of the thread, which fades into the page above it instead of
ending at a line; the last message stays readable above it.

- **One row** while the text fits on a line, and while the box is empty: **+** (attach), the box,
  the model as its harness's logo, the microphone and **Send**. A placeholder too long for the row
  ends in an ellipsis rather than making the empty box taller, and so does an offered suggestion
  (ADR-295). The reason the box can't send now (the computer is out of reach and the reply waits to
  be sent) is never cut short: one that wraps brings the two rows.
- **Two rows** once the text wraps: the text takes the whole width on top, up to four lines and
  then it scrolls, and a row of controls sits under it: **+** and **Enhance prompt** on the left;
  the model with its name, the permission mode as its glyph, the microphone and **Send** on the
  right. In one row `⌘⇧A` still opens the permission menu straight away. The text alone decides
  which layout shows, never focus, and the box goes back to one row only when the text would fit
  it with room to spare, so it does not jump back and forth while you type. A change of width
  (the screen turning, the microphone's timer coming and going) is weighed again the same way.
  After **Enhance prompt**, the two rows stay until your next edit so **Undo prompt
  enhancement** stays in reach. Enhance needs the second row: a one-line reply has no room for it.
- **Send is always there**, a filled circle that stays faint until there is something to send.
  While a turn runs it queues or steers as the follow-up setting says, and shows which. Editing a
  queued message turns it into a check that saves.
- **Stop** takes the same place while a turn runs and the box is empty, as on a desktop (see
  [Drafts and sending](#drafts-and-sending)). It is a dark circle with a square, not red: red
  means something failed.
- **Hold Send** (or right-click it) while a turn runs on a harness that can steer: a small menu
  offers **Queue** and **Steer**, with the current choice marked, like the opposite chord on a
  keyboard.
- Files you add sit inside the box above the text, with their × to remove them. Goals, the
  suggestion pill, the `@` and `/` sheet (above the composer) and editing a queued message work as
  before.

## Attaching images and files

The picker takes any file, as a drop or a paste does. The agent always gets the file's path on its
computer; a PNG, JPEG, GIF or WebP is also put in the message itself, so the model sees it (ADR-253).

- **What the model sees is at most 2,000 px on its longer side** and about 3.75 MB. A larger image is
  fitted for the message by the agent's computer, turned upright first; the attached file stays as
  it is and the path names it. Smaller images go byte for byte.
- **HEIC, AVIF, BMP and TIFF** are read by no provider. Where this device can decode one, it is
  uploaded as a JPEG or PNG of at most 2,000 px instead (`IMG_1.HEIC` becomes `IMG_1.jpg`);
  elsewhere the original goes up and the agent gets its path.
- **On a phone or tablet**, a PNG or JPEG over 2,000 px is fitted before it uploads, so a photo does
  not go up in full over a mobile connection. The agent gets that smaller file. On a computer the
  original is uploaded.
- **An SVG** is attached as a file, and the agent reads its markup.
- An image that is damaged, or too large to decode safely (the limits in
  [thread-media.md](thread-media.md)), is named by its path only. One bad image never ends up in a
  conversation the provider would then refuse on every later turn.

## Drawing on an image before sending

Click (or tap) an image chip in the tray to draw on it: pen, arrow, box and text, in five calm
colors, with Undo and Redo (`⌘Z` / `⌘⇧Z`, or `Ctrl`). It works with a mouse, a pen or a finger.
**Save** replaces the chip's file with a flattened PNG at the image's own pixel size (scaled down
only past what a webview canvas can hold, about 16.7 megapixels), which uploads like any file.
**Cancel** changes nothing. The picked image and the marks stay with the chip until it is sent,
so opening it again continues the drawing and **Restore original** puts the untouched file back.
They are kept in memory: after a reload the drawn-on PNG stays, the original does not. An image
restored by a rewind or a reload is a reference to the computer's copy, with no bytes here, so it
cannot be drawn on. Neither can a picture this browser cannot open: its chip shows a file instead.

## Enhance prompt

Use the wand in a new thread or reply to rewrite the draft. Review the result, edit it or
press **Undo prompt enhancement** to restore the original before you edit. You decide when
to send. If you type, send, switch drafts or change the chat model while the rewrite runs,
rein discards the late result.

**Settings → Chat → Prompt enhancement** follows the current chat model by default. Pick a
specific model there to use it across chats on this computer from this device. Choosing
**Current chat model** clears the override. The choice leaves the model for chat replies alone.

Edit **Enhancement prompt** to change how the model rewrites drafts. Use `${userinput}` once
where the draft belongs. If you omit it, Rein appends the draft. The model sees the draft
inside delimiters so it can distinguish the text to rewrite from the template. Changes save
automatically for this computer on this device. Clear the field or choose **Restore default
prompt** to go back to the built-in wording.

If enhancement fails, the original draft stays in the composer. Use **Retry prompt enhancement**
to try again or open **Chat settings** from the error to change the template or model.

The template accepts up to 4,000 characters and the draft up to 16,000. Attachments, reference
chips and conversation history stay out of the request. Direct Claude Code uses the selected model with
[tools disabled](text-generation.md#how-claude-code-is-isolated). Models routed through
CLIProxyAPI use the same proxy and access key via chat completions. Other native agents,
including Codex, need a separate model for rewrites. Pick one in Chat settings or add a
[text generator](text-generation.md) under **Settings → Providers**. If the selected model
is unavailable, the draft stays as written.

## Voice dictation

The microphone beside the attach button (`⌘⌥V` / `Ctrl+Alt+V`) dictates into the draft at the
cursor; `Esc` discards. See [voice.md](voice.md).

## The row under the composer

On a desktop one row sits under the composer, as in T3 Code: where the thread runs on the left (the computer's face and name, then the harness, which you can switch), the branch on the right (click to copy it), and between them the thread's stats, then the memory chip (when memory is on) and the context meter. The stats are the token total (with `~` while part of it is estimated from the streamed reply), the estimated cost, tokens per second, active time and time to first token, each shown once something has measured it ([metering.md](metering.md)).

The row never wraps and never scrolls sideways. When the pane is narrow (the right panel open, a small window, a long translation), the stats give way from the end: time to first token first, then active time, tokens per second and cost; the token total stays. Then the meter's label goes (its bar and numbers stay), then the computer's name (its face stays, with the name in a tooltip). Only after that does the branch ellipsize. Hovering or focusing the stats shows all of them, with the note about estimated tokens, so nothing that gave way is lost. On a phone the row holds the stats and the context meter and gives way the same way.

## Model, thinking level and permission mode

The composer's footer holds one small control per setting, as in T3 Code: the **model** (its name and a chevron), the **thinking level** (a gauge, with the level's name once one is chosen, and a bolt while Fast is on) and the **permission mode** (the mode's glyph, with its name when it differs from this device's default for new threads). The model control opens a dense list grouped by where the models come from (the harness's own list, then models routed through CLIProxyAPI) with a search field that matches names and ids; typing an id the list does not have offers **Use "…"**, so a custom alias needs no separate field, and the foot of the list says what detection found, with **Refresh**. The model's reasoning levels and **Fast** sit beside its list in the same panel, with no **Default** row or level: the panel starts on the model and level the harness reports as its defaults (see [models.md](models.md)). Its rail lists every harness and configured agent; picking a model under another one switches the thread there after a confirmation (see [provider-switch.md](provider-switch.md)). The permission control opens one segmented row of the modes the harness offers, naming the mode under the pointer or focus with what it lets the agent do; Left and Right move along the row. On a phone each menu opens as a bottom sheet with full-size rows. The controls only offer what the harness really offers: plan appears for Claude Code and for an ACP agent that advertised it, effort appears for Claude Code and Codex and for an ACP agent whose live session advertised an effort option, fast appears for a Codex model a session has described as having a service tier, since the tier belongs to the model: every model a catalogue names keeps its own answer across the session ending and a daemon restart, so a switch made while nothing is live still knows whether that model has Fast (a model nothing has described shows no row, and the New thread dialog offers Fast only for a model a thread on that host already reported as having one; a checked Fast row stays visible when that model has none, so it can be turned off), and an agent that manages its own mode — or has not named a mode catalogue — shows no permission rows at all. The model list comes from the agent itself once a session has run: Codex's own `model/list` and a configured agent's advertised models; before that, the list the daemon detected for the harness stands in (see [models.md](models.md)), and rein adds no model of its own. That last list survives the session ending and a daemon restart, so an idle or restarted thread still offers what its CLI has, and a thread created on a model the CLI no longer lists keeps the list and still checks a switch against it. A new thread starts on the model the harness reports as its default, which the CLI listed, so it never asks for a model the installed CLI dropped. A resumed ACP agent keeps the model its conversation was using, and the summary shows that model rather than `default`. The picker never offers `default` as a model (typing it offers nothing); only an agent that names no models runs on its own choice, chosen with **Use {agent}** in its tab. `⌘⇧A` opens the permission control. A picked mode is marked as on its way until the thread's computer confirms it; the control goes on naming the one in force. While a turn that may still run in the old mode goes on, the control names that one, and the new one as **from the next turn**. A change applies to the next turn: the live session takes it where the harness can switch in place (Claude Code's `set_model` and `set_permission_mode` controls, Codex's per-turn model, effort and sandbox, ACP `session/set_model` and `set_mode`, OpenCode's session model and permissions), and otherwise the session is replaced when the next turn starts, so that turn runs on the new settings with the conversation resumed. A turn that is already running finishes on its current session; the change is never dropped and never reported as applied to that turn, even when it lands while the session is still starting, and a prompt claimed just as its session died is delivered on the fresh one instead of into the dead one. Changes to the same setting are handled one at a time, so the summary, the journal and the session always name the value the session ended on. Two changes made at the same time each keep their own field. A value the harness cannot honour is refused with its reason and nothing changes; the one exception is an ACP agent's `default` model, which a live session cannot select but the next session can, so it is deferred rather than refused.

### Default permissions

Choose **Settings → Threads → New threads → Permissions** to set the default on this device.
It applies across computers, including the draft you see when you open rein. A mode you pick in
the composer stays with the draft’s saved text. When you move that text to another computer,
your choice goes with it. If that computer already has a draft, you see its text and permissions
instead. Putting a draft aside or starting it in the background leaves the next empty draft on
your default. A stashed prompt keeps its permission choice, including when a background start
was refused while you were writing another draft; neither of the two changes the other. Reopening an existing
thread keeps that thread’s own mode.

If you choose **Full access** and a configured agent hasn’t listed it yet, rein waits for the
agent’s permission check before starting with a different mode. If the harness doesn’t offer
your choice, the composer tells you why and names the mode it will use, such as **Approval
required**. Switching back to a harness that supports your choice restores it. To keep the
fallback for this draft, select it in the menu even if it’s already checked. If an
[ACP agent](acp.md) lists only modes rein can’t use, choose another harness to start.
Your saved default stays the same.

## `@` files

Typing `@` after any non-identifier character — a space, `(`, `[`, `{`, a quote, a comma — or pressing the `@` button opens a list of files in the thread's workspace, anchored at the caret. Inside a word (`me@example.com`, `café@src`, or an `e` followed by a combining acute) it stays plain text. The button separates itself with a space from the text on either side of the caret, so a mention never glues to the word before it or swallows the word after it. Typing filters the list by a path-aware fuzzy match, so `src/comp` finds `apps/ui/src/components/…`; dependency, build and metadata folders are skipped and the daemon already applies the repository's ignore rules. While a large project is still being scanned the list shows what is there and goes on filling; once you moved the highlight with the arrows or the pointer, the files on screen keep their places and new ones join after them (ADR-325). The list always ranks the query on screen, so `↵` or `Tab` during a fast edit accepts the row for what was typed, never a row left over from the previous keystroke. A quoted mention is one token: while `@"src/with space…` is still open the picker keeps filtering on the text inside the quotes, and once the closing quote is typed the mention is finished and no picker opens anywhere inside it. Quotes never pair across a newline, so an unfinished `@"` on one line does not hide a finished mention on the next. The popover measures itself before placing: it stays inside the viewport, moving left and, when there is no room above the caret, opening below it with the caret line's measured height; it follows the caret's actual line, including when the textarea is wrapped and scrolled. Switching to another thread or workspace clears the list before the new index lands — it reads as loading, not as an empty workspace, until then — so the previous workspace's files never flash in the picker. `↑`/`↓` move and scroll the highlighted row into view, `↵` or `Tab` inserts, `⇧↵` inserts a newline even with the list open, `Esc` closes and leaves the typed text, and a click inserts. With `⌘`, `Ctrl`, `Alt` or `⇧` these keys are not the list's: `⇧↑` selects text and `⌘↵`/`Ctrl+↵` sends. A name with a space keeps the list open while a file has those words (`@docs/Release No` for `docs/Release Notes.md`), or a thread, project or model starts with them. In Markdown code (`` `@Input` ``, a fenced block) and after a finished reference to a line (`@app.ts:42.`) nothing opens. Accents, and the way a system stores them, make no difference to what is found. The token becomes the workspace-relative path followed by a space; paths with spaces are quoted (`@"src/with space.ts"`). The prompt is sent as typed: the harness reads the path as a mention. The computer finds the files by name in the whole workspace, however deep (ADR-256): it lists every file the repository does not ignore, up to 200,000, and answers each pause in typing with the 100 best matches. The menu ranks what it has for the text on screen, so an answer that arrives late adds files but never a row for older text. A file created in the last moments may take a couple of seconds to appear, or up to a minute when nothing on the computer watches the workspace. The filter in the Files tab (`⌘P`) searches the same way and names each match's folder. With an older rein on the computer the menu reads the folders itself: that index is capped at 3,000 files, 250 folder listings and 8 levels deep; failed listings spend the same folder budget, ignored folders are checked before the depth cap (a deep `node_modules` is not an omitted part of the index), and a batch stops adding files the moment the file cap is reached, so the index never grows past it. A workspace with exactly 3,000 files is a complete index: the quiet note beside the footer (“Showing the first 3,000 files.”) appears only when an entry or folder was actually skipped, or a folder could not be listed, instead of claiming no file matches. If the workspace root itself cannot be read, the list shows that error instead of “No files in …”.

## `/` commands

Typing `/` as the first character (of a word that is no path: `/tmp/build.sh` is text) opens the commands rein itself has for this thread: stop the turn (while it is working), open changes or subagents, show or hide the terminal, switch between the thread and the IDE, and start a new thread in the same workspace. Choosing one runs it and removes the `/…` text; the command that runs is always the one ranked for the query on screen, so pressing `↵` mid-edit cannot run the row the previous keystroke highlighted, and a query that matches nothing leaves the typed text alone. On a phone, Changes and Subagents open the phone panel sheet on their segment, as the header button does, and the IDE command is not offered because the phone shell never shows the IDE. A command that opens a dialog or sheet keeps focus there instead of pulling the caret back into the composer; the panel sheet focuses its own container when it opens, so typing no longer edits the draft behind it. The harness's own commands and skills follow under their own headings (ADR-119): Claude Code's built-in commands as its CLI lists them (`/compact`, `/clear`, `/context`…), its custom commands (`commands/**/*.md` in `~/.claude` and the project's `.claude`, a subfolder giving `/folder:name`) and its skills (`skills/<name>/SKILL.md` in the same places); Codex's skills from `$CODEX_HOME/skills` (its `.system` folder too) and the project's `.agents/skills`, inserted as `$name`, which is how Codex mentions a skill; and whatever an ACP agent (Antigravity, a configured agent) advertised in its session. Choosing one inserts it (`/compact `) rather than running it, so arguments can follow; the harness runs it when the message is sent. Each row shows the harness's own description and argument hint. With a query, the group holding the closest match comes first. A harness that reports nothing (OpenCode runs its commands through an API rein does not call) adds no rows: the list is never made up. The daemon answers from what the thread's live session advertised, then from a read of the harness that it keeps for a minute per folder; Claude Code's built-ins come from its `initialize` reply under `--safe-mode`, so listing them never runs the person's hooks.

While either menu is open its arrows and accept keys belong to it; prompt history and send wait until it closes, and the textarea names the highlighted row (`aria-activedescendant`). An accept key accepts only a row that matches the trigger in the box at that moment: if one batch of input replaced the token (`/` becoming `@`, say), the rows for the new trigger have not rendered yet, so nothing is accepted instead of running an action from the old menu. IME composition never opens or drives a menu and never triggers prompt history. On a phone the same list is a sheet above the composer, not a bottom sheet over it, sized to the visible viewport (keyboard included) so its header and Done stay on screen even with an expanded composer. Its bottom edge stops at the composer, or at the visible viewport's bottom when the keyboard covers the composer, and when the header plus one row cannot fit above it covers the composer inside the visible viewport instead of collapsing. Its Done button dismisses it like `Esc` (the same `@…` token does not reopen it on the next keystroke).

`/btw <question>` and `/side <question>`, sent from a thread's composer, ask the question in a side chat instead of the thread, and **Ask a side question** in the `/` menu opens the same dialog ([thread-extras.md](thread-extras.md#side-chats)).

## Goals

With Claude Code, Codex and OpenCode, send `/goal <criteria>` (for example, `/goal all tests in
packages/api pass`) and the agent keeps working across turns until the goal is met (ADR-144).
`/goal` lists in the `/` menu only where it works, and only on a computer new enough to run it.

- `/goal` alone shows the goal; `/goal clear` removes it.
- With Codex and OpenCode, rein runs the turns: after each reply it starts the next one, until
  the agent ends a reply with `GOAL MET`, or with `GOAL BLOCKED:` and what it needs, or 20 turns
  pass. `/goal pause` and `/goal resume` work, stopping a turn pauses the goal, and resuming
  starts the turn count again. A usage limit with an automatic resume keeps the goal going once
  the limit resets; without one, the goal pauses.
- With Claude Code, its own `/goal` does the work: Claude keeps the turn going until its own check
  says the goal is met. Stopping ends the turn but keeps the goal for your next message, and the
  goal cannot be paused (clear it instead).
- A new goal or `/goal resume` sent while the agent works stops the running turn and starts the
  goal's own; `/goal clear` and `/goal pause` stop it only while it is working on the goal.
- While a thread has a goal, a line at the top of the composer shows it: active, paused, met or
  stopped (with why), the turns so far for Codex and OpenCode, and Pause or Resume and Clear.
- A thread working through a goal does not say "finished" after each turn; you hear once, when
  the goal is met or the work stops.
- A goal waits with its thread. While the thread waits on CI, a background task, a wake-up or a
  subagent, the goal uses no turns and is never marked met; when the wait ends, the work goes on
  by itself.
- The prompts rein writes for a goal show in the thread as rein's, on one line ("Goal set",
  "Goal · turn 4 of 20"): open one to read the whole prompt. They are not yours, so they have no Edit from here and Up doesn't recall them.
- A restart doesn't pause a goal: Continue picks up the cut-short turn and the count goes on, and
  a goal waiting on a pull request or a wake-up keeps waiting. If nothing was left to continue,
  the goal pauses with "rein restarted" and Resume keeps its count.
- Stopping a thread that waits, or settling it, pauses its goal, so no turn starts by itself
  afterwards. Moving the thread to another harness pauses the goal too; Resume picks it up there.
- While the agent works, sending `/goal …` doesn't queue: the send button says what the command
  does and whether it stops the running turn, and the queue or steer shortcut never stops it.
- `/goal clear` on Claude Code reaches Claude even while it works, before anything you queued.
- `/goal pause`, `/goal clear` and stopping a goal that waits out a usage limit also cancel its
  automatic resume, and cancelling that resume yourself pauses the goal. A resume a later message
  armed isn't the goal's, so clearing an old goal leaves it alone.
- Clearing a Claude Code goal that Claude already dropped sends Claude nothing. Claude's answer
  to an older `/goal clear` never removes a goal you set after it.
- If rein can't reach the thread's computer to check, your `/goal …` stays in the box with a
  message; it is never sent to the agent as words.

## Threads, projects, models and pull requests

The `@` menu also lists, after the files, other threads (most recent first), this host's projects and, once a word is typed, the models the host's harnesses listed. Every word typed must appear in a thread's title or folder, a project's name or path, or a model's name or id, so typing a path never fills the list with loosely matching titles; while those match, the files are cut to the first twelve so they stay in view. A project inserts its folder as a mention (`@/code/billing`) and a model its id.

A thread becomes a **chip** above the box instead of text: hovering or focusing it shows its title, project and harness, and its × removes it. Pasting a rein thread link (Copy link's address) also makes a chip, and so does dragging a thread from the sidebar onto the composer (a working thread stays put in the sidebar, so it is mentioned with `@` instead). The drop outline shows only on a composer that will take the thread: not the thread's own composer, and not one without a live daemon. `#` at the start of a word lists the workspace's open pull requests from its forge (by number, title, branch or author) and makes the chosen one a chip; an empty `#` menu never swallows `↵`.

Chips are kept with the draft on this device like its text and files, so a reload or a trip to another thread keeps them; at most twelve. On send each chip becomes a plain line after the message, in the person's language, because a harness takes only text: a thread gives its title, id, harness and folder and, when this device has its history loaded, an excerpt of its latest reply; a pull request gives its number, title and address. A send carries the chips in the box once its file check is done, so one added during the check goes with it, unless you have started writing the next message by then, and one removed during it stays out. The chips a send carried leave with it, including a send the daemon could not confirm once its **May have been delivered** row appears; one added after the send went stays. Chips are text, so offline a reply of chips alone can wait in the outbox like typed text; the send button and `↵` follow the same rule. While a queued message is open for editing, the draft's chips wait in the draft, and a chip added during the edit joins them.

## Suggested next prompt

After a Claude Code or Codex turn completes, the empty composer shows the message you are likely to send next, where its placeholder would be (T3 Code's **Suggested next prompt**, ADR-143). It stays on one line and ends in an ellipsis when it is longer, so its coming moves nothing (ADR-295); a pointer resting on the box shows all of it.

- **Tab** or **→** takes it into the box, with the caret at the end, ready to edit or send. **Esc** dismisses it. These keys act only while the box is empty, focused and showing a suggestion; anything typed, or a modifier held (Shift+Tab still moves focus back), leaves them as they always are. The shortcuts dialog lists them under **While typing**.
- On a desktop a small **Tab** keycap beside the composer's controls does the same for a pointer. On a phone, where there is no Tab, a small **Use suggestion** pill floats over the empty end of the thread, just above the box, and fills in all of it. Typing a space into the empty box takes it too, as T3 Code mobile does: a leading space has no other use in a reply.
- A screen reader hears each suggestion once, politely, after whatever it is reading. On a phone it is told to tap **Use suggestion** or type a space, not to press Tab.
- Nothing is sent: a suggestion only fills the box.
- A dismissal is this device's and lasts until rein reloads; the next turn's suggestion shows again.
- It is offered only while no turn runs, nothing waits in the queue, no queued message is open for editing and the computer is reachable. The next turn (your send, a queued message, a turn the harness starts itself), a rewind and a harness switch take it down. A suggestion that only repeats your last message, when that message (or a steer) had attachments, is not offered: taking it would send the words without the files.
- A suggestion lives in memory only: the computer never writes it to disk, and a restart drops it. Your device keeps it in memory too and leaves it out of the thread list it saves for offline use.

Each computer decides for its own threads: **Settings → Threads → Suggestions → Suggest next prompt** (on by default). Turning it off takes every offered suggestion down. Each suggestion is one cached request against your plan, made by the harness the way it makes its own:

- **Claude Code** is started with `--prompt-suggestions` and predicts after each turn itself; it skips the first turn and accounts near their limit on its own. The switch, and the limit check below, apply to a Claude Code thread when its next session starts; a session already running relies on Claude Code's own limit check, and rein drops what it predicts once the switch is off or the account is near its limit.
- **Codex** is asked with `thread/sample` (a low-effort, cached fork of the conversation) right after a turn completes; a turn you stopped is not asked about, and neither is one with a message waiting in the queue. The switch applies at once. A reply that arrives after a newer turn has finished is dropped.
- rein also skips the request when the Usage page's last read shows the account the harness runs on now at 90% of a limit window that has not reset yet, or cooling down (every account of the proxy that routes it, when one does), and while the thread is held by a limit.
- Other harnesses don't suggest. Claude Code older than 2.1.341 and Codex older than 0.165 start as before, without suggestions. Subagent threads never suggest: nobody types in them.

A daemon that predates suggestions sends none, and Settings says to update rein on that computer. A device that predates the switch never turns it back on when it saves other thread settings.

## Prompt stash

`⌘S` with anything in the composer puts its text, files and chips aside and empties it; `⌘S` in an empty composer brings back the newest (T3 Code's prompt stash). Each thread and each new-thread slot keeps a short list on this device, across a reload: stashing again adds to the list and never replaces what is waiting, and a list that already holds 20 refuses the stash with a notice and leaves the box as it was. If the browser's storage is full or blocked, a notice says that the prompt could not be stashed and it stays in the box: the box only empties once the stash is stored, and a prompt you bring back leaves the stash only once its draft is. Stashing a recalled prompt stashes it and brings back the draft that recall left in storage, instead of erasing it. While anything waits, a small **Stashed** button beside the controls (above the box in a phone's thread; **Stashed · 2** with more than one) brings back the newest, like `⌘S` in an empty box; with something in the box it waits until the box is empty. Files are kept by their upload, so bringing them back uploads nothing; files still uploading or failed keep the stash from being taken, and a notice says so. A draft always moves whole: its text, permission mode, pull request, files and chips go to the stash and come back together, and two drafts are never mixed (ADR-270). To another computer everything goes but the files, which stay with the draft there.

## The new-thread draft

The draft looks like T3 Code's (ADR-139): "What should we build in ‹project›?" above the composer, with the project as an inline picker and "or start without a project" under it, the composer just above the middle of the view, and a row under it with the computer, **Local** or **New worktree**, **From origin** and the permission mode. In the box, attach, mention and enhance sit on the left; the stash, the model, the microphone and Start on the right. A phone puts the heading in the middle of the free space and the composer at the bottom, with **Local** or **New worktree** over it.

The draft's box is the thread's composer (ADR-119): `↵` starts the thread unless Settings → Chat makes `↵` a new line (then `⌘↵` does); an on-screen keyboard's `↵` adds a line and **Start** starts it (ADR-180), `@`, `/` and `#` work, `↑` on the first line recalls prompts sent in threads of the same folder on this host, a pasted or dropped file or image becomes an attachment, and `⌘S` stashes. Starting a recalled prompt starts the text on screen and leaves the draft you were writing where it was: it comes back into the box once the thread starts. Its `/` menu has the chosen harness's commands and skills (none of rein's thread actions, since there is no thread yet). A chat draft has no folder, so its `@` menu offers no files and `#` no pull requests, and each says so.

**Drafts on a phone.** The inbox lists the new-thread drafts saved on the phone under **Drafts**, above the threads: the first three, then **Show more**. The latest edited come first, by when the words, pull request or permission mode were last saved; adding or removing a file does not move a draft named by its words or pull request. A draft without either goes by its files too, and chips have no time saved, so a draft of chips alone comes last. A row names the draft by its first line (or its pull request, file or chip) and its project, and opens it where you left it. Drafts of a computer that is not connected are left out until it is. A draft is saved under its computer's host name, and opening it uploads its files, so rein leaves out any draft it cannot place on one computer: those of a computer reached through your account wait until the account's computer list has loaded and names it (also when the first read fails), and those of two computers with the same host name are not listed. An old computer still on your account counts as one of the two, even offline. The drafts themselves are kept. Emptying or starting a draft takes it off the list.

**The same draft in two windows.** A window shows a project's new-thread draft as it was when you opened it there. What another window changes shows once you open the draft again. Until then the later edit wins: typing, Start and `⌘S` go by what is on your screen, and typing replaces the words the other window saved. `⌘S` replaces its draft too, but only once yours is in the stash; if the stash cannot take it, nothing changes. In an empty box, or one with only a pull request, `⌘S` shows the other window's draft instead. A draft with a pull request does not start in that case; a notice asks you to reopen it. What rein puts into a draft by itself (**Work on this PR**, a draft you move, a background start that was refused, a share) never replaces another window's change: it goes to the draft's stash, and a notice says so (ADR-270).

**Start in background** (`⌘⌥↵`) starts the thread without opening it: the draft empties at once for the next task and keeps its project, host, harness, workspace mode and branch, a short notice says the thread started, and a refusal puts the text, files, chips, permission mode and pull request back into the draft if nothing new is there; if anything is, the refused prompt goes onto that draft's stash, also when that holds 20 already, and a notice says so. When this device's storage is full, it is in the stash only until you close or reload rein, and the notice says that too. In a thread's composer `⌘⌥↵` does nothing. Like Start it keeps its client start id (ADR-062), so while rein stays open a lost answer is asked again rather than starting twice. Unlike Start it is not saved with the draft, which stays free for the next task: if rein is closed or reloaded before the computer answers, a thread that started still shows in the sidebar, but a refusal arriving then is not put back into the draft.

The picker chords open the composer's controls: model `⌘⌥M`, reasoning effort `⌘⇧E`, and in the draft branch `⌘⇧G`, local or new worktree `⌘⇧X` and host `⌘⇧⌥H` ([ux.md](ux.md#shortcut-map)).

## Follow-ups, the queue and the outbox

With `turn_runtime_modes` in the hello, a summary names the running turn's `turn_runtime_mode`.
The thread's `runtime_mode` can already be the choice for the next turn. With
`queue_message_revisions`, a queued row includes its sender's `client_message_id` when supplied.
Send its `revision` as `expected_revision` beside `action` in `QueueMessage`. Keep the full number,
including zero from an older queue. Compare row revisions only for equality.
An edit can produce a smaller number. On `conflict`, keep
the person's words and show the changed queue before asking again.

The running turn keeps its own permission ceiling, including on **Continue**. While the daemon
is starting a process it reports the mode it asked for. Once running, a switch can take effect
before the answer arrives. During that wait, and after an unclear failure, the wider possible
access is shown. An explicit refusal or deferral leaves the previous mode. Once the turn ends
the running mode disappears.

| Agent | What the running mode describes |
|---|---|
| Claude Code | A confirmed live switch applies now. Approving a plan can take a Plan session to Approval required. A later prompt restores Plan only after Claude confirms it. An agent entering Plan by itself can still leave it, so the wider thread permission stays visible. |
| Codex | The policy sent with the prompt. A change before the prompt is claimed can affect it. A later change applies to the next prompt. |
| OpenCode | The parent and its running subagents. A narrower choice waits for their acknowledgement. |
| ACP, including Antigravity over ACP | A mode the live agent can change follows its acknowledgement. A startup-only choice waits for the next session. |
| Antigravity stream JSON | The launch mode for this process. |
| Pi | Full access. Pi refuses other modes. |

Settings → Chat chooses **Queue** (the default) or **Steer** while the agent works.
Cmd/Ctrl+Enter uses the other action. Add Shift when Enter inserts a new line.

- **Queue** waits for the next turn. You can edit, remove or reorder waiting messages.
- **Steer** becomes available once the agent accepts the first prompt. Codex and supported
  versions of Claude Code, OpenCode and Antigravity can read a follow-up while working.
  Claude slash commands wait for their own turn. For generic ACP and older agents,
  steering stops the current turn and starts a new one with the follow-up.
  When Codex reports client IDs on user messages, rein waits for the matching ID
  in that turn, including after a capacity retry. With a server that omits the field,
  rein counts a successful steer reply as confirmation. If delivery is uncertain,
  check the conversation before sending the message again.
  Claude Code and OpenCode read a steer at their next step, which can be after a long
  tool call. Until then it shows as a row in the queue, and approvals and Stop still
  answer at once. Once the agent reads it, it joins the running turn's transcript.
  If the agent declines a steer, or the turn stops before the agent reads it, the
  message goes first in the queue, and starts at once when no turn runs and the queue
  isn't on hold.
- **Stop** shows **Stopping…** and holds the queue. If the agent still hasn't answered
  after ten seconds, **Force stop** ends its process. You can leave the queue on hold
  and return later. A scheduled task or a watched pull request that writes to the thread
  meanwhile waits behind your messages, and the same task's next run doesn't add a second
  copy. With none of your messages waiting, it runs as usual.
- **Two failures in a row hold the queue too.** One failed turn moves on to your next
  message. When the turn after it also fails before the agent did anything (you are signed
  out, or the provider is down), the rest of your messages stay under **Queue paused**
  instead of failing one by one. Fix the cause, then press **Send now**. If that turn fails
  the same way, the queue stays on hold (ADR-251). A subagent's queue is never held for this.
- **A silent agent ends on its own.** When the agent says nothing at all for 15 minutes
  while no tool runs, no approval or question waits for you and none of its subagents
  works, rein stops the turn as Stop and Force stop would and marks it failed with the
  reason, so the queue moves on (unless it is the second failure in a row, above) and a
  parent thread, scheduled task or workflow hears it. Reasoning you don't see counts as the agent talking, a long think
  whose text is hidden never counts as silence, and neither does a computer that slept. When the provider retries a failed request by
  itself, the turn shows **Retrying (2/10)**, or just **Retrying** when the provider gives
  no count (tap it for the provider's words), until the agent answers again; a retry followed by 15 minutes of silence
  fails with the provider's own words. Repeated OpenCode retries without progress share one
  15-minute window plus the longest wait it announced. A turn can therefore end while
  OpenCode is still retrying. `REIN_TURN_STALL_MINUTES` on the computer changes
  the wait; `0` turns it off (ADR-201). When Codex ends a turn because the model is at capacity,
  rein retries it the same way (up to five times, waiting 2 to 30 seconds) without sending your
  message again. Stop ends the retry's wait, and a steer sent meanwhile shows as steering and
  reaches the retried turn, or goes back to the front of the queue if the turn ends first
  (ADR-212).
- **Send now** starts the selected message and resumes a held queue when idle. While
  working it steers when possible. If the agent is still starting or the message has
  its own permission limit, **Move to front** makes it next instead.
- **A message changed elsewhere** is not acted on as it was. Save, Send now, Steer, Move and
  Remove are for the version you had in front of you (ADR-325). If somebody changed the message
  meanwhile, rein shows it as it is now, says so and does nothing. Your edit stays in the box, and
  the line over it says that Save now replaces the new words. An older computer does not compare, and
  the last change wins there.

A message the daemon handed to the agent but could not confirm before a restart stays as a **May have been delivered** row with `Send again` and `Discard`, and is never sent automatically; it does not hold back the messages behind it, so the next confirmed-unsent row runs while the unsure one waits for the person. A steer is only delivered into a turn the client actually saw: a steer sent while the client last saw the thread idle waits in the queue instead of landing in a turn that started after that look. Starting work by hand — a send, `Send now`, or an idle promotion — cancels an armed auto-resume, so the message behind it runs instead of waiting for a stale schedule. Editing opens the row in the composer and highlights it; the composer keeps the message, the person's draft and the edit buffer apart, so a second Edit still cancels back to the same draft; only its text can be edited: the message keeps its files, which are named over the box, and the draft's own files wait out of sight; Save replaces it in place, Cancel restores the draft that was there before, and an edit you leave without either (another thread, the IDE, a reload) is kept on this device and opens again when you come back. If the message starts or is removed mid-edit the edit ends: changed text becomes the draft, or goes onto the prompt stash with a notice when there already is a draft. The queue is durable across a restart and keeps its order; its rows are read separately from the thread summary and paged, so a large queue never breaks a paired connection. `⌘⇧↵`/`Ctrl+Shift+Enter` steers the oldest queued message while a turn is running and `⌥↑`/`Alt+↑` at the start of the composer edits the newest. A steer the daemon cannot confirm (a timeout after the frame was written) says it may have been delivered; the composer does not invite a resend that would put the same words in the turn twice, and it keeps the draft until the recovered row appears. Then the words, files and chips that were sent leave the box, and whatever you added or changed since stays. Every way a prompt reaches an agent — queued, promoted next, held through a rate-limit pause, steered from the queue or sent straight into the running turn — uses one delivery claim: known unsent, sending, or delivered. A claim that may have reached the agent is shown as **May have been delivered** and is never re-sent on its own; a grant revoked after the claim is checked again at the write, so its text stays in the queue instead of reaching the turn. A reply never depends on the connection holding while it is sent (ADR-093): each carries an id. While the connection or the computer is down, the composer of an existing thread still takes a text reply (files, mentions, steering and queue edits wait for the connection); it shows as **Waiting for connection**, the box clears, and the reply is kept on this device until the computer accepts it, so a reload or a closed app brings it back as the same waiting row and sends it once. If this device cannot store it, a notice says that it waits only while rein is open. After a start, nothing goes out for a thread until all its waiting replies are read, so they keep their order. If one still cannot be read after about half a minute, a notice says so, the ones waiting with it become **Not sent** with **Retry**, and rein tries to read it again at its next start. If the connection drops before the computer answers, rein can send the same id again while that daemon is still running. After a restart, a reply that cannot be confirmed stays as **May have been delivered**. Check the thread before choosing **Send again**. Steers can pass ordinary replies waiting for a receipt. Each group keeps its own order. Only a real refusal (the thread is gone, a steer's turn ended) fails: while the box still has what was sent, the draft stays, and the reason stays above it until you send again, close it or empty the box. If you wrote something else meanwhile, or the box had cleared, the message stays in the thread as **Not sent** with its words, files, the reason, **Retry** and **Discard** (ADR-315). The reason is kept until rein is closed. A message that shows in the thread counts as sent even if its answer is still on the way, so the next one can go. A computer still out of reach after two minutes leaves the same **Not sent** row and one toast. A reply that may already have reached a computer that cannot recognise a repeat (an older build) is never resent on its own and never called failed: it says **May have been delivered**, with **Send again** (a new copy) and **Discard**. Retry sends a refused steer as an ordinary reply, and a thread holds at most 20 waiting replies.
