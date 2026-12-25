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
    "setup": "bun install"
  },
  "scripts": [
    { "name": "Dev", "command": "bun run dev", "icon": "play",
      "previewUrl": "http://localhost:3000", "stopOnSettle": true },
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
| `scripts` | Up to 50 actions, in menu order. |

Each action:

| Field | What it does |
|---|---|
| `name` | Shown in the actions menu. Names must differ, ignoring case. |
| `command` | Run once by the computer's default shell in the thread's workspace: a login shell (`-l -c`) on macOS and Linux, so your profile sets `PATH`; `cmd.exe` or PowerShell `-Command` on Windows. `cmd.exe` gets the command exactly as written, quotes included, through the `REIN_ACTION` variable; it expands variables only once, so a `%NAME%` inside the command stays as written (use PowerShell, or a script, for that). `cmd.exe` stops at a line break, so a command of several lines runs from a temporary UTF-8 batch file instead (code page 65001, so paths and arguments outside ASCII arrive as typed). Each line runs in order with `call` in front, so a line that starts with a `.cmd` tool such as `npm`, `npx`, `yarn` or `pnpm` comes back and the next line runs; a second `.cmd` tool later on the same line (after `&` or `&&`) needs its own `call`. Blank lines, comments, labels, `(`/`)` blocks and lines starting with `if`, `for`, `goto`, `exit`, `setlocal`, `endlocal` or `call` run as written. There `%NAME%` does expand; because of `call`, a literal `%` is written `%%%%`. A command with invisible or text-reordering characters (control characters other than tab and line breaks, zero-width or bidi characters) is skipped with a warning, so the command you approve reads as it runs. |
| `icon` | `play` (default), `test`, `lint`, `configure`, `build` or `debug`. |
| `runOnWorktreeCreate` | Runs when rein creates a worktree for a thread you started, in that worktree. Several run in file order, each after the previous one ends. The thread's first turn does not wait for them. If the thread settles first, the ones still waiting their turn never start. Never on [code from a fork](worktrees.md#code-from-a-fork) until you choose **Run setup…**. |
| `runOnSettle` | Runs in the thread's worktree each time the thread settles, by you or by auto-settle, for the same threads as setup: a thread you started, in a worktree rein made for it. Never in a main checkout, and never for a subagent (which shares or discards its parent's checkout) or an outside agent's thread, nor on [code from a fork](worktrees.md#code-from-a-fork) you did not set up. Settle actions run one at a time on each computer, and one still running after 10 minutes is stopped; its output stays readable. A settle never waits for them or fails because of them. |
| `stopOnSettle` | When the thread settles, closes the terminals of this action that are still running for it (a dev server, say). |
| `previewUrl` | The page the action serves, shown in the review. |

rein reads what it understands and ignores the rest: an unknown field (`async`, `autoOpenPreview`,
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
to use the next one down.

## Phone and web

The phone and the hosted web app show the same menu, review and settings; actions run on the
thread's computer and their output opens in the terminal view. A computer whose rein is older than
this feature says to update it.

## Not supported yet

- T3's `iconPath`, `defaultThreadEnvMode`, `worktreeSparsePatternsPath`, `ignoreRepositories`,
  `worktreeLayout`, `async: false` and `autoOpenPreview` are ignored. A setup action never holds the
  first turn back.
- The icon shows in Settings → Projects only, not in the sidebar.
- `previewUrl` is shown, not opened.
- Actions defined only on your computer (not in the file) and keyboard shortcuts per action.
