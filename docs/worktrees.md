# Thread worktrees

A new thread can run in its own git checkout instead of the project's main
folder. The branch and checkout are separate, so two threads can build and test
at once without fighting over one working tree, and the main checkout is never
written to. The design is recorded in
[ADR-022](decisions.md#adr-022-checkpoints-are-git-objects-worktrees-isolate-threads).

## Starting one

In the row under the new-thread draft's composer, open **Local** and choose
**New worktree** (`⌘⇧X` switches between them). The option is offered for a
registered git project on the thread's host. The daemon names the branch.

**From origin** (on by default; the choice is remembered on each device)
starts the new branch at the remote's current default branch. The daemon
picks the remote the current branch tracks, else `origin`, else the only
remote. It asks for the default branch and its tip with `git ls-remote --symref`.
If the local tracking branch already resolves to that commit, the check is
enough. Otherwise rein fetches just that branch. If the server omits the
branch name, rein fetches the branch named by `refs/remotes/<remote>/HEAD`.
The new branch is created with `--no-track`, so a later push goes to the
thread's own branch and never to `main`. The project's own checkout and
branches are not touched. Any git
remote works, not only GitHub. With **From origin** off, or for a branch that
already exists, the worktree starts from the project's current `HEAD` as
before. A local thread (no worktree) never fetches, as in T3 Code.

When the repository has no remote, has several and none is `origin`, or the
remote cannot be reached, nothing is created and the daemon answers
`origin_unavailable`; the draft keeps your text and offers **Try again** and
**Start from local branch**.

A thread can also start on an existing pull request, on a new branch at its head commit: see
[forges.md](forges.md#work-on-this-pr). When that comes from a fork, nothing of it runs by itself: see
[Code from a fork](#code-from-a-fork).

The daemon creates the worktree before the first session starts, then makes
that checkout the thread's workspace. Files,
Changes, terminals and every later turn use it. The thread header and sidebar
row show the branch.

A worktree request fails with a clear message when:

- the folder is not a git repository (or git is not installed);
- a named branch is already checked out in another worktree, including the main
  checkout;
- the named branch is not a valid git branch name;
- the thread's ACP agent is configured with a fixed directory, so it would
  ignore a new checkout.

The main checkout is only read: rein runs `git worktree add` against it and never
changes its index or working tree. Worktrees of one repository are registered one
at a time, because git fails when it reads another one's half-written record; their
checkouts run side by side, and other repositories never wait.

A project can change two things about a new worktree: the branch it starts from and how
submodules are checked out (`rein.json`'s `worktree` settings, or Settings → Projects), and it can
run a setup action in the new checkout, before the agent's first turn if it asks for that. It can
also replace how its worktrees are made and removed with commands you approve. See
[project-config.md](project-config.md).

### Network git

Asking the remote for its default branch, the fetch, a push and the submodule
checkout never wait on a person or a dead connection (ADR-194):

- an HTTPS transfer slower than 1000 bytes a second for 30 seconds is
  abandoned; a fetch that stalled or dropped (or lost a race for a
  remote-tracking ref to another fetch) runs once more without that limit.
  One reset while receiving over HTTPS or SSH also gets a single retry
  within the original deadline. Authentication and host-key errors do not.
  A push is never repeated (see [git-actions.md](git-actions.md));
- credentials come from your credential helper as usual, but git never opens
  an askpass prompt and never waits at a terminal;
- ssh runs with `BatchMode=yes` and a 10 second connect timeout, unless you set
  `GIT_SSH_COMMAND`, `GIT_SSH` or `core.sshCommand`, which are kept. A key
  with a passphrase therefore needs an ssh agent.

Several new worktrees that start from origin at once share one fetch of the
branch instead of racing for its remote-tracking ref. If another create holds
`.git/config.lock` during submodule registration, rein tries again shortly.
If a submodule checkout fails, the thread doesn't start, so the agent never
finds an empty submodule. rein removes the new worktree, unless a submodule was
cloned already: then it stays, and you can remove it in **Settings → Worktrees**.

### Slow checkouts

The checkout of a new worktree runs the project's post-checkout hook and Git
LFS, and the submodule update clones and checks out every submodule. On a big
repository, with LFS, under Windows Defender or on WSL's mounted drives these
take many minutes, so neither has a deadline any more: only a 30-minute guard
against a process that never ends (ADR-208). The network part of the submodule
update keeps the stall limit above. A daemon that stops cancels a checkout or
submodule update that is still running: git, its hook and everything they
started are ended, and the new worktree and its branch are rolled back. The
same happens when the create itself is dropped, which is only when nothing will
ever use it: a start sent with a start id (as the app sends it) keeps running
while its client is away, so a reconnect picks up its outcome. A long write
that exits while a process its hook started still holds git's output (a
watcher started with `&`) finishes 30 seconds after git did, with git's own
result, and that process is left running. The app shows the start as still
starting meanwhile, with no separate text for the hook step and no Cancel
button yet.

When rein has to stop a git command at its deadline on Linux or macOS, it
sends it SIGTERM first and SIGKILL only after a second, so git can usually
remove its lock files on the way out. A git that is stuck (in a hook that
ignores SIGTERM, say) is still killed after that second and can leave a lock
behind. On Windows the process tree is ended at once, as before.

On Windows rein runs Git for Windows' real `git.exe`
(`<Git>\{ucrt64,clangarm64,mingw64,mingw32}\bin\git.exe`) instead of the
`cmd\git.exe` launcher on `PATH`, unless `MSYSTEM` is set; on macOS it runs the
git behind the `/usr/bin/git` xcrun shim (`xcrun --find git`). Only rein's own
git calls change: agents and terminals keep `PATH`.

## Where they go

By default: `<data_dir>/worktrees/<project>/<branch>`. `data_dir` is rein's data
folder on that machine. A `/` in the branch name becomes `-` in the folder
name, so `feat/login` lives at `.../worktrees/<project>/feat-login`; each
branch still gets one folder of its own. A name that maps to a folder which
already exists is refused: a branch you name reports that the folder is taken,
while a generated name moves to the next suffix (`...-2`). rein never reuses an
existing folder, because it may hold another thread's checkout.

The location must be outside the project's own checkout and its main checkout,
and so must the folder rein puts a project's checkouts in. Checkouts go to
`<location>/<project>/<branch>`, so an inside path (including the project folder
itself) is refused, and so is the main checkout's parent folder (`~/code` for
the project `~/code/api`): that would put the new checkout in the main checkout.
The same holds when the thread starts in a linked worktree, in a worktree of a
`--separate-git-dir` repository or of a submodule, or in a worktree of a bare
repository. The project folder is named after the real main worktree (or the
bare repository's git directory), wherever that is: rein resolves the checkout
from `core.worktree`, from the directory whose `.git` file points at the common
git directory, or from a nearby directory or registration whose own `.git` file
proves it is that checkout. A folder that git reports as the main worktree only
because its git directory is named `.git` counts only when it really holds the
checkout: the workspace's own git directory is that git directory, or a file
the repository tracks is there as the folder's own file. The workspace merely
sitting inside the folder is not enough on its own, because a linked worktree
can sit inside the parent of a metadata directory named `.git`. A tracked name
counts only when it resolves inside the folder and outside the workspace and
every registered worktree below the folder: with the metadata directory at
`meta/.git` and a linked worktree at `meta/docs`, the tracked `docs/README.md`
is that worktree's own file, not a file `meta` holds. A linked worktree nested
inside its real main checkout (`repo/.worktrees/one`) still passes, because that
checkout holds the tracked files itself, and so does a main checkout moved
inside one of its own linked worktrees. A tracked symlink counts only when its
target is inside the folder, so a checkout whose every tracked path links
outside it can't prove itself this way. As a last check no folder on the
destination's way up may belong to the same repository. Metadata directories such as `api.git` or an
admin directory are never mistaken for a working tree, and a linked worktree is
never accepted as the main one. When none of those can prove where the main
checkout is, rein refuses the location instead of guessing; the refusal says the
main checkout could not be found and never names the metadata directory. One
reading of the repository decides both the project folder's name and the
destination that is checked and created, so a location that passes the check is
exactly the one a checkout goes into. The destination is refused inside the
workspace, the main checkout, or any other linked worktree of the same
repository, because a checkout there would make that working tree dirty. The
check uses one complete worktree snapshot; if git cannot read an admin entry,
the location is refused instead of guessing that the missing worktree is absent.
All of these are refused when the setting is saved and when a worktree is
created, because a person should learn about it while they can still change the
location.

A repository whose `HEAD` tree has no files (only `--allow-empty` commits)
cannot prove its main checkout from a linked worktree: no tracked file exists to
show which folder holds the working tree, and a metadata directory's parent has
the same `.git` shape as a checkout. Until the repository tracks a file (or
names its main checkout with `core.worktree`), rein refuses every location for
that project rather than guess. Commit one file and the same location works.

**Settings → Worktrees → New worktrees → Location** sets another directory:

- an absolute path, such as `/mnt/worktrees`, or
- a path starting with `~/`, such as `~/worktrees`.

The setting is per machine, because it is a path on that host. It applies to
new worktrees only; existing checkouts stay where they are. Deleting or
archiving a thread never moves or removes its checkout. rein keeps a hidden
`.claims` folder beside the checkouts, with one small lock file per destination,
so two creates for the same folder take turns instead of racing; each file also
names the create that last used the folder, so recovery can prove ownership
after a crash. The files are tiny and safe to leave alone.

## Several repositories in one thread

A project can list other repositories and folders beside its own (Settings →
Projects → a project → **Other repositories and folders**). See
[project-folders.md](project-folders.md).

A draft that starts in a new worktree then shows **Folders**, where you choose
the ones the thread gets. Each repository the agents may change gets its own
checkout, made the same way as the thread's: from origin or from the local
branch, with that repository's base branch, submodules and setup action. If
one can't be made, the start fails, names the repository, and removes the
checkouts already made. A crash in the middle is finished at the next start,
since each checkout has a recovery record of its own.

These checkouts belong to the thread like its workspace does: Settings →
Worktrees lists each one, **Clear all** leaves them, and work in the thread
protects them.

## Branch names

A generated name is the configured prefix plus a short slug from the first
prompt, for example `rein/fix-the-login-loop`. The prefix defaults to `rein/`.

- Invalid characters become hyphens.
- The trailing slash is optional; `feat` and `feat/` both produce `feat/...`.
- An empty prefix adds nothing.
- If the name is taken, a short numeric suffix is added (`...-2`, `...-3`).

**Settings → Worktrees → New worktrees** goes further (ADR-280). Both settings are kept by each
computer:

- **Prefix style → By kind of work** replaces the fixed prefix with what the first message asks for:
  `feat/`, `fix/`, `docs/`, `refactor/`, `perf/`, `test/`, `build/` or `chore/`. "Fix the login loop"
  becomes `fix/the-login-loop`. A message that opens like a commit (`docs: …`) is taken at its word.
  rein works this out from English words on the computer itself, with no model; a message it cannot
  read becomes `feat/`.
- **Naming instructions** are your own rules, up to 1,000 characters, such as "start with the ticket
  number". With any set, the model you picked for
  [commit messages](text-generation.md#commit-and-pull-request-messages) names the branch from your
  first message before the worktree is made. The fixed prefix still goes in front; with **By kind of
  work** the model picks the kind, and your rules may name kinds of their own (`bugfix/…`).

The branch naming model runs alongside the remote check and fetch. If the model is still
working when Git is ready, the checkout waits for its answer up to the model's 15-second
limit. The thread title is generated separately in the background.

For a suggested branch name, rein keeps letters, digits, `-`, `_`, `.` and `/`, up to 60
characters, and adds a suffix when the name is taken.
With no usable answer (commit messages are **Off**, or the thread's agent cannot write text) the name
comes from your first message as usual. A thread in several repositories gets one name for all of
them. A thread another agent starts never asks a model for its branch name.

A branch you name is used as written. An existing branch is attached rather
than recreated, so its history is the one you asked for. Only a branch rein
created is deleted if thread creation fails after the checkout was made.
Cleanup after a failed request only touches the checkout and branch that
request made: it is tied to the git registration the request created, so a
newer thread's checkout at the same folder is never removed. The destination
folder's lock is held through that cleanup, and a create re-reads the branch
once it holds the lock, so a retry of the same branch either finishes before
the cleanup or recreates the branch after it; it never loses a branch the
cleanup removed while it was waiting.

Repositories with submodules get them initialised recursively, so the agent
does not work in an empty-looking folder. A repository whose `.gitmodules`
names local paths is allowed to use git's `file` transport for that one
command; repositories with network remotes keep git's stricter default.
The checkout before it never enters submodules, so `submodule.recurse=true` in
your git config does not stop a new worktree.

Only one daemon may use a data folder at a time. It takes an operating-system
lock when it starts, before restoring threads or finishing any worktree
recovery, and holds it until shutdown. A second daemon started on the same data
folder exits without adopting, clearing or restoring anything.

Before rein changes a repository, it writes a small recovery intent beside its
own data. The file is written atomically (a synced temporary file renamed into
place), so a crash leaves a complete record or the previous one, never half a
JSON file. The record names the checkout, branch and a random owner token. rein
then registers the worktree without checking it out, writes that token into the
registration's admin dir, and only then populates the working tree. A crash in
the checkout hook therefore leaves both the token and the record. Your
`post-checkout` hook still sees a new worktree, as after `git worktree add`: the
null ref (all zeros) as its first argument, the commit, and `1`. Each hook runs once, from
your hooks folder and from git's config alike. The same goes for a subagent's worktree and one
that is checked out again.

If the daemon shuts down, it closes create admission, waits for every running
create to adopt its checkout or start its rollback, and then waits for those
rollbacks. If the daemon is killed first, the next startup finishes each record
only with positive proof. While the checkout is still there, the proof is the
checkout's `.git` naming the recorded admin dir, that admin dir's `gitdir`
pointing back at the checkout, its `HEAD` being the recorded branch, and the
owner token matching. The same token is written into the destination folder's
claim file before `git worktree add` runs, so a kill between the add and the
marker in the admin dir is still proved by it. A checkout folder that is gone
while its admin dir and marker remain — deleted by hand, or a kill inside
`git worktree remove` — is finished from the admin dir alone: its `gitdir` still
names the path and its `HEAD` the branch, and git removes a registration whose
folder no longer exists. A record the claim proves, with no admin dir at all and
a destination that is gone or still empty, is finished the same way: the
destination folder is removed if it is empty, the branch rein made is deleted
under the usual guards, and the record is retired. Anything in the destination
is left alone and the record waits. Before `git worktree remove` runs, the
record is marked as removing, so a kill between the removal and the write that
records it still finishes the branch step instead of retiring the record and
leaving the branch behind. Once the checkout has been removed and that step was
recorded, the record itself is the proof, because it says this create removed
its own checkout; the startup then deletes the branch rein made only if that
branch is not registered, is not checked out anywhere, and still points at the
commit the create started from, and retires the record. A record that cannot be
proved is kept and left alone. A record whose path a thread now uses is retired
without touching the checkout; a thread working in a parent folder does not
count as using the checkout, so an unused one is still cleaned up. Recovery
never runs a repository-wide `git worktree prune`: a moved worktree you made
yourself keeps its registration. Cleanup is retried until the checkout, its
registration and the branch rein made are actually gone; a locked worktree, or
a branch deletion git refuses, keeps its record until a later start succeeds. A
busy folder is deferred rather than stalling startup, and only a start that
really removed a checkout or branch reports it as swept.

The identity of a checkout is checked again immediately before rein asks git to
remove it, and the destination folder's claim is held for the checks, the
removal and the branch step. One window remains: a separate git process could
remove the checkout and put another one at the same path in the moments between
that last check and `git worktree remove`. rein cannot hold that process off.
It never acts on a path it has not checked in this way, and it never prunes
registrations it did not make.

The claim token has a limit of its own. It says which create last used the
folder, but not who made a checkout there: a person's own one on the same branch
looks the same. So recovery uses it only for a checkout without a single file, or
when the destination is gone or empty; a branch is deleted only when it is
unregistered, not checked out, and still at the commit the create started from.

Recovery deletes only what rein's create wrote. A checkout goes when every file git
knows of is as git checked it out, no other repository or cloned submodule is in it,
nothing works in it and git holds no lock on it. A file git ignores, such as one your
checkout hook wrote, does not keep a new worktree whose create fails, which nobody was told of
yet. It does keep one that a killed daemon left, or that rein was checking out again for a thread.
Otherwise the checkout stays, with its branch and its record, and is listed in
**Settings → Worktrees**, where you can remove it. Or move your files out, and the next
start finishes; a submodule that was cloned keeps it until you remove it. The same goes
for a create that fails, for example in your checkout hook; its error says where the
folder is and what is in it.

If something else is put in the new worktree's place while the hook or a submodule's
clone runs, the thread doesn't start, and rein leaves what is there alone.

## Code from a fork

A pull request from a fork is somebody else's code. Until you choose **Run setup…**, nothing in it runs or
configures anything by itself
([ADR-266](decisions.md#adr-266-a-person-merges-reviews-and-starts-on-a-pull-request-from-rein-for-the-commit-they-saw)):

- **The checkout** runs no git hook, checks out no submodules, downloads no Git LFS files (they stay
  pointers) and runs no `rein.json` setup. `runOnSettle` actions do not run there either.
- **Git** runs no hook and no filter there, neither for rein, the git button included, nor for the agent. Git
  LFS is the one filter that stays, and it downloads nothing. Your own hooks do not run
  either, so a push does not upload new LFS files.
- **Your own git settings** work as far as they cannot lead into the checkout:
  - Credential helpers, `core.sshCommand` and your editor run from your home folder. One that is a relative path, such as
    `./tools/ssh`, finds nothing there.
  - External diffs, textconv, merge drivers and pagers are off: you see git's plain output. With an external diff
    configured, take a patch to save with `git diff --no-ext-diff`: the headers of the plain `git diff` name a
    temporary file.
  - `gpg.program`, `core.askPass` and `core.gitProxy` need a full path or a bare name in your `PATH`. The thread tells
    you when one is left out; with a signing program left out, a signed commit fails.
- **The agent** starts without the project's own configuration: its settings, hooks, permission rules,
  plugins, MCP servers, commands and agents. Yours stays.

| Agent | On a fork's code |
| --- | --- |
| Claude Code | Reads your settings only. Leaves out `.claude`, `.mcp.json` and `CLAUDE.md`. Your plugins with a language server are off: it would run the project's own packages and build scripts. |
| Codex | Treats the checkout as untrusted: `.codex` has no effect. Reads `AGENTS.md` and the project's skills. |
| OpenCode | Leaves out `opencode.json`, `.opencode`, `.claude`, `.agents` and `AGENTS.md`. Formatters are off, also when your own configuration turns them on. |
| Antigravity | Does not start: it would run the hooks and MCP servers in `.agents`, and has no switch against it. |
| ACP agents | Do not start, unless the agent is set up to work in a folder of its own: rein cannot know what they read. |

Your own hooks in an agent stay. One that runs a tool of the project, such as `npx prettier`, runs the fork's.

When an agent does not start, the thread says so. Pick another agent for it, or choose **Run setup…** first.

The agent can still read the code, and run it when you allow that. In full access mode nobody asks.

The worktree remembers all this, so it also holds later:

- when a removed worktree comes back, with your next message, **Restore now** or **Recreate branch**;
- in the thread's forks and side chats, which share its folder, and in any other thread you start there;
- in a new worktree you start from inside that folder, or on the branch it was last on;
- in the worktree of an isolated subagent;
- after the thread moves to another computer. That computer needs a rein that knows the rule; until it
  is updated, the move says so.

If the thread's record is damaged or missing, a thread that started on a pull request counts as a fork's.

**Run setup…** in the thread's menu runs what was held back, after asking: the checkout hook, the
submodules, the Git LFS files (unless your git skips them at a checkout), and then the `rein.json` setup if you approved that file. Your files, your
branch and a merge you have not finished stay as they are. From then on the worktree is like any other. Git runs
its hooks and filters, its setup also runs when it is restored, its settle actions run, and the project's agent
configuration is active from your next message, in a new session of the same conversation. If a step fails,
nothing changes and you can choose it again; that includes a git that did not answer what there is to fetch. It
runs once at a time: a second request meanwhile is told that it is running. Running one action from the actions menu runs only that action.

## Tracking and clearing

New thread worktrees appear in **Settings → Worktrees**, owned by their thread
(origin `thread`), with the branch and path. The safe-clear rules are the same
as for every tracked worktree:

- an active session or a thread working in it prevents removal;
- uncommitted changes prevent a plain clear;
- a thread workspace is only removed when named explicitly, never by **Clear
  all**. What a failed start left is no thread's, so **Clear all** takes it.

A checkout inside rein's worktree folder (or its data folder) is removed by
moving it whole into a `.rein-trash` folder beside the others first, and only
then dropping git's registration (ADR-208). A removal therefore either takes
everything or leaves every file and the registration as they were: a file
another program has open on Windows, a read-only folder or a dev server still
writing no longer leaves a half-deleted checkout whose ignored files
(`.env.local`) are gone and whose tracked files look like edits.

Before anything moves, the folder must prove it is that worktree's checkout:
its `.git` file and git's own record of the worktree must point at each other.
A different repository put at the same path, a link or a junction is never
moved or deleted, even with **Remove anyway**. rein then writes a small record
of the move and locks the worktree ("rein: clearing") until the registration is
dropped, so nothing else can drop it meanwhile. A checkout a program is still
working in (a terminal, an agent, a dev server) is reported as in use and
nothing is touched. Without **Remove anyway**, git's own checks (uncommitted or
untracked files) run again on the moved folder, with a look for what git does not
mention: a submodule's repository, a clone in an ignored folder, a ref only this
worktree has (`refs/worktree/…`), files git was told to skip. A refusal puts it back
and says what it found.

**Remove anyway** removes the worktree you were shown with everything in it, also a clone
your build tool made or another worktree inside. Only four things still stop it: a
program that works there, a lock (on it or on a worktree inside), the repository
itself inside it, and a worktree of another repository inside it, which that repository
would go on listing. rein names that one, with the command that removes it there. It looks
for 30 seconds at most. If it could not look through all of the folder by then, or found a worktree that git has
recorded at another place, it says so and asks you once more, since such a worktree would be lost with it. The
branch a subagent worked on goes only while it is at the commit you were shown. If another one is at that
path by the time you confirm, it stays, and rein asks you to look again. An app
from before this version can't say which one it showed, so its **Remove anyway**
is refused until you reload it.

The moved folder is deleted in the background five minutes later, or at once
after **Remove anyway**, with no time limit. If anything was written into it after its last check, rein keeps it
in `.rein-trash` instead; look there before you delete it yourself. That
includes a file renamed or moved into any of its folders, the top one too, even
when the file keeps an older modification time. What a stopped daemon left in
`.rein-trash` is finished at the next start, from rein's records only: put back
when it still matches its worktree, deleted only when its registration was
already dropped and not before the five minutes its record counts down (a
restart inside them waits for the rest), and kept in every other case (an offline
drive, a worktree name git has since reused). Only the data folder and the
worktree location set now are swept; trash under a location you used before
stays where it is. File watching and search skip `.rein-trash`.

A checkout outside rein's folders (one you made yourself) is removed in place
with `git worktree remove`, as is one whose trash would be on another drive.
That can take a long time for a big checkout; Settings then keeps the clear
running until the daemon has finished, and shows what is left.

When the project's `rein.json` names a `worktree.remove` command you approved, that command removes
the thread worktrees rein made, after the same checks. See
[project-config.md](project-config.md#worktree-commands).

Deleting or archiving a thread leaves its checkout alone, and the row stays in
Settings so you can clear it there afterwards. Clear it when its work is done,
or let rein do it ([below](#cleaning-up-by-itself)).
The branch is kept, so commits stay reachable, and the thread can go on later.

## Cleaning up by itself

**Settings → Worktrees → Clean up finished worktrees** removes the worktrees of
finished threads for you
([ADR-267](decisions.md#adr-267-worktrees-of-finished-threads-go-by-themselves-once-a-person-asks-for-it)).
It is off until you choose a number of days, separately for each computer. rein
then looks once a day, and removes a worktree only when all of this holds:

- rein made it for a thread, and that thread still exists;
- every thread that works in the folder is settled, is not pinned or snoozed,
  waits on nothing, and was not used for that many days. Opening a thread counts
  as using it;
- no scheduled task (a paused one too) and no project is in the folder;
- nothing is uncommitted, untracked, staged, hidden from `git status` or half
  done (a rebase, a merge), it holds no submodule and no other checkout, and no
  program works in it. Something a thread there left running, such as a command or
  an open terminal, keeps the folder too;
- its last commit is merged: the remote's default branch holds it, as this
  computer last fetched it, or a pull request linked to the thread was merged
  with exactly that commit as its head. The second also covers squash merges;
- no pull request linked to its threads is still open, and rein could read them all.

**Files git ignores are deleted with the folder and do not come back**:
`.env.local`, `node_modules`, build output. The branch is kept, and the next
message in the thread checks it out again, as below.

Whatever rein cannot make sure of keeps the worktree. The same page lists what
was removed and, for each worktree that was kept, why. A few you may not expect:

- **Not known to be merged**: the branch was pushed but not merged, it has a
  commit from after the merge, it was merged only locally, or this computer has
  not fetched since the merge and the pull request is not linked to the thread.
  On Bitbucket Cloud a squash merge is not recognised. A clone whose
  `refs/remotes/<remote>/HEAD` is missing has no known default branch;
  `git remote set-head origin --auto` sets it. A linked pull request
  that is still open shows here too, with its number, even when the default branch
  has the commit already.
- **Could not make sure it can bring it back**: it is on no branch, or another
  thread was opened in the folder that rein did not make it for.
- **Outside the folders rein puts worktrees in now**: the location was changed
  since. Remove it yourself in the list above.

rein never forces a removal here, and never removes your own worktrees or a
subagent's.

## Going on after the worktree was removed

A thread keeps which branch and commit its worktree had: from the start, after
every turn, and once more just before a clear. When the folder is gone (cleared
in Settings, `git worktree remove`, or deleted by hand), the next message checks
the same branch out at the same path before the agent starts. If the project defines a
[create command](project-config.md#worktree-commands), restoring needs its approval.
A custom remove command leaves cleanup to you in Settings. Code from a fork skips the
create command, including for other project folders and when moving to a worktree. Submodules, the
project's checkout hook and its `runOnWorktreeCreate` actions run as for a new
worktree, since what they installed went with the folder; uncommitted changes
do not come back. Code from a fork comes back [without any of that](#code-from-a-fork). A strip
above the composer says the worktree is gone, and
**Restore now** brings it back without a message
([ADR-264](decisions.md#adr-264-a-thread-whose-worktree-was-removed-gets-it-back-and-nobody-else-loses-anything)).

rein only takes what is free. Otherwise the turn fails and the strip says why:

- **Something else is at the path.** rein never writes to a path that exists, not
  even to an empty folder, and never starts an agent there. Only the worktree rein
  made for the thread is the thread's, on whatever branch it is; rein knows it by a
  mark in git's own record of it. Another worktree is not, even one of the same
  name that a link leads to. The folder that holds your worktrees may be a link, or
  move to another disk behind one, and you may move the repository: run
  `git worktree repair` there and the thread goes on. If you check the thread's branch out again at
  that path yourself, the thread goes on there, once git has written all of its files; only the
  files of its earlier turns can no longer be rewound.
- **Git has another worktree registered there** whose folder is missing too. rein
  drops only its own record. The message has the command that removes the other one,
  if it is gone for good.
- **The branch is checked out elsewhere**, the main checkout included. It stays
  there; switch that checkout to another branch, then send again.
- **The branch was deleted.** rein does not make it again by itself. When the
  repository still holds the last commit the thread had, **Recreate branch**
  makes the branch there. Commits you added to it later from another checkout
  are not on it.
- **Git still keeps work from the worktree.** A folder deleted by hand leaves
  git's registration, which rein drops for this one path. It does not when the
  registration is locked, or holds staged changes, a rebase or merge in
  progress, commits that are on no branch, or a submodule's repository, whose
  commits may be nowhere else; the message has the command that gives those up.
- **The folder that held it is missing**, for a location outside rein's data
  folder: its drive may not be connected.
- **The worktree was on no branch** (a detached `HEAD`), or rein does not know
  its branch, as for a thread cleared by an older version with a generated
  branch name.

In each of these cases **Move to project…** in the thread menu lets the thread go
on in a project's own folder instead.

This is for worktrees rein made for a thread, and for that thread's forks and
side chats, which share its folder. A thread you opened in a worktree of your
own is left as it was, and a subagent's checkout is its supervisor's
([subagents.md](subagents.md)).

rein checks a worktree out in one go: its files, your checkout hook and its submodules. If that
is cut short because the daemon was killed, rein never continues it, and never removes it
either: it leaves all of it alone and starts no agent there, also not for another thread that had the
same branch at that path: its message says which thread to go to. If you move that one to a project,
the other thread has the choice instead. The same goes for what is left when a
step failed and rein's own cleanup found more than git wrote, such as a file your hook made or a
submodule. The strip says what is in it, and you choose:

- **Use it as it is.** The thread goes on there, and rein runs nothing more in it. Some of the
  project's own files, submodules, what your checkout hook makes and the project's setup actions
  may be missing. Look there with `git status` before you send: a file it calls deleted was never
  written, and a commit of everything would delete it on the branch.
- **Remove anyway.** Everything in the folder is deleted, and the next message checks the branch
  that the strip names out afresh. Unlock the worktree first if git has it locked.
- **Move to project…** The thread goes on in a project's own folder.

[Code from a fork](#code-from-a-fork) stays held whichever you choose: what starts over runs nothing either, and
only **Run setup…** releases it.

An app from before this version shows the reason without the first choice. Remove the worktree in
**Settings → Worktrees** there, or update the app. The setup actions run once, after the checkout
is done; if a restart cuts them short, run what is left yourself.

## Remote hosts

A thread's worktree is created by the daemon on the thread's host, using that
machine's data folder and Settings → Worktrees values. A daemon only creates
threads for its own host today; when a client addresses another host, that
host's daemon is the one that creates the checkout.
