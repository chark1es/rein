# Committing, pushing and opening a pull request

A thread's header has a **git button**: one click runs whatever the branch
needs, like T3 Code's git action. Its chevron lists each step on its own, and
the thread menu's **Commit, push and PR…** opens a panel with the full status
and a message field. Every branch, count and path is `git`'s answer from the
host that runs the thread. There is no cached guess and no sample row.

## The git button

When another app changes the workspace through a git action, an app viewing
that workspace can refresh as soon as the daemon signals the change. Focus
and manual refresh still pick up changes made outside rein.

Push, pull and opening a pull request check the branch and unfinished git
operations without listing every changed file first. Git still checks whether
a pull can fast-forward safely. If a push succeeds and the following status
read fails, the daemon reports that the push landed and marks the status
unavailable. The app then says that the push worked. It keeps the last known
changes, marks them as from before the push, and offers nothing decided from
them. It asks again a few times by itself, then on focus, when the menu opens
and with the panel's refresh button.

The button reads the workspace's status (and, for a pull request, the forge)
and offers one action. It decides from one record only, the status's
**push target**, which the daemon resolves once per status:

- the **remote** a push goes to: an explicit `branch.<name>.pushRemote` or
  `remote.pushDefault` (in git's order), else the branch's remote only where
  git's `simple` push would use it (the branch tracks the same-name branch
  there), else `origin`, else the branch's remote, else the only remote; and
  its
  **effective push URL** (`git remote get-url --push`, so `pushurl`,
  `insteadOf` and `pushInsteadOf` apply);
- the **forge repository** that push URL names. The fetch URL is never used:
  a remote that fetches from the parent and pushes to a fork names the fork.
  When a rewrite points the push at a transport that is not a forge (a local
  mirror path), the configured push URL (`pushurl`, else `url`) names it;
- the **branch** pushed and the **same-name branch on that remote**, which is
  where the push's refspec lands, with ahead/behind counted against it (not
  against the tracking upstream: a branch that tracks `origin/main` is still
  pushed to `origin/<branch>`);
- the remote's **default branch**, from `<remote>/HEAD` (then `<remote>/main`
  or `<remote>/master`), whatever the remote is called, and the commits
  `HEAD` has that it lacks.
- the **candidate remotes** for a fork's main project (`pr_candidates`, see
  *Forks* below): read offline, they only nominate; the forge confirms.

What to offer, whether to ask before pushing the default branch, the pull
request's repository and base, every dialog the chain hands over to, and the
pin on every write all come from that record.

| Workspace | Button |
| --- | --- |
| uncommitted changes, a forge account, no open PR, not the default branch | **Commit, push & PR** |
| uncommitted changes, otherwise | **Commit & push** |
| uncommitted changes, behind the remote branch it pushes to, or no remote | **Commit** |
| clean, commits the remote lacks, a PR is possible | **Push & create PR** |
| clean, commits the remote lacks, a PR is open or not possible | **Push** |
| clean, pushed, commits ahead of the default branch, no PR | **Create PR** |
| clean, a PR is open for the branch | **View PR** |
| clean, behind the remote branch it pushes to, nothing of its own to push | **Pull** |
| a rebase/merge/cherry-pick (named even though it detaches `HEAD`), detached `HEAD`, diverged, no remote, several remotes and none chosen, nothing to do | off, with the reason on hover |
| a chain that could open a PR while the forge has not answered yet | off for that moment, *Checking the forge…* |

"Commits the remote lacks" is the push target's `ahead`, or, for a branch that
was never pushed, its `ahead_of_default`. A branch with nothing the default
branch lacks is not offered a pull request, so a branch ahead of its remote
branch with nothing the base lacks is offered **Push**. "No remote" and "several remotes, none of them
`origin` and no `branch.<name>.remote`" (status `remote_count`) are told apart:
the second is fixed by setting the branch's upstream, not by adding a remote.

The pull request's repository is the push target's repository, or, for a
fork, the main project the push target names (see *Forks*); never a
separately detected remote. When the push URL is not a supported forge, the PR
step is off and the menu names the remote. The open pull request comes from
the forge (`by_branch` on that repository, by the fork owner's head for a
fork); a lookup that fails or has no signed-in account only removes the PR
step, and the menu says why.

### Forks (Labs)

Fork routing is behind Settings → Labs → **Open fork pull requests in the main
project**, off by default. While it is off, rein skips the parent lookup,
keeps the usual button and push rules, and opens pull requests only on the
repository the branch is pushed to.

