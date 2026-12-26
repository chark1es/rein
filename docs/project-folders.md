# Several repositories in one project

A project is one folder. Work often needs more than one: an API and its web client, or a repository
and a folder of designs. You can list those on the project, and its threads can use them. The design
is recorded in
[ADR-261](decisions.md#adr-261-a-project-can-span-several-folders-and-a-thread-owns-a-checkout-of-each).

## Setting them up

Open Settings → Projects, then the project, then **Other repositories and folders**. Type a path or
pick another project of that computer, and choose **Add**. Each folder has:

- **Can change** or **Read only**: what agents may do in it;
- **In new threads**: whether a new thread gets it unless you say otherwise.

The list belongs to the computer that owns the project, since every path is a path there. It is kept
in `<data_dir>/project-folders.json`. A project has at most 16 other folders. Changing the list from
a paired device needs the same access as adding a project (`files`).

rein refuses a folder that would hand over more than a project: one that overlaps the project's own
folder or another listed one, the whole disk, your home folder or a folder above it, and rein's own
data and chats. A link is saved as the folder it points at. If that folder is later moved, or a link
is put in its place, rein stops using it and Settings says it isn't there.

## Which folders a thread gets

| Start | A repository agents can change | A plain folder, or a read-only one |
|---|---|---|
| **New worktree** | its own checkout on its own branch, if chosen | used where it is, if chosen |
| **Local** | used where it is, if **In new threads** is on | used where it is, if **In new threads** is on |

With a new worktree, **Folders** under the draft shows how many take part and lets you change it for
that start. The project's own repository always takes part. See
[worktrees.md](worktrees.md#several-repositories-in-one-thread) for how the checkouts are made and
cleaned up.

A fork uses its source's folders. A subagent that shares its parent's workspace shares the folders
too; one with a worktree of its own gets only that worktree. Threads started by outside agents get no
other folders.

## What agents may do there

The agent is told each folder's path, whether it may change it, and to run git inside it. What its
harness enforces, decided again each time a session starts:

| Harness | Can change | Read only |
|---|---|---|
| Claude Code | `--add-dir` | `--add-dir`, and its edit tools are denied there in every mode |
| Codex | writable in **Auto-accept edits**; other modes as in the workspace | **Approval required** and **Auto-accept edits** can read it and not write it |
| OpenCode | allowed without asking to leave the workspace | it asks before it goes there |
| ACP agents | `additionalDirectories`, when the agent advertises it, and rein's file requests | rein's file requests can read it and not write it |

A folder never raises a thread's permission mode: a mode that asks before an edit asks here too.

**Read only is not a sandbox.** Claude Code's rule covers its edit tools, not a shell command you
approve or one **Full access** runs. Codex with **Full access** has no sandbox at all. For a folder
that must never change, use the file system's own permissions.

Taking a folder off the list, or making it read only, applies to a running thread from its next
session. A checkout rein made for a thread stays that thread's, whatever happens to the list.

## Limits

- Changes, checkpoints, rewind, the git button and pull request detection cover the thread's main
  workspace only. In the other checkouts, ask the agent to commit and push, or use a terminal.
- `runOnWorktreeCreate` actions run in each new checkout. `runOnSettle` actions run in the main one.
- A thread that moves to another computer takes its main checkout only. The others stay where they
  are, listed in Settings → Worktrees.
- **From origin** applies to every chosen repository, so one with no remote needs **Start from local
  branch**.
- Agents that start threads through rein's tools cannot choose folders.
- An older rein app or daemon keeps working with the project's own folder only.
