# Reviewing diffs

The IDE's diff pane answers four different review questions. The picker in the path bar chooses
which one; the daemon reads every answer from git in the thread's working tree. Nothing is cached
from a previous mode and no list is invented.

| Source | What it compares |
|---|---|
| **Uncommitted** | One file against its `HEAD` blob. |
| **Turn** | One file against the snapshot the daemon took when the agent turn first touched it. |
| **Branch** | The working tree against the merge base of a base branch and `HEAD`. |
| **Commits** | One commit against its first parent; a root commit against the empty tree. |

## Branch review

`Branch` shows the work on this branch, not the base's newer commits. The daemon resolves the base
in this order:

1. the default branch (`refs/remotes/<remote>/HEAD`) of the remote the branch tracks
   (`branch.<name>.remote`), else of `origin`, else of the first remote by name;
2. that remote's `main`, then `master`;
3. a local `main`, then a local `master`.

A `refs/remotes/<remote>/HEAD` that no longer resolves to a commit (its branch was deleted or never
fetched) is skipped, and the search continues with that remote's `main` or `master`. With no base at
all — no remote, no `main` or `master`, or an unborn `HEAD` — the pane says why and offers **Compare
with HEAD**, which switches to Uncommitted. Choose another branch from the base picker, too. The
picker offers every local and remote-tracking branch the repository has. A daemon that can list them
in pages is asked as the picker opens: type to search all of them, with the base in use, the default
and the checked-out branch always at the top. An older one sends the whole list, which is loaded
for the repository, not for the file, so a slow one still arrives after the file list and the diff
are on screen. The daemon resolves the default to a branch name and the pane keeps that name, so
reviewing against the default and picking that same branch by name are one comparison.

The file list comes from `git diff` against the merge base plus untracked files. It shows the git
status letter, added and removed line counts, and the old path for a rename. Like every list in
IDE mode it stops at 2,000 files and says when it did. Untracked files stop at the same cap; the
daemon stops reading `git ls-files` at the first entry inside the pane's workspace past that cap
and then ends git. In a workspace below the repository root, paths outside it are skipped, so the
scan may read further down the listing before it has enough of the workspace's own entries; the
list itself never grows past the cap. An untracked file has no git numstat, so the daemon reads it
to count lines, within a 2 MiB budget for the whole untracked pass. Files past that budget are
still listed with `no counts`; a binary or unreadable file is marked `binary`. Neither is shown as
an empty added file.

## Commits

`Commits` lists the newest 100 commits in `merge-base..HEAD`, newest first. Selecting one shows its
changed files and their diffs against its first parent. A merge commit is never compared with both
parents: work that came from the second parent belongs to the commit that authored it. A root
commit compares against the empty tree, so every file reads as added. A rename is followed to its
old path in the parent, so moving a file reads as a rename with a real diff, not as a deletion plus
an addition. A commit review reads the commit's two blobs; a large working copy does not affect it.

The commit range reuses the base chosen for Branch, or the repository default when none was chosen.
The diff header names that base (`since main`), so a review against a non-default base is never
implicit.

In a shallow clone the oldest commit has no parent object. Selecting it says that the parent is not
in the clone instead of pretending every file was added; fetch more history and try again.

Commit ids are validated before git sees them: full or abbreviated hex that resolves to a commit in
this repository. A tag or branch *name* is refused — paste the commit it points at — while an
annotated tag's object id is peeled to the commit it names, and an option-looking string never
reaches git.

Both wider scopes re-read their lists when you enter them, and the **Refresh** button in the diff bar
reads the branch and commit lists again. A commit the agent made a moment ago appears without a
reload. Refresh keeps the file a list that is still out was started for, as a base or commit change
does; it never moves the review back to the file from before the load.

## The diff follows the file

While the pane is open, a change on disk to its file reads the diff again about a third of a second
later, in place: the old lines stay until the new ones arrive, and the scroll position, the
selection and a comment being written stay too. In Branch, the file list is read again with it. A
commit changes no file in the working tree, so an Uncommitted diff is also read again when the
thread goes quiet after doing something. A commit's own diff never changes and is left alone, and
anything you pick meanwhile wins over the reread.

## Review comments

Select a line in any diff mode. Shift-click or Shift+Arrow extends the range. Press `Enter` (or
`c`) to write a comment; `Escape` in its box, or Cancel, gives it up. `Escape` on a line closes only an
empty one. Added lines are commented on the new side, removed
lines on the old side, and a mixed range reports the side where it has line numbers.