With either setting, when the remote fetches and pushes to different forge
repositories, **Create PR** asks before it can push. The branch may already
be on the fetch repository while the push repository still lacks its commits.

With it on, when the repository the branch is pushed to is a fork, one click opens the
request on the main project, from the fork's branch into the main project's
default branch, as GitHub's own flow does (head `alice:feature`, base
`acme/parent:main`). Only the forge can say what a fork's parent is, so the
decision has two halves:

1. **Candidates, offline.** The status lists every remote whose fetch URL
   (`git remote get-url`, else the configured `url` when a rewrite leaves no
   forge address) names a different repository on the push repository's
   forge and host: the push remote first (a remote that fetches the parent
   and pushes to the fork through `pushurl`), then the branch's remote, then
   `upstream`, then the rest, at most eight. Each carries its local default
   branch and the commits `HEAD` has that it lacks. Nothing is decided yet.
2. **Confirmation, online.** Where the button already asks the forge about the
   branch, it asks once about the push repository (`ForgeRepoInfo`: GitHub
   and Gitea report `fork`, `parent` and both default branches). A candidate
   that **is** that parent becomes the base. Anything else (not a fork, a
   parent no remote fetches, a collaborator's fork, an unrelated `upstream`,
   a forge rein does not route forks on) leaves the request on the push
   repository, exactly as for any other branch. The daemon keeps a
   successful answer for the session, so the status stays offline and cheap.

With a confirmed base:

- The push is unchanged: it goes to the push remote and the push URL's
  repository (the fork). Only the request moves.
