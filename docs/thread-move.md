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
  threads aren’t supported. Finish outstanding work and clear the queue first.
