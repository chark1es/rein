# Committing, pushing and opening a pull request

A thread's header has a **git button**: one click runs whatever the branch
needs, like T3 Code's git action. Its chevron lists each step on its own, and
the thread menu's **Commit, push and PR…** opens a panel with the full status
and a message field. Every branch, count and path is `git`'s answer from the
host that runs the thread. There is no cached guess and no sample row.

## The git button

The button reads the workspace's status (and, for a pull request, the forge)
and offers one action:

| Workspace | Button |
| --- | --- |
| uncommitted changes, a forge account, no open PR, not the default branch | **Commit, push & PR** |
| uncommitted changes, otherwise | **Commit & push** |
| uncommitted changes, branch behind its upstream or no remote | **Commit** |
| clean, commits the remote lacks, a PR is possible | **Push & create PR** |
| clean, commits the remote lacks, a PR is open or not possible | **Push** |
| clean, pushed, commits ahead of the default branch, no PR | **Create PR** |
| clean, a PR is open for the branch | **View PR** |
| detached `HEAD`, a rebase/merge/cherry-pick, diverged, behind, no remote, nothing to do | off, with the reason on hover |

"Commits the remote lacks" is `ahead` of the upstream, or, for a branch that
was never pushed, `ahead_of_default`: the commits `HEAD` has that
`origin/<default>` (or the local default branch) lacks. A branch with none is
not offered a push or a pull request. The open pull request comes from the
forge (`by_branch` on the detected repository); a lookup that fails or has no
signed-in account only removes the PR step, and the menu says why.

One click runs the chain step by step, and the button shows the step it is on
(*Writing commit message…*, *Committing…*, *Pushing…*, *Writing pull
request…*, *Opening pull request…*):

1. **Commit**: the message is generated from the diff (see *Generated
   messages* below), then tracked changes and new files are staged and
   committed. Hooks run.
2. **Push**: the branch is pushed with an upstream, exactly as **Push** in the
   panel does.
3. **Pull request**: the title and body are generated against the default
   branch, and the request is opened as described under *Pull request*. It is
   linked to the thread, and the toast has a **View** action.

The chain stops at the first step that fails. The toast names the step
(*Commit failed*, *Push failed*, *Could not open the pull request*), quotes
git's or the forge's message, and says what had already finished ("Committed
abc1234; it was not pushed."). Nothing finished is undone, and nothing after
the failure runs. The status is read again after every chain.

Three things hand over to a dialog instead of guessing:

- **No message.** Generation is off, or the model wrote nothing (a thread
  whose harness has no supported coding agent and no text generator). The
  panel opens with the chain's own button (for example **Commit, push &
  PR**), *Include unstaged changes* on, a line saying why, and **Open
  settings**. Nothing has run yet.
- **No pull request text or base.** The pull request generation wrote no
  title, or the repository has no default branch. The commit and push stay;
  the **Create pull request** dialog opens for the rest.
- **Pushing the default branch.** A chain that would push the default branch
  (only **Commit & push** or **Push** can) asks first, as T3 Code does.

The status is re-read when the thread's activity changes (after a short
settle), when the window regains focus, when the chevron menu opens and after
every chain. The forge is asked again only when the branch changes or after a
chain, because each answer is a round trip to it. On the phone there is no
button; the thread menu opens the panel.

## What the panel shows

- the checked-out branch, and its upstream when it has one;
- how many commits the branch is **ahead** of and **behind** its upstream;
- the exact counts of **staged**, **unstaged** and **untracked** changes, with
  up to 100 paths in each list (the count stays exact when the list is capped);
- a rebase, merge or cherry-pick that is in progress, which blocks a commit.

## Commit

The message field is yours. **Generate** can fill it from a model, but it never
commits; only **Commit** does.

**Include unstaged changes** decides what is added to the index before the
commit:

- off — the commit records what is already staged;
- on — tracked changes and new files are staged first.