A comment sits inline under its line only while the pane shows the diff it was written on. It
remembers the scope it was written against — the turn's id, the commit's sha, the resolved base's
name — rather than the label printed above the diff. That label is display text for people to read;
the daemon prints a short one (the trailing characters of a turn's id, a commit's short sha, the
base's name), and it may repeat or change without moving a comment. The full request is what
matches. When the file changes, a comment, or the one you are writing, moves with the lines it quotes to
where the same lines are now, the nearest ones when there are several. When they are gone, it moves to
the list below the diff with its text and quote. A comment on only a brace or a blank line stays at its
number or moves to that list, since the same line is found all over a file.
A branch comparison has one key whichever way its base was chosen: asking for the default
and picking the branch that default resolved to are both keyed on the resolved name, so a comment
stays inline when you switch between the two. The source names itself in the comment: `turn
0192f0c1` for a turn, `branch vs main` for the branch review, `commit 1a2b3c4` for a commit and
`uncommitted (HEAD)` for the working tree. A comment written during one turn therefore stays with
that turn and is not drawn on another turn's diff. Comments for the same file but another scope (or
on lines the diff does not show) are listed below the diff with the source each was written in,
so nothing is silently moved to a line it never described. Edit or delete one in place. The pane
header counts the thread's pending comments, so switching files or modes never hides one. A comment you
are still writing waits on its file and scope while you look at others, and so does an unsaved edit of a
saved one. All of these are kept on this device until you send or delete them, so a reload or a
restart brings them back ([what is kept](#what-is-kept-on-this-device)); diff contents are always
re-read from git. Two windows on one thread show the same comments, and only one of them can send each. It
then goes from both. Words you typed in the other one and did not save stay there as a comment of their own.
If this device's storage does not say which window has a comment, it stays where it is: press **Send to
agent** again, or **Add anyway** in the notice, which can put it into two drafts.

**Send to agent** appends one plain-text context block per comment to the thread's composer draft:

```
Review comment · src/auth/session.ts · new side, lines 12–13 · branch vs main
> 12 + const now = clock.now();
> 13 + expect(now).toBe(fixed);
Comment: Use the injected clock here.
```

It writes the draft and nothing else. The composer shows the text, and nothing reaches the agent
until you press Send. The comments then leave the pane. One whose edit is still open goes as the edit reads.
Their kept copies go only once the draft is stored, so a restart in between loses neither.

While an input method composes a word, its own `Enter` and `Escape` never add, save or drop a comment.

## What is kept on this device

Unsaved file edits and review comments you have not sent are kept on this device, for the computer
and workspace (or thread) they belong to. After a reload or a restart, open the IDE again and they
are there once the computer answers.

- **An edit never overwrites a newer file by itself.** It comes back as an unsaved tab and its file is
  read. If the file changed meanwhile, or is no text file any more, the tab says so, and saving asks
  which side to keep, as for any other conflict. If the file already holds your text, the tab is
  simply saved.
- **Another branch is named.** When the folder is on another branch than the one you began an edit on, a
  line above the editor says both.
- **They go when you save, send, close without saving or delete them.** Signing out forgets all of them.
  Only what is open on this device's own computer, or on one paired with it, stays open in the page, and is kept
  again from its next connection on. Removing a computer on this device forgets that computer's, in every window. So does a month
  without a change, also while the app stays open. Changing the edit of a comment counts for the comment.
- **A computer that refuses this device hides them.** The notice after the thread list offers them for
  copying or discarding. After 7 days the version an edit was based on goes, and the lines a comment
  quotes; your words stay. If the computer accepts this device again, such an edit is a conflict.
- **A computer removed from your account on another device** keeps your words here too. The same notice
  says that it is no longer in your account, and offers them for up to 30 days.
- **Some work is not kept:** edits past about 20 million characters in all, storage that is full or
  blocked, a file another window has other unsaved text for, a computer you added over SSH, and
  anything that may hold a secret, by the file's name or by what the text says. It stays in the
  window, and a browser asks before you close or reload the page. It also asks when what you typed a
  moment ago is still being stored. That is rare: it is stored at once when the pointer leaves the page,
  a shortcut begins, or the window loses the focus. The desktop and phone apps have no such question.

## Reading the pane

- A tree row is a keyboard target. `Tab` enters the diff, `ArrowUp`/`ArrowDown` move, `Enter`
  comments, and `Escape` clears the selection.
- The sign column is mandatory: `+` for added lines, `−` for removed ones.
- The path bar names what is on screen: the diff's file while the diff is open, the editor's file
  otherwise. A diff outlives its tab, so closing the tab still shows the file it was comparing. A
  file picked inside the pane (the phone File picker, a Branch or Commits row) stays until you pick
  another one, switch editor tabs, or switch the diff source; switching tabs is what makes the pane
  follow, in every mode. A reply that arrives after a newer pick is dropped, so a slow list never
  replaces a file or source chosen later. The abandoned request's spinner and body go with it:
  picking Branch while an Uncommitted diff is still out shows the Branch list loading rather than
  the old diff, and a newer base or commit never shows the previous comparison's lines under its
  own name. A Branch or Commits tab switch keeps the scope and re-reads its file list when that
  list is still out, so the list is not lost. An older branch-list reply never stops the newer
  read's spinner. A failed read — a dropped connection, for example — clears its spinner and shows
  the daemon's error. Leaving a workspace mid-read and coming back clears the cached spinner, and a
  branch list or diff reply from the workspace you left is ignored: the branch list's generation
  moves with the workspace. A Branch or Commits review that was still loading never reads the
  same list twice when you come back (Commits still re-reads its commit list once, then the
  commit's files once), and reopens the tab it was started for even if the editor has moved
  since: the resumed load already opens that file, so the tab follow does not read the same list
  again. A diff that was opening directly resumes the file it was opening. A base or commit
  change made while a Branch or Commits list is still loading, or the **Refresh** button pressed
  then, keeps that list's tab: the new comparison reopens the tab the read was started for, and a
  round-trip in the middle of it still reads its list once.
- Each line shows two numbers: its line on the old side, then on the new side. A removed line has
  only the first, an added line only the second, so the numbers never jump back across a change.
  The hunk header's trailing label is the nearest line above the hunk that starts a declaration
  (it begins with a letter, `_` or `$`), as git's default is.
- **One counting rule.** Every count beside a file — a turn's change set, a Branch or Commits
  list, an untracked file, the diff bar — follows the rule the pane draws by
  (`crates/rein-daemon/src/fs/line_count.rs`, a port of `apps/ui/src/features/ide/diff.ts`; both
  check `crates/rein-daemon/tests/fixtures/line_counts.json`). Lines are compared without their
  ending: only a CR right before a newline is one, so a LF-to-CRLF conversion changes no line,
  while a bare CR (at the end of a file, say) is text and is drawn as `␍`. Removing or adding the
  final newline changes the last line, which is marked `No newline at end of file`. The lists
  use git's numstat only where it provably is the pane's count: the run that counts a CR change
  and the run that ignores it (which also hides a final-newline change) agree, and the total is
  within the pane's edit budget for the file's size. Lines found on just one side cost no
  budget, so even a large rewrite can keep its unchanged lines (ADR-306).
  Both runs ask git for a shortest diff (`--diff-algorithm=minimal`), whatever
  algorithm the user configured, and a file with a UTF-8 byte-order mark on either side (found
  with one `git grep` per side; git counts the mark, the pane decodes it away) is never taken from
  git. Every other text file is re-counted from its two sides, streamed one file
  at a time from a single `git cat-file --batch` per listing. Every work-tree path the list stats
  or reads is looked up one component at a time without following a symlink, so a tracked
  directory replaced by a link never lets the list read what it points to.
- The pane says what the lines do not show, once each, and the Changes panel uses the same words:
  a line-ending change (`Line endings changed from LF to CRLF`, or how many lines for a mixed file
  whose CRLF and LF lines swapped) in the body when nothing else changed and above the lines
  otherwise; `No changes` for sides that read the same; an empty file that was added or deleted;
  a rename that kept every line (with its line-ending change, if any); and, for a turn with no
  pre-turn snapshot, that there is no earlier version to compare with — with no rows and no
  counts, never drawn as an added file.
- An older daemon may count an entire rewrite in file lists and Changes headers. The IDE
  diff bar counts the lines on screen. A list's counts (a turn's, read
  when the turn was listed) stand in only for a file with no text diff to count. A Branch or
  Commits list kept after switching to Uncommitted or Turn lends nothing to that diff: its rename
  and counts are used only while the diff on screen is the comparison the list describes.
- **Hide whitespace changes** (`¶` in the diff bar, kept per device) compares lines without their
  spaces and tabs, so a reindented block is context, drawn as it is now. Only those two characters: a
  no-break space or a byte-order mark still counts, and so does a final newline. A space inside a
  string is hidden as well. The bar's counts are then of the lines on screen and say so; the file
  list's counts stay exact. A file with nothing else changed says `Only spaces or tabs changed`.
- Syntax colour comes from the grammar the editor uses for the file's extension. A file with no
  grammar, or a side over 512 KiB, is shown plain.
- A long diff mounts its first 2,000 lines, plus 20 lines either side of every commented line and
  of the line the keyboard is on. Each stretch left out is one **Show more** row; a click mounts
  at most 2,000 lines from the start of that stretch and nothing else, so a comment near the end
  of a huge file never mounts everything above it. A hunk header is mounted only with its first
  line.
- **One identity per file.** Each comparison resolves a file once: the path it was renamed from
  (inside the workspace, or none), and whether its earlier side exists, did not exist, or is not
  known (`baseline`: present, absent, unavailable). The diff carries that record (`old_path`,
  `baseline`) and the file list applies the same rename rule, so the two never disagree. A diff
  that carries this record is believed over a list read earlier (the move may have been undone
  since); only an older daemon's diff falls back to the list's rename. An old
  path outside the workspace is never followed: a file moved in from elsewhere in the repository
  is listed and shown as added, counted as a new file, and nothing outside the workspace is read.
  In Uncommitted, a rename staged with `git mv` is followed from the working tree, or from the
  index when the file was rewritten past git's similarity threshold after the move; the bar says
  `was a.txt` in the reader's language, since Uncommitted has no list to show it.
- Known limits. A Branch list compares the working tree only, so a staged rename rewritten past
  git's similarity threshold lists as a deletion and an addition there, while the Uncommitted diff
  of that file still follows it from the index. A listing re-counts at most 200 files, and at
  most 32 MiB of their contents in all; past either limit a file keeps git's count with a CR
  before the newline ignored, which can differ from the diff for a final-newline change or an
  edit past the pane's budget.
- Binary files and files over the 2 MiB read limit say so instead of showing mojibake, in the diff
  body only: the file list, source bar and comment actions stay usable, so another file or source
  is one click away. Both sides of `HEAD` and commit diffs are size-checked before they are read.
- The file list marks a binary or unreadable file as `binary`, and a file the daemon did not read
  for line counts as `no counts`.
- Every failure is the daemon's own message: no repository, no base, no common history, a commit
  that does not exist, or a shallow clone whose parent is missing.

## Editing a file

The IDE's editor saves only when you save, and only what you typed in that file.

- Each tab has its own undo history, like VS Code. Switching tabs keeps it; Undo in one tab never
  brings back another file's text. Switching to another workspace keeps your unsaved edits but not
  the undo history: when you come back, Undo starts from the text the tab holds.
- Text that comes from disk is not an edit. Opening a file, a reload after an agent changed it,
  and **Take theirs** in a save conflict all start that tab's undo history again, so Undo cannot
  bring back an empty buffer or text the file no longer holds. This holds even when the file on
  disk has the same text as your buffer (the agent made the same edit you did): a save based on
  older text would otherwise overwrite the newer file without a conflict.
- Opening a search hit or a file reference in a tab with unsaved edits keeps the edits and only
  moves the cursor to that line.
- A file an agent changes is read again in its tab without bringing that tab to the front. Text you
  typed meanwhile is never replaced: the bar above the editor says the file changed on disk, with
  **Reload** and **Keep mine**. **Reload** drops the text you had when you chose it. What you type while
  the file loads stays, and rein says so. When the file cannot be read, your text stays too.
- **Take theirs** and **Keep mine** in a save conflict go by what the question shows. When the file
  changed again in between, rein asks again with the newer text.
- Saving twice quickly saves twice: the second save waits for the first and is based on it, so it is
  never a conflict with yourself.
- A file counts as unsaved until the computer confirms the save. **Save and close** closes the tab only
  then: after a conflict or a failed save it stays open with your text, and a conflict's **mine** is
  everything you typed, also after you pressed save. A text you undo while a save is on its way is
  unsaved too, since the other one may land: save again, and it is written after it. That holds when you
  leave the IDE meanwhile. When a save's answer is lost with the connection, the file stays unsaved until
  rein knows what the disk holds.
- **Revert file** in an agent's diff puts the file back to the earlier side, whether or not it is open. It
  reverts only what is on screen: a file that changed since the diff was read is left alone, and the diff
  is read again. A tab with unsaved edits is left alone too, until you save or discard them. That also
  holds for a save or an edit you make while the revert is under way: your newer save stays on disk, and
  text typed meanwhile stays in the tab, marked as changed on disk.
- `⌘F` (`Ctrl+F`) finds in the file, and replaces: `↵` or `F3` goes to the next match, `⇧↵` or `⇧F3`
  to the previous one, `Esc` closes. The panel and its text stay when you switch tabs or an agent
  changes the file. `⌘⇧F` searches the whole workspace.
- A file keeps its line endings. The editor shows every line break the same way, and rein puts the
  file's own endings back when it saves: a CRLF file stays CRLF, even after you save it down to one line
and undo that. A file is not marked unsaved just
  because it uses CRLF, so an agent's edits to it still reload into the open tab. A file with
  mixed endings stays byte for byte as it was until you change it; once you do, every line takes
  the ending the file uses most.
