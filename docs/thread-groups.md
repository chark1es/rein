# Thread groups

Group threads with a shared goal so they list together in the sidebar, even when they are in
different projects or on different computers. This follows T3 Code's Thread groups (beta). The
design is [ADR-145](decisions.md#adr-145-thread-groups-live-on-their-threads-and-merge-by-id-across-computers).

## Turn it on

**Settings → Labs → Thread groups**, for the computer in front. It is off by default and belongs to
that computer, so the desktop, the phone and the web app all follow it. Each computer has its own
switch: a group with threads on two computers lists only the threads of computers that have it
on.

While it is off, that computer's threads list as ordinary threads and keep their groups, which
show again when you turn it back on. A computer running an older rein has no switch; update it to
use groups there.

## Put threads in a group

- **From a thread's menu** (the ⋯ on a row, a right-click, or a long press on the phone): **Add to
  group…** opens a dialog. Pick a group, or type a name and choose **Create group**. Typing the
  name of a group that is listed joins it. A grouped thread shows **Move to group…** and **Remove
  from group**.
- **By dragging** (desktop): drop a thread on a group's heading or its rows to add it; drag a
  thread out of its group, into Pinned or Active, to take it out. What the dragged row says
  (**Settle**, **Remove from group**, or both, such as **Pin · Remove from group**) is what
  happens when you let go. Dragging a grouped thread into
  **Settled** settles it and keeps it in its group, and so does letting go anywhere else. A thread
  on a computer with Thread groups off (or an older rein) cannot be dragged into a group.
- **From the command palette**: **Add to group…**, **Move to group…** and **Remove from group** act
  on the open thread.
- **New thread in group** (the heading's menu or the palette) opens a draft in the project of the
  group's newest thread. A line above the box says which group it joins; the × starts it outside
  the group. Moving the draft to another computer or project, choosing **or start without a
  project**, or adding a project with **Add project…** keeps the group (or your choice to leave
  it out). On a computer with Thread groups off, it starts outside the group and says so.
- **Forks join their source's group.** Forking a thread that has no group puts both in a new group
  named after it. Subagents and side chats never join a group, because they list under their
  thread.

## The sidebar

Groups list in **Pinned** and **Active** in the one-list sidebar (not in project folders). In
Active, groups come above the threads that are in no group, and stay in place while their threads
run or finish: a grouped thread that is working stays with its group instead of moving to
Working. A group's threads list in the order they joined.

Click (or tap) a group's heading to fold it away; this device remembers it. A folded group shows
its most urgent status where its count was: **Needs you**, then **Unread**, then **Working**. The
thread you have open stays visible.

The heading's ⋯ (or a right-click, or a long press on the phone) has **New thread in group**,
**Rename group…**, **Pin group** (or **Unpin group** in Pinned) and **Ungroup**. Pin acts on every
thread under the heading, and leaves the group's threads under other headings alone: pinning a
snoozed thread would wake it, and pinning a settled one would reopen it. (The one exception is a
thread with an unpin still on its way to its computer; Pin group cancels it.) **Unpin group** unpins every pinned thread in the group, snoozed ones
too, and one **Undo** puts them all back, including those on a computer that is offline: their
unpin is cancelled before it is sent. With **Confirm before unpinning** on (Settings → Threads),
**Unpin group** asks once for the whole group.

Snoozed and Settled threads list as ordinary rows in their sections. An archived thread leaves the
sidebar and keeps its group; restore it from **Settings → Threads → Archived threads**. A group
whose threads are all settled or archived has no heading and is not offered by **Add to group**;
reopen or restore one of its threads to list it again. Typing a settled group's name makes a separate group.

## Across computers

A group is the same group on every computer: rein matches it by an id, not by its name.
Renaming, ungrouping and pinning reach every computer that has one of its threads, each on its
own, so a sleeping laptop never holds up the desktop. A computer that was offline, or that could
not take the change:

- **gets the new name** as soon as any of your devices sees it again;
- **is ungrouped, pinned or unpinned** when the device that made the change sees it again, once
  that computer has sent its up-to-date list. The device keeps the change until that computer
  confirms it, and tries a failed one again every 15 seconds. An ungroup takes out only the
  threads that were in the group when you ungrouped; one added since stays. A thread you were still
  adding when you ungrouped leaves too. It stays in the group if that computer runs an older rein, or
  could not be reached to say when the thread joined; take it out by itself then. A pin or unpin skips
  a thread that has left the group since. Until then its threads still show the group.

The device remembers these changes across restarts, and every rein window or tab on it keeps the
others' changes. If it cannot save them (its storage is full
or blocked), it says so once: the changes still reach each computer while rein stays open, and
closing rein loses them.

## From an agent

An agent that can manage your other threads has two tools for groups, on its own computer only:

- `thread_groups` lists the groups, the threads in each and whether Thread groups is on. A settled
  or archived thread is still listed, with `settled_at` or `archived_at`.
- `thread_group_update` creates a group from threads, adds threads to one, takes them out, renames
  a group or ungroups it. Threads on your other computers do not change.

Putting a thread in a group is refused while Thread groups is off.

## What it cannot do yet

- Reorder groups by dragging their heading.
- Add several selected threads at once.
- Change a group on another computer from an agent.