- The button, the menu and the dialog name the main project ("Create PR into
  acme/parent"); the toasts already name the request (`acme/parent#12`).
- "Commits for a PR" are counted against the main project's default branch
  as the forge names it, using the candidate remote's local copy; when that
  copy names another branch, the count is unknown rather than borrowed from
  the fork. The text is written against that remote's copy (`base_remote`).
- The existing-request lookup, the recheck right before the open and the
  duplicate resolution all ask the main project for a request whose head is
  the fork's branch.
- The question before pushing straight to the default branch uses the fork's
  own default branch as the forge reports it (with `pushurl`, the remote's
  `HEAD` is the main project's), and says the branch is the fork's. A request
  from the fork's default branch (`alice:main` into `acme/parent:main`) is
  offered when the main project lacks some of its commits.
- Unknown is never safe. While the forge has not answered (or failed), a
  request to another repository is off with the reason, and the **Create pull
  request** dialog shows the failure and keeps **Open** off instead of falling
  back to the fork. The counts come from each new status, so a commit made
  after the forge answered is counted.
- With `pushurl` the push remote fetches the main project, so its
  remote-tracking refs say nothing about the fork (`counts_unknown`). They are
  never read as "behind": the button offers the request (the open pushes
  first when the daemon's probe says so) or a push, and git answers. Until
  the forge names the fork's default branch, every push asks first, saying
  the default is not confirmed.
- On GitHub the open also names the head repository (`head_repo`), which a
  fork in the same organisation as its parent needs.
- The open's pin carries the repository it opens on (`base_repo`). The daemon
  opens on a parent only while the forge still names it the push
  repository's parent and a remote still fetches it; otherwise it refuses,
  naming both repositories, rather than opening somewhere else.
- Unknown counts are reported only when the push remote's fetch and push URLs
  both name forge repositories, and different ones. Split https/ssh URLs of
  one repository, a host the table does not know, or a mirror path keep their
  counts and push without asking.
- The **Create pull request** dialog says why it cannot open (the forge's
  error, or the sign-in the forge needs) instead of looking forever.
- GitHub, Gitea and Forgejo open a request from a fork with an `owner:branch`
  head. GitLab, Bitbucket Cloud and Azure DevOps name the source repository
  differently and rein does not do that yet: in a fork there, the request
  still opens inside the push repository, as before.

#### Follow-ups before it leaves Labs

- After `alice:main` is pushed on a split remote (`pushurl`), git moves
  `refs/remotes/origin/main` to the fork's commit, so the parent's count reads
  zero and **Create PR** greys out. Compare against a fetch-only parent ref or
  ask the forge for the comparison.
- **Create PR** can push the fork's default branch without the confirmation:
  the guard only looks at chains with an explicit push step, and the open
  pushes first. Confirm once the push probe says a write is needed.
- An open pull request plus new local commits on a split remote shows
  **View PR** and offers no push.
- Without a confirmed parent, the base on a split remote is the fetch
  repository's default; use the push repository's (`pushDefaultBranch`).
- The repository-info cache lives for the daemon session; give it a TTL, or
  cache only the parent.
- A same-forge collaborator remote makes the pull request depend on the
  repository-info lookup (acceptable while it is in Labs).
- GitHub's existing-request lookup for a fork in the parent's own
  organisation (`acme:feature`) cannot tell `acme/fork`'s branch from
  `acme/parent`'s; match the head repository client-side.

### Running the chain

One click runs the chain step by step, and the button shows the step it is on
(*Writing commit message…*, *Committing…*, *Pushing…*, *Checking for an open
pull request…*, *Writing pull request…*, *Opening pull request…*):

1. **Commit**: the message is generated from the diff (see *Generated
   messages* below), then tracked changes and new files are staged and
   committed. Hooks run. When no model can write the message (generation is
   off, the thread's agent is not one rein runs for text, or none is
   installed), the daemon writes a plain one from the changed files
   ("Update a.ts, b.ts and new.ts", with the files listed in the body) and the
   toast says so. A model that was asked and failed (a timeout, a refused key)
   stops the chain instead.
2. **Push**: the branch is pushed with an upstream, exactly as **Push** in the
   panel does.
3. **Pull request**: the title and body are generated against the push
   target's default branch, or, with no model, written from the commits (one
   commit: its subject; several: the thread's title, with the commits and the
   diff stat in the body). Then, right before the open, the forge is asked
   once more for an open request on the branch: one opened in a browser while
   the text was being written is shown with **View**, not opened twice, and a
   forge that refuses the open because one already exists resolves to that
   request too. The request opens on the push target's repository as
   described under *Pull request*. It is linked to the thread, and the toast
   has a **View** action.

**The chain is pinned.** Each step carries the branch and latest commit
shown when you confirmed it. A push or pull request also carries the remote
and push URL, and a pull the URL it fetches from where that is another one. When
that one changed, rein stops and names the new one. The pull request names its destination repository (see *Forks*).
A commit-only chain ignores remote changes. When a commit succeeds, the next
step expects that exact commit, even if a hook created another one after it.

The daemon reserves the checkout for one Git action at a time and checks
the pin before staging, committing or pushing, including after looking up a
fork's parent. A changed branch or tip returns a conflict. If Git cannot
read the configuration used to decide where to push, the action stops.
If the checkout changed after staging, review the index before trying again.

A status with `head_commit` supports this check. An empty value means the
branch has no commits yet. Older apps can still send a pin without the
commit id. The daemon checks the branch and any named remote and URL, then
guards against changes during the action. A request without a pin starts
from the checkout as the daemon finds it.

**Nothing goes on unseen.** The push question, the panel and the pull request
dialog hold the status they were opened with. When the branch, its latest
commit or the place a push goes to is another one by then, they say which,
turn their buttons off and offer **Look again**, which shows the workspace as
it is now. What you typed is kept. Changed files of the same commit are simply
shown: a commit takes the files as they are when it is made. A chain that
waited for a message goes on after another look at the same branch and remote;
on another one it ends, and the panel offers its own buttons. If the daemon
refuses a step because the workspace moved, the toast says what changed and
offers the same look, never a retry. The panel's own Commit, Push and Commit &
push carry the same pin.

The panel, the push question and the pull request dialogs name the branch, the
short commit and the whole address a push goes to; the button says it in its
tip. After **Look again** the panel shows both, before and now, until the next
press: an amended commit or another push address changes no count.

Without one confirmed address nothing is pushed, and the panel says why: no
remote, several and none chosen, or a remote whose single address could not be
confirmed, such as one with two push URLs.

A press is decided when it begins. If the commit, the place or the files
change while a button is down, letting go does nothing and rein says so. A
held Enter is one press.

With a daemon that names no commit, branch and remote are checked as before.

The chain stops at the first step that fails. The toast names the step
(*Commit failed*, *Push failed*, *Could not open the pull request*), quotes
git's or the forge's message, and says what had already finished ("Committed
abc1234; it was not pushed."). Nothing finished is undone, and nothing after
the failure runs. The status is read again after every chain.

Off the happy path, three things hand over to a dialog instead of guessing:

- **No base.** The push remote names no default branch, so the target is the
  person's call. The commit and push stay; the **Create pull request** dialog
  opens for the rest, on the push target's repository and with the chain's
  pin. (It also opens if a daemon older than the fallback returns no pull
  request text.)
- **No message from an older daemon.** A daemon that predates the fallback
  answers empty when generation is off; the panel opens with the chain's own
  button (for example **Commit, push & PR**), *Include unstaged changes* on, a
  line saying why, and **Open settings**. Nothing has run yet.
- **Pushing the default branch.** A chain that would push the default branch
  (only **Commit & push** or **Push** can) asks first, as T3 Code does. When a
  pull request can be opened from here, the question also offers **Create
  branch & open PR** (see *A new branch from the default branch*).

Each belongs to the thread it is about. Opening another thread closes the push question, and nothing has
run. A chain already running goes on in its own thread, on the computer it began on: the button shows its
step again when you come back, and no second git action starts beside it. If it then needs a message or a
title, a notice names the thread, and the dialog waits there. What you typed in the pull request dialog or
as a new branch's name is kept for the thread until it is used; Cancel on the push question forgets the
name.

### A new branch from the default branch

Threads on the project's own checkout usually start on `main`, where a pull
request has nothing to open from. **Create branch & open PR** in the question
above switches the workspace to a new branch and runs the rest from there:
commit (when there is something to commit), push, pull request.

- The name is suggested by the daemon (status `suggested_branch`): the branch
  prefix from Settings → Worktrees and the thread's title, with a number when
  the name is taken here or on the push remote. It can be edited; a name git
  would refuse, or one that is taken, is refused before anything changes.
- The switch is `git checkout --no-track -b <name>` at `HEAD`, so hunks chosen
  with `git add -p`, unstaged edits and new files stay exactly as they are. It
  works before the first commit too.
- Commits `main` had not pushed go along. The local `main` is not reset: it
  keeps them, and the question says so.
- It is refused during a rebase, merge, cherry-pick or revert, on a detached
  `HEAD`, and while another thread's turn runs in the same checkout, since the
  agent there would go on on another branch.
- The chain that follows is pinned to the new branch, so nothing it writes can
  reach `main`. When the branch cannot be created, nothing runs.
- The new branch must push to the remote and address the question named. A
  setting of `main` alone (`branch.main.pushRemote`) does not come along, and
  git would fall back to `origin`. rein then stops after making the branch,
  names both places and commits nothing.

### Pull

**Pull** (`GitPull`) fetches the remote branch the workspace pushes to and
fast-forwards to it, and does nothing else: no merge commit, no rebase, and no
stash, whatever `merge.autoStash` says. It is refused, with the reason, when
the branch has diverged, during an operation, on a detached `HEAD`, and while
any turn runs in the checkout. Local edits do not stop it unless the new
commits touch the same files, ignored ones such as `.env.local` included; git
then refuses and its message is shown. Nothing moves either when another branch or
commit is checked out, or an operation started, by the time the fetch is done. The
button offers it for a clean branch,
the menu also with uncommitted changes.

"Behind" is counted from what was last fetched, so when the window regains
focus or the git menu opens, the app shows the status at once and asks the
daemon to fetch behind it (`GitFetch`). The daemon fetches only the branch the
workspace pushes to and that remote's default branch (no tags, no submodules,
`FETCH_HEAD` untouched), at most once a minute per branch for every thread and
window together. A fetch that fails says nothing and doubles the wait, up to 32
minutes; the status keeps what git last knew.

These fetches never move the remote-tracking refs, because
`git push --force-with-lease` takes those for what the person or the agent has
seen. They go to refs of rein's own under `refs/rein/remote/`, which the status
counts against until a real fetch, a push or Pull moves the remote-tracking ref.
Your own `git status` therefore still says what git itself last fetched.

A daemon older than these actions does not send `can_pull` or
`suggested_branch`, and the app then offers neither.

### When the status is read

The status is re-read when the thread's activity changes (after a short
settle), when the window regains focus, when the chevron menu opens, after
every chain, and at once when the daemon says that a git action in another app
changed the workspace. Such a hint also asks the forge, and an older read
still on its way is dropped. After a reconnect the status is read again, since
hints are not repeated; a daemon without them leaves the rest as it was. The forge is asked again when the branch or push remote changes,
when the window regains focus, when the menu opens and after a chain; never on
a timer. An answer read for another branch is never shown: until the forge
answers for the branch now checked out, the button waits rather than offering
a shorter chain that would silently skip the pull request. On the phone there
is no button; the thread menu opens the panel.

## What the panel shows

- the checked-out branch, and its upstream when it has one;
- how many commits the branch is **ahead** of and **behind** its upstream;
- the exact counts of **staged**, **unstaged** and **untracked** changes, with
  up to 100 paths in each list (the count stays exact when the list is capped),
  each with a checkbox (see *Choosing files*);
- a rebase, merge or cherry-pick that is in progress, which blocks a commit.

## Commit

The message field is yours. **Generate** can fill it from a model, but it never
commits; only **Commit** does.

**Include unstaged changes** decides what is added to the index before the
commit:

- off — the commit records what is already staged;
- on — tracked changes and new files are staged first.

What you type and choose is kept for the thread, in memory, until a commit
takes it: closing the panel, opening another thread or a hook that rejects the
commit does not lose it. When a chain's commit fails with a message you wrote,
the toast's **Edit message** opens the panel again with that message, git's
reason and the same chain.

### Choosing files

Every listed path has a checkbox, all on. Taking some out commits only the
rest, and **Generate** describes only those. A path listed as both staged and
unstaged is one choice. The choice belongs to the branch it was made on: once a
fresh status names another one, every file is ticked again, and the panel names
those you had left out. It goes along to a branch rein makes for the same
changes.

A file you left out is never taken without a word. When the list is cut short,
or the daemon is too old to take a choice, **Commit** and **Generate** wait:
go back to **Only staged files**, when those are all listed, or **Take every
file**. The git button commits everything, so while a file is left out it opens
the panel instead, and the rest of its steps run from there. That holds for a
file that has no changes just now as well: it can have some again by the commit.

A commit forgets the message and the choice it was sent with. What you type
while it runs is kept for the next one, and so is a message in the panel when
the git button wrote its own.

- Without **Include unstaged changes** only the staged files are on offer.
- A commit of chosen files takes each file whole (`git commit --only`), so a
  file that is only partly staged is marked, and the panel says so when it
  would be committed.
- A staged rename commits both its names (status `staged_renames`).
- Only what is ticked is committed. Some files cannot be separated: a new file at the
  old path of a chosen rename, or of a chosen deletion while unstaged changes are off
  (git would commit it in place of the deletion), and a file and a folder that took each
  other's place (git takes everything in the folder for the file, and a file drops what
  the folder held). The panel names the file that would come along and offers neither
  **Commit** nor **Generate**. Tick it too, commit every staged file without unstaged
  changes, or everything.