A commit is refused, with the reason, when a rebase, merge or cherry-pick is in
progress (that is named first, even though a rebase also leaves a detached
`HEAD`), when the workspace has a detached `HEAD`, or when the index is empty.
Hooks run for the real commit and the real push: rein never passes
`--no-verify` to them. A hook that fails stops the commit, and its last lines are
shown in the panel.

A request that names `paths` commits only those paths: rein stages nothing else,
uses `git commit --only`, and leaves work staged for other paths in the index. Its
"nothing to commit" answer and the diff sent to a model cover exactly the paths
named, never a change staged elsewhere. The message input compares `HEAD` with
those paths' working-tree content, which is what `--only` records, so an edit
that was never staged is still described.

Messages and paths are never handed to git as options. The message is the value
of `-m`; path selection is validated as workspace-relative (no absolute paths,
no `..`, no names shaped like `--flag` or `:(magic)`), passed after `--`, and
parsed with `--literal-pathspecs`, so a file named `--amend` is only a file.

## Push

**Push** publishes the current branch under its own name on the forge remote
(`origin` when it exists, otherwise the branch's configured remote, or the only
remote). It always names one non-forced refspec,
`refs/heads/<branch>:refs/heads/<branch>`, so `push.default=matching` cannot move
other branches and a `remote.<name>.push` beginning with `+` cannot force-update
anything. A branch without one gets `origin/<branch>` created, because the
panel's button always asks for it. The decision to push is a dry run of that
same push against the named remote, which resolves its `pushurl` and any
`insteadOf` rewrite exactly as the real push does; it never reads
`<remote>/<branch>` or whatever upstream a branch happens to track (the panel's
ahead/behind counts still follow the branch's tracking upstream): a branch that
tracks `origin/main` is still published as `origin/<branch>`, and a fork with
two remotes pushes to `origin`. The check is a dry run without hooks or
submodule recursion, so it has no side effects. The push result names the
remote branch it wrote (sent as `upstream`, the protocol 1 key, so an older
client still reads it); the branch's tracking upstream changes only when the
request asked for it (`set_upstream`). A push is **never forced**: when the
remote has commits the branch does not, the panel says so and asks you to pull
or rebase. A rejected credential is reported as a credential problem, not a
generic failure, and any credential-shaped text git prints — including the
userinfo or query of an echoed URL — is redacted. A URL git prints with raw
whitespace inside its quoted field is replaced whole: no real URL contains raw
whitespace, and splitting at it would leave the rest of the token in the
message.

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
pull request would otherwise name a head branch that no longer exists. It also
names every destination, so a branch up to date on one remote but missing on
another is still pushed. The check runs no hook, including a submodule's
(`--no-verify` and `--recurse-submodules=no`): it cannot block or delay the
open, and it cannot push an unpublished submodule commit as a side effect. When
the branch does need a push, the real push runs the pre-push hook as usual, and
a hook that fails stops the open exactly as it stops a push from the panel.
Then it asks the forge to open the
request. On GitHub, Bitbucket
and Azure DevOps the draft flag travels in its own field; GitLab and Gitea have
no such field on the create request and mark a draft with a `Draft:` or `WIP:`
title prefix (a title that already carries one is sent as it is). The lookup,
the push and the forge call share one 220-second budget — the lookup may use at
most 30 seconds and the push at most 160. The forge call gets whatever is left
and includes its wait for a rate limit in that time: a wait the remaining budget
cannot cover fails at once with "rate limited; try again in Ns" instead of
outliving the dialog's 240-second wait. An ordinary request — a viewer, a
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
  characters, plus up to 20 recent commit subjects. A binary file appears as
  git's `Binary files … differ` line, never its bytes. With *Include unstaged*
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
uses the same two requests for its commit and pull request steps; it commits
or opens only because the person clicked it. The mode is **Off** until someone
picks one, so out of the box the button's first commit opens the panel for a
message (see *The git button*); with a mode picked, one click runs the whole
chain.
