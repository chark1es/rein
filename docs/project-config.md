# Project config: `rein.json`

A repository can check in a `rein.json` at its root to share **project actions** (setup, dev,
test and cleanup commands), **worktree defaults** and a **project icon** with everyone who opens it
in rein, like T3 Code's `t3.json`. The design is recorded in
[ADR-147](decisions.md#adr-147-reinjson-project-actions-run-only-content-this-computer-approved).

## Example

```json
{
  "$schema": "https://raw.githubusercontent.com/chark1es/rein/main/docs/rein.schema.json",
  "icon": "assets/logo.svg",
  "worktree": {
    "baseBranch": "develop",
    "submodules": "top-level",
    "setup": "bun install",
    "setupAsync": false
  },
  "scripts": [
    { "name": "Dev", "command": "bun run dev", "icon": "play",
      "previewUrl": "http://localhost:3000", "autoOpenPreview": true, "stopOnSettle": true },
    { "name": "Test", "command": "bun test", "icon": "test" },
    { "name": "Clean", "command": "cargo clean", "icon": "build", "runOnSettle": true }
  ]
}
```

The JSON schema is [rein.schema.json](rein.schema.json); point `$schema` at it for completion in
your editor.

## Fields

| Field | What it does |
|---|---|
| `icon` | A repository-relative image (SVG, PNG, JPEG, GIF, WebP or ICO, at most 64 KB) shown beside the project in **Settings → Projects**. A path outside the folder, or one that links outside it, is ignored. |
| `worktree.baseBranch` | The branch new worktrees start from. With **From origin** on, rein fetches that branch instead of the remote's default branch; with it off, the new branch starts at the local branch of that name, which must exist. A branch you name that already exists is attached as before. |
| `worktree.submodules` | `recursive` (the default), `top-level` (only the repository's own submodules) or `none`. |
| `worktree.setup` | Shorthand for an action named **Setup** that runs when a worktree is created. |
| `worktree.setupAsync` | `false` makes the thread's first message wait until **Setup** ends, like `async` below. Default: `true`. |
| `worktree.create`, `worktree.remove` | Your own commands for making and removing a thread's worktree. See [Worktree commands](#worktree-commands). |
| `scripts` | Up to 50 actions, in menu order. |

Each action:

| Field | What it does |
|---|---|
| `name` | Shown in the actions menu. Names must differ, ignoring case. |
| `command` | Run once by the computer's default shell in the thread's workspace: a login shell (`-l -c`) on macOS and Linux, so your profile sets `PATH`; `cmd.exe` or PowerShell `-Command` on Windows. `cmd.exe` gets the command exactly as written, quotes included, through the `REIN_ACTION` variable; it expands variables only once, so a `%NAME%` inside the command stays as written (use PowerShell, or a script, for that). `cmd.exe` stops at a line break, so a command of several lines runs from a temporary UTF-8 batch file instead (code page 65001, so paths and arguments outside ASCII arrive as typed). Each line runs in order with `call` in front, so a line that starts with a `.cmd` tool such as `npm`, `npx`, `yarn` or `pnpm` comes back and the next line runs; a second `.cmd` tool later on the same line (after `&` or `&&`) needs its own `call`. Blank lines, comments, labels, `(`/`)` blocks and lines starting with `if`, `for`, `goto`, `exit`, `setlocal`, `endlocal` or `call` run as written. There `%NAME%` does expand; because of `call`, a literal `%` is written `%%%%`. A command with invisible or text-reordering characters (control characters other than tab and line breaks, zero-width or bidi characters) is skipped with a warning, so the command you approve reads as it runs. |
| `icon` | `play` (default), `test`, `lint`, `configure`, `build` or `debug`. |
| `runOnWorktreeCreate` | Runs when rein creates a worktree for a thread you started, in that worktree. Several run in file order, each after the previous one ends. The thread's first turn does not wait for them unless they say `"async": false`. If the thread settles first, the ones still waiting their turn never start. |
| `async` | With `runOnWorktreeCreate`: `false` makes the thread's first message wait until this action ends. See [Setup before the first message](#setup-before-the-first-message). Default: `true`. |
| `runOnSettle` | Runs in the thread's worktree each time the thread settles, by you or by auto-settle, for the same threads as setup: a thread you started, in a worktree rein made for it. Never in a main checkout, and never for a subagent (which shares or discards its parent's checkout) or an outside agent's thread. Settle actions run one at a time on each computer, and one still running after 10 minutes is stopped; its output stays readable. A settle never waits for them or fails because of them. |
| `stopOnSettle` | When the thread settles, closes the terminals of this action that are still running for it (a dev server, say). |
| `previewUrl` | The `http` or `https` page the action serves, shown in the review. |
| `autoOpenPreview` | `true` opens `previewUrl` when the action launches. See [Opening the page](#opening-the-page). It needs a `previewUrl`. |

rein reads what it understands and ignores the rest: an unknown field (such as
T3's `defaultThreadEnvMode`), a value of the wrong type, an action without a name or command, a
duplicate name and anything past 50 actions are skipped, and the review lists each one with its
JSON path. Only a file that is not a JSON object, or is larger than 256 KB, is refused as a whole.

rein reads the `rein.json` of the folder a thread runs in. For a thread in its own worktree that is
the branch's copy, so a change on that branch applies to that thread. The menu reads the file again
each time you open the thread, on a phone each time you open its menu, and after a reconnect, so a
file added or changed since shows up without restarting anything.

## Approval: nothing runs until you check the commands

Commands in a checked-in file are someone else's code. **No action runs, by hand or on its own,
until you approve that exact file on that computer.**

- The first time you open the actions menu (the ▷ button in the thread header, or **Project
  actions** at the top of the ⋯ menu on a phone), it offers **Review rein.json…**. Choosing an
  action opens the review too, and **Approve and run** runs it once approved.
- The review lists every action with its full command and when it runs on its own, plus what was
  ignored. **Approve** sends back the SHA-256 of the content you were shown; the computer approves
  only if the file still has that content.
- The computer keeps that hash for the project (the repository's main checkout, so all its
  worktrees share it), and the last four contents you approved, so a worktree on a branch whose
  file differs from the main checkout's does not undo the other's approval. If the file changes to
  anything you have not approved, including an agent editing it in a worktree, the menu says
  **Changed since you approved it** and nothing runs until you review it again.
- The check is made again right before every command starts. A file edited, or an approval
  withdrawn, while an earlier setup or cleanup command runs or waits its turn stops every later
  one.
- An automatic action that was not approved is not run; you get a notice with **Review**. Many
  threads of one project skipped together get one notice.
- **Withdraw approval** in the review, or in **Settings → Projects**, forgets every approved
  content of the project. Settings offers it whenever the computer keeps any approval for the
  project, even after the file changed or was deleted, since an older approved content still runs
  in a worktree that has it. Restoring that content later asks for approval again.

Approval is per computer: approving on your laptop does not approve the same file on your server.
It needs the computer's admin scope, and running an action needs its terminal scope.

### Worktree commands need their own approval

`worktree.create` and `worktree.remove` change how rein itself works, so approving the file covers
them only when the review showed them. The review lists them first, and **Approve** then covers them
too. A file you approved with an older rein, or from an older app that does not know these fields,
keeps its actions approved, but its worktree commands do not run: the menu, the review and
**Settings → Projects** say so and offer the review.

## Setup before the first message

A setup action normally runs beside the agent. With `"async": false` (or `"setupAsync": false` for
`worktree.setup`) the agent starts only after the action has ended, so it never meets a checkout
without its dependencies.

- The thread appears at once and the action's output is under **Recent runs**. You can stop the
  thread while it waits.
- Blocking actions run first, in file order, then the others. With several repositories in one
  thread, every repository's blocking actions run before the agent starts.
- The agent starts even when a blocking action fails, or is skipped because the file is not
  approved; you get the usual notice.
- The wait ends after 10 minutes. The action keeps running and the agent starts beside it, so a dev
  server marked as blocking by mistake cannot hold a thread forever.
- It applies to a new thread's first message. A thread that moves into a worktree later runs its
  setup beside the agent, and a thread that a daemon restart interrupted does not wait again.

## Opening the page

With `"autoOpenPreview": true`, launching the action opens its `previewUrl` on the device you
launched it from. A `localhost` page waits (up to two minutes) until the thread's computer reports
that something listens on its port, then opens in rein: the **Browser** tab on the macOS and Windows
apps, the **Preview** tab elsewhere, through the tunnel when the thread runs on another computer.
Any other address opens in your browser.

An action that runs on its own when a worktree is created opens a `localhost` page too, but only
where that thread is on screen, and never on a phone. Nothing opens for a failed run, or once you
have gone to another thread. See [dev-servers.md](dev-servers.md) for how a page reaches another
device.

## Worktree commands

For a repository where `git worktree add` is not enough (a sparse checkout, a copy-on-write clone of
`node_modules`, a database per checkout), name your own commands:

```json
{
  "worktree": {
    "create": "./scripts/new-worktree.sh",
    "remove": "./scripts/drop-worktree.sh"
  }
}
```

Each runs with the computer's default shell, in the main checkout (`create`: the checkout the
project is registered at), without a terminal. rein still picks the folder and the branch, and passes them in variables:

| Variable | `create` | `remove` |
|---|---|---|
| `REIN_REPO_PATH` | the repository's checkout | the repository's main checkout |
| `REIN_WORKTREE_PATH` | the folder to use; it exists and is empty | the folder to remove |
| `REIN_WORKTREE_BRANCH` | the branch to check out | the branch, or empty |
| `REIN_WORKTREE_BASE` | the commit a new branch starts at, or empty | — |
| `REIN_WORKTREE_NEW_BRANCH` | `1` to make the branch, `0` when it exists | — |
| `REIN_WORKTREE_FORCE` | — | `1` after **Remove anyway**, else `0` |

Always quote them (`"$REIN_WORKTREE_PATH"`). A minimal pair does what rein does:

```sh
# create
git worktree add -b "$REIN_WORKTREE_BRANCH" "$REIN_WORKTREE_PATH" "$REIN_WORKTREE_BASE"
# remove
git worktree remove "$REIN_WORKTREE_PATH"
```

**Create** replaces `git worktree add` and its checkout for every new worktree of a thread. The
result must be a git worktree of the same repository, at that folder and on that branch; rein checks
this and otherwise fails the start and cleans up what it can prove is new. Submodules are still
checked out after it unless `worktree.submodules` is `none`. It has 30 minutes. If the command is not approved, the
worktree is not made and the thread does not start: rein never quietly makes a plain one instead.

**Remove** runs for a worktree rein made for a thread, when you clear it in **Settings →
Worktrees**. All of rein's checks come first: a worktree in use, or with uncommitted work, is left
alone and the command does not start. The folder must be gone afterwards; rein then drops git's
registration if it is still there, and keeps the branch. It has 10 minutes. When it is not approved
or fails, the row says so and **Remove anyway** lets rein remove the worktree itself.

- The commands come from the project folder's `rein.json`, never from the worktree's own copy, which
  an agent can edit. The approval is checked again right before each run.
- Restoring a removed worktree uses the approved `create` command. Without approval the restore
  stops. Code from a fork skips the command, including in the project's other folders.
- Automatic cleanup leaves worktrees with a custom `remove` command for you to clear in Settings.
- A folder your command removes is gone at once. rein's own removal keeps it for five minutes first.
- They never run for a subagent's worktree, or for one you or an agent made with git. A thread moved
  here from another computer gets its worktree from rein, without `create`. A start that fails after `create` is undone with git, not with `remove`.

## Running actions

Each run opens its own terminal on the thread's computer, in the thread's workspace, so its output
is viewable from any device like any other terminal. A run you start opens in the thread's terminal
panel. Automatic runs appear under **Recent runs** in the menu. A failure (non-zero exit, could not
start, stopped after 10 minutes) shows a notice with **Show output**, which opens the thread and its
terminal panel from wherever you are (Settings included), and its terminal is kept for an hour.
A run that succeeds closes like any finished terminal after a minute
with no one viewing it. A run rein ends on purpose (`stopOnSettle` when its thread settles, or its tab
closed) shows as **Stopped**, with no failure notice. Once a
run's terminal is gone, **Recent runs** no longer offers its output.

Closing an action's tab closes its terminal and stops the command. Switching to another thread
only stops viewing it: the command keeps running however long nobody looks, and its tab is there
when you come back ([terminal.md](terminal.md)). Give a dev server `stopOnSettle` so it doesn't
outlive the work it was started for.

## Settings and where each value comes from

Each setting `rein.json` can declare uses the first value it finds:

1. the **project's override** on this computer (Settings → Projects);
2. **this computer's setting** (Settings → Projects → *On computer*);
3. **`rein.json`**;
4. **rein's default**.

| Setting | Project | Computer | `rein.json` | Default |
|---|---|---|---|---|
| Base branch | yes | — | `worktree.baseBranch` | the remote's default branch |
| Submodules | yes | yes | `worktree.submodules` | every submodule |

Settings → Projects shows, for each registered project on the computer in front, whether its file
is approved, which value each setting uses and where it came from. Leave a setting on **Inherit**
to use the next one down. A change there touches only the setting you changed: what another device
set for the same project meanwhile stays. If another device changed that very setting since, rein says
what it is now and asks before it replaces it. The computer itself compares the setting with the value
you had on screen, so a change that arrives at the same moment is not replaced either.

## Phone and web

The phone and the hosted web app show the same menu, review and settings; actions run on the
thread's computer and their output opens in the terminal view. A computer whose rein is older than
this feature says to update it.

## Not supported yet

- T3's `iconPath`, `defaultThreadEnvMode`, `worktreeSparsePatternsPath`, `ignoreRepositories` and
  `worktreeLayout` are ignored. Use `worktree.create` and `worktree.remove` for the last one.
- The icon shows in Settings → Projects only, not in the sidebar.
- Choosing on your computer, rather than in the file, whether setup blocks the first message.
- Actions defined only on your computer (not in the file) and keyboard shortcuts per action.