- A file you took out of git but kept, ignored from now on (`git rm --cached`), cannot be
  committed by choice either: git takes no ignored file. The panel says so. Commit every
  staged file without unstaged changes, or everything.
- The daemon checks this itself, whatever the panel knew: before the commit it asks git
  what exactly would be recorded, and refuses, with the staging put back, when that holds
  a file that was not chosen. **Generate** describes only chosen files, by the same check.
- A file that a `pre-commit` hook stages is committed as well, chosen or not, as with git
  in a terminal.
- When a list is cut at 100 paths, files cannot be chosen: the ones not shown
  would silently stay behind. The panel says so.
- Files taken out stay out across a refresh and a failed commit. A file that
  appears later is in.

### When a commit is refused or fails

A commit is refused, with the reason, when a rebase, merge or cherry-pick is in
progress (that is named first, even though a rebase also leaves a detached
`HEAD`), when the workspace has a detached `HEAD`, or when the index is empty.
A `git revert` that stopped on a conflict or has more commits to go is refused
the same way (the panel does not name it beforehand); one prepared with
`git revert --no-commit` commits.

A file whose merge conflict still has its markers is never committed. `git
add` marks a conflicted file resolved whatever it holds, and a conflict from
`git stash pop`, `git merge --squash` or `git cherry-pick -n` leaves no operation
in progress to notice. So before staging, rein reads each unmerged file the
commit would take, and refuses, naming the files, when one has both a
`<<<<<<<` and a `>>>>>>>` line. A `=======` line alone is ordinary text.

