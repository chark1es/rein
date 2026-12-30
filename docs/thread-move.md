# Move a thread to another computer

Use this when you want to continue a project thread on another computer, including
work you haven’t pushed. The old thread stays readable on the first computer.

## Before you move

1. Connect both [computers](computers.md) to the same account. Update rein on both.
   In **Settings → Labs** on each computer, turn on **Move threads between computers**.
   This is off by default.
2. Add a checkout of the same Git repository as a project on the other computer.
   The remote must match. Fetch the upstream branch there and commit or stash local
   changes, including untracked files. Install the same harness there. rein checks
   that it can run the harness’s version command before offering the project and
   again before creating the worktree.
3. Check what you’re sending. The move includes the conversation text, local commits,
   staged and unstaged edits, **and untracked files**. Ignore private untracked files
   before moving. Git still includes tracked files even if they now match an ignore rule.

Only the main repository moves. Additional worktrees made for this thread stay on the source
computer. Commit and push their changes first. At departure, rein checks each of those worktrees
for local edits, untracked files, unfinished Git operations (including a bisect), and commits
absent from all local remote-tracking branches. It stops if it cannot check one. Fetch first if those
references are stale. Shared folders and ignored files stay on the source computer and are
outside this check.

## Move and continue

Open the thread menu in the sidebar or the thread header and choose **Move to computer…**.
Pick a computer, then a project if several match. Choose **Move thread**. On the phone
and in the web app, sign in to the same account and connect to both computers.
A pairing with limited permissions cannot move threads.

- During a turn, rein waits. **Keep it here** or sending a message cancels the move.
- Once the move starts, the reply box closes. You can leave the app. The computers
  lock the source pin and group and transfer the work over the account connection used by
  [remote subagents](subagents.md).
- If you’re viewing the thread, rein opens the new copy when it’s reachable.
  Otherwise open the old thread and choose **Open it there** when connected.
- If the move fails, continue on the original computer or fix the problem shown
  and choose **Try again**. If the connection drops just as the move finishes,
  reconnect both computers so they can check which copy can accept messages.

The receiving computer creates a [worktree](worktrees.md) for the thread, even
when you started in the main checkout. It keeps the branch name if free. If that
branch already exists there, rein uses a new name beginning with `rein/moved-`.
Neither original checkout is overwritten. The new thread keeps its title, pin,
group, harness, model and mode. The harness starts a fresh session with a short
continuation note drawn from the conversation. Native session data, tool logs,
attachment files, approvals and queued prompts do not travel.

[Scheduled tasks](scheduled-tasks.md) that continue the thread stay on the first computer.
The next run there records why it can't continue and pauses the task, so create it again on the
new computer. The thread's pull request watches end when it leaves.

## Subagents

Finished [subagents](subagents.md) travel as records. In the new thread’s
**Subagents** tab you can still read what each one was asked, how it ended, its
report and the names of the files it changed. This includes the harness’s own
subagents and those a subagent started. The agent gets a short summary too.

Each record says where the subagent’s work is:

| Shown | Meaning |
| --- | --- |
| Moved with this thread | It worked in the thread’s folder, or its commits are in the thread’s branch. |
| Pushed to a remote branch | Not in the thread’s branch. Fetch the branch named there. |
| Only on the first computer | Push or merge the branch there to use it here. |
| Already gone | The branch no longer existed when the thread moved. |
| Not known | It ran on a third computer, or Git could not say. |

rein doesn’t copy those branches, and it doesn’t fetch before it looks. A branch
that was squashed or rebased into the thread’s branch counts as not in it, because
its own commits aren’t there.

The subagents’ own conversations stay on the computer they ran on. **Open thread**
takes you there when the app is connected to it. You can’t follow them up from the
new computer. Start a new subagent instead.

rein removes known secrets on both computers and leaves out folder paths, accounts
and permission modes. If rein on the other computer is older, only the summary
arrives, as a message at the end of the conversation.

## Limits

- Changed and untracked files together can be at most 32 MiB before compression.
  The conversation and compressed Git bundle together also have a 32 MiB limit.
  Push large commits and fetch them on the other computer to reduce the bundle.
- Transfers can take longer than three minutes. The receiving computer discards
  incomplete uploads after three minutes without a new chunk.
- Start at the root of a Git checkout on a branch. Finish merges and rebases first.
  For a new branch without an upstream, rein looks for a common base with the
  default branch on `origin`, then `origin/main` or `origin/master`.
- Submodules, Git LFS pointers, custom ACP agents, chats, side questions and child
  threads aren’t supported. Finish outstanding work and clear the queue first. That
  includes subagents that a subagent started.
- Up to 64 subagents of each kind travel, newest first, in at most 256 KiB. Long
  reports are shortened, and the oldest records are left out if they still don’t fit.

## If rein cannot recover a thread

If the daemon cannot read a thread’s move, pending messages or lifecycle log on startup,
it leaves that thread offline and records its ID in the daemon log. Other threads can open.
A move waiting for confirmation stays pending. Keep the journal on both computers for
recovery. After repair, restart rein to try reading the thread again.

An offline thread is absent from the thread list. Retrying its original start reports that
the saved thread exists and needs repair. Workflows keep the step and any pending stop.
A parent waits while a child owes work. Moving a conversation requires every descendant
to be readable. Cleanup keeps the offline thread’s folders and file checkpoints.

An app with full access can list affected conversations and export readable transcript
events. The export explains what was left out. Trying again after repair makes a validated
conversation readable without sending anything. Restart rein to resume normal use.

Before attempting recovery,
stop rein and keep a copy of the entire data directory on each computer involved. A backup
from before the move can lack the record that prevents both computers from sending. Keep
the originals until the destination receipt and the source move record have been checked.