When a commit fails, rein tries to undo only its own staging. If a hook
staged another file, rein can keep that file staged and restore the hunks
you chose in the first one. Newer staging on the same path takes precedence.
If the branch moved, the index is locked or a comparison is inconclusive,
review what is still staged before trying again. Without hooks, rein compares the
index after staging with the latest index. Where a hook could stage files
or reject the commit, a private staging preview uses Git's normal path and
mode handling with hooks off. Only the real add runs clean filters such as
Git LFS. Where a filter prevents the preview,
rein leaves staging alone after a failure.

When rollback is incomplete, even if a hook reset the index to a new HEAD,
the error includes the saved original index
and a command to inspect it in the checkout. rein keeps up to three per
checkout in its data folder for four weeks. It never installs one by itself.
This also protects partially staged files when you leave **Include unstaged
changes** off. If rein cannot preserve the existing index, the commit stops
before any staging or hooks. A new repository with no index yet can make
its first commit as usual.

A hook can amend a commit after Git creates it. rein records the original
ID in the branch reflog, even where reflogs are normally off. If the branch
has moved on, the commit still succeeded and a push of that ID stops.

A whole-index commit stops if Git reports a name that the dialog cannot
display as UTF-8. The error names the folder. Rename the file or use Git to
commit it directly. A new branch must still start at the confirmed tip.
If a checkout hook switches away from it, the chain stops before publishing.

A message line such as `#123` survives even when Git normally strips comments.
Rein asks Git how it would interpret your comment prefix and switches to
whitespace cleanup only when Git would remove text you entered. On Unix a
space at either end of a selected file name is part of the name.

The status, generated messages and branch review show submodule commit
changes even when `diff.ignoreSubmodules=all`. The diff shows the old and
new commit IDs. Uncommitted edits inside the submodule belong to its own
checkout.

A message that **Generate** is still writing goes into the panel only while nothing
newer took its place: typing, a commit and another **Generate** each drop it. Closing
the panel does not.

When the new status cannot be read after a commit or push, the answer describes
the write itself and the next refresh corrects the rest. If the remote address
changes during a push, check both destinations before trying again. The push
may already have landed.

Git runs your hooks for the real commit and push. The pre-push hook
receives the remote name and URL as usual. The first field on each input line
for the branch is now the full commit ID, in place of the local branch name.
The second field still carries the same ID. Hooks that need the destination
branch can read the third field. A hook that fails stops the commit, and its last lines are
shown in the panel. A slow hook (a test suite, lint-staged) or an LFS clean filter
is never cut off at a short deadline: one 30-minute guard against a process that
never ends covers the whole commit request (staging, hooks and any wait for a
lock), and the panel waits that long, plus two minutes for the result. A
post-commit hook that leaves a process running (a watcher started with `&`) no
longer makes a commit that landed look failed (ADR-208). An app from before this
change still gives up after 200 seconds; a commit can still land after that, and
the next refresh shows it.

A request that names `paths` commits only those files (a folder's name chooses none of
the files in it): rein stages nothing else,
uses `git commit --only`, and leaves work staged for other paths in the index. Its
"nothing to commit" answer and the diff sent to a model cover exactly the paths
named, never a change staged elsewhere. The message input compares `HEAD` with
those paths' working-tree content, which is what `--only` records, so an edit
that was never staged is still described.

Messages and paths are never handed to git as options. The message is the value
of `-m`; path selection is validated as workspace-relative (no absolute paths,
no `..`, no names shaped like `--flag` or `:(magic)`), passed after `--`, and
parsed with `--literal-pathspecs`, so a file named `--amend` is only a file.
A selection stays on the command line while it fits: 16 KiB of paths on
Windows (which allows 32,767 characters in all), counting the commit message
too, and 256 KiB elsewhere. A longer one goes to `git add` and
`git commit --only` on their input as NUL-separated pathspecs
(`--pathspec-from-file`, git 2.26 or later), still literal, and the diffs that
check and describe it are read in batches that each fit, merged back into one
answer with each file once in git's order. rein reads the git version once.
On an older git, a selection that long is staged in batches and committed as
the whole index when nothing outside it is staged; with other changes staged
the commit is refused before anything is staged, naming the git version.

## Push

The destination shown for a push must be the only one Git will write to.
If a remote has several push addresses, choose a remote with one destination.
rein checks the resolved addresses again before a push. Pull checks the
fetch address before and after fetching. If that address differs from the
push address, Pull needs a separate confirmation of the fetch address in
the request. Refresh Git status and update older apps to send it.
Restacking uses the same check and checkout reservation. Opening
a pull request holds the reservation until the forge answers.

**Push** publishes the current branch under its own name on the push remote:
an explicit `branch.<name>.pushRemote`, then `remote.pushDefault`; else the
branch's remote when the branch tracks the same-name branch there (git's
`simple` rule); else `origin`; else the branch's remote; else the only remote.
A `feature` cut from `upstream/main` (the `gh repo fork` layout) therefore
pushes to `origin`. An explicit value that is not a remote of the workspace
(`.`, a URL) is refused rather than guessed around. It always names one
non-forced refspec,
`<checked-commit>:refs/heads/<branch>`, so `push.default=matching` cannot move
other branches and a `remote.<name>.push` beginning with `+` cannot force-update
anything. A branch that tracks nothing, or tracks a branch on the push remote
(cut from `origin/main`), gets `<remote>/<branch>` as its upstream, because
the panel's button always asks for it; a branch that tracks another remote
(`feature` tracking `upstream/main` in a fork) keeps its upstream, so a push
never rewrites a tracking someone chose on another remote. Git pushes the checked
commit through the named remote. Rein checks for one effective push address
immediately before and after the push. Every push covers the named parent branch alone, including pushes before
a pull request. Rein refuses mirror remotes and disables automatic tag publication.
If Git's on-demand recursion would publish submodule commits too, publish
those separately first. The dry run before opening a
pull request asks the named remote, including its `pushurl`, `pushInsteadOf` and
`insteadOf` rules. It never reads
`<remote>/<branch>` or whatever upstream a branch happens to track (the panel's
ahead/behind counts still follow the branch's tracking upstream): a branch that
tracks `origin/main` is still published as `origin/<branch>`. The check is a dry run without hooks or
submodule recursion, so it has no side effects. The push result names the
remote branch it wrote (sent as `upstream`, the protocol 1 key, so an older
client still reads it); the branch's tracking upstream is set only when the
request asked for it (`set_upstream`), and never moved off another remote. A push is **never forced**
(only a [stack restack](forges.md#pull-request-stacks) replaces published commits): when the
remote has commits the branch does not, the panel says so and asks you to pull
or rebase. A rejected credential is reported as a credential problem, not a
generic failure. Rein hides passwords, URL queries and HTTP user names, which
can contain tokens. SSH user names stay visible, since changing the login can
send a push to a different home directory. Changing only the SSH login also
requires a fresh confirmation. A URL git prints with raw
whitespace inside its quoted field is replaced whole: no real URL contains raw
whitespace, and splitting at it would leave the rest of the token in the
message.

### When another git is busy

Agents run git in the same repository, so a commit can find the index lock
another git holds. rein tries again up to five times, 100 ms apart, then
answers "Another git process is using this repository" with the lock file git
named (a `conflict` error). When another git changed a ref the command was
updating, the answer says so instead ("changed <ref> at the same time"). rein
never deletes a lock. Before each new try it checks that the branch and its
commit are unchanged and that no rebase, merge or cherry-pick started. Those
checks get only what is left of the commit's time, and no new try starts once
none is. For a
commit of the whole index, rein also checks that nothing is staged outside
the workspace and that the staged changes are identical. If another process
stages even one more line in the same file, rein stops so you can review it.
Only git's own refusal before any hook ran is tried again. A hook
that fails, even with a lock message, runs once and is reported with its
output.

Passive status reads wait briefly for a busy index and then show a read-only
status with the path of the lock. Wait for Git to finish. If a crash left the
lock behind, check that no Git process is using the checkout before removing
the named file yourself and refreshing. rein never removes it.

Status checks use a private copy and never install it. A later check can
reuse a verified copy while the real index is unchanged. Git checks file
metadata again on every read. Explicit
commit and review reads can still publish a verified stat refresh (ADR-207).
Apps that subscribe to status updates hear when another Git switches the
branch or releases the checkout's index lock, including in a linked worktree.
A commit in rein also refreshes open diffs against HEAD. Where the checkout
has a HEAD reflog, rein watches it for commits made in a terminal.
If the system cannot watch that folder, refresh on focus still works.

Pre-push hooks have the same 30-minute safety limit as a commit. You can
close the dialog while Git runs. The app and daemon must both support the
longer wait. An older app keeps the 180-second push limit. After a lost
reply the app reads status again. Check the remote branch
before retrying an interrupted push.

A push is never tried again by itself, because a second try would push
whatever the branch names by then and run the pre-push hook again. If the
connection breaks off during a push, rein says the push may or may not have
reached the remote, so you can check before pushing again. A push never waits
on a password or an ssh prompt and gives up on a stalled HTTPS transfer (see
[worktrees.md](worktrees.md#network-git)).

## Pull request

**Create pull request…** detects the forge remote from the workspace, then
offers a title, a description, a base branch and **Open as a draft**. The base is
the repository's default branch when git reports one; when it does not, the field
is left empty and the panel asks you to name the target rather than guessing
`main`. **Generate** fills the title and body and does nothing else.

The daemon asks the remote whether the push would update anything, then pushes
first when `<remote>/<branch>` is missing or does not name the local `HEAD`. The
question is a dry run of the exact refspec and remote the real push will use, so
a separate `pushurl` or an `insteadOf` rewrite cannot make it ask a different
repository. It does not trust the local remote-tracking ref: a branch deleted on
the forge leaves a stale `refs/remotes/<remote>/<branch>` until a prune, and the
pull request would otherwise name a head branch that no longer exists.
The check runs no hook, including a submodule's
(`--no-verify` and `--recurse-submodules=no`): it cannot block or delay the
open, and it cannot push an unpublished submodule commit as a side effect. When
the branch does need a push, the real push runs the pre-push hook as usual, and
a hook that fails stops the open exactly as it stops a push from the panel.
Then it asks the forge to open the
request. On GitHub, Bitbucket
and Azure DevOps the draft flag travels in its own field; GitLab and Gitea have
no such field on the create request and mark a draft with a `Draft:` or `WIP:`
title prefix (a title that already carries one is sent as it is). The remote check has up to 30 seconds, the push up to 30 minutes and
the forge request up to 220 seconds including rate limits. The dialog waits
up to 36 minutes. Older apps keep the previous 220-second total budget,
including at most 160 seconds for the push. Check both
the branch and the pull request before trying again. An ordinary request — a viewer, a
repository lookup, a list — keeps the older timing: a documented rate-limit
reset is waited out before the transfer's timeout starts, so a reset longer than
one transfer does not fail it, and only a wait beyond a minute is refused. The
dialog cannot submit twice. A PR
opened this way is linked to its thread, so the header badge, the PR page and a
watch all find it. Opening a request is never done silently from Generate.

## Generated messages

Settings → Source control → **Commit & PR messages** picks **Off**, **Coding
agent** or **Text generator**, and accepts optional custom instructions. It is a
separate setting from the title model, so titles and messages can use different
models.

**Off** starts no job: Generate leaves the field empty and no model runs. A
coding agent runs once, non-interactively, with the same Claude Code flags as
title generation (no tools, no MCP servers, no user configuration, an empty
working directory). A text generator is one already configured under Settings →
Providers → Text generators.

What leaves the machine is only what the request needs:

- **Commit message**: the diff that would be committed, capped at 12,000
  characters, plus up to 20 recent commit subjects. The files are planned from
  `git diff --numstat` first: a binary file, a file with more than 1,500
  changed lines (a lockfile rewrite, a generated dump) and anything past 4,000
  changed lines in all are listed by name with their line counts, never read.
  The patch read itself keeps at most what the message can use (about 49 KB)
  while git's output is drained, so a one-line minified file costs no more.
  With *Include unstaged*
  on, the diff is taken against `HEAD`, and untracked files are listed by name
  only — their contents are never read or sent. A request that names paths also
  diffs against `HEAD`, limited to those paths, because the commit records their
  working-tree content.
- **Pull request**: the commits on the branch against the base (subjects and
  bodies, capped at 8,000 characters) and `git diff --stat` for the same range
  (capped at 4,000 characters).

Both are wrapped once in `<untrusted_request>` tags, exactly like a title
prompt, with any spelling of the closing tag escaped. Custom instructions are
trusted text and are appended to the instruction, not to the repository data.
A provider or CLI failure is shown in the panel and leaves the field as it was.

Nothing is committed, pushed or opened by generation itself. The git button
uses the same two requests for its commit and pull request steps, with
`fallback: true`; it commits or opens only because the person clicked it. The
default mode is **Coding agent** following the thread's own agent (the title
default too), so out of the box one click runs the whole chain; with the mode
Off, or a thread whose agent rein does not run for text, the button's words are
the plain ones described under *The git button*, and the panel's **Generate**
still leaves the field empty.
