# Thread extras

Five things you can do with a thread beyond talking to it, matching T3 Code: write its title again,
move it to another project, turn a chat into a project, ask a side question, and choose how much of
the agent's work it shows. Thread rows also show the linked pull request and the providers a thread
used before a switch. The design is
[ADR-112](decisions.md#adr-112-thread-extras-regenerate-move-side-chats-tool-call-modes-richer-rows).

Regenerate, Move, Turn into project and side chats need a daemon that reports `thread_extras` in its
hello. An older daemon gets none of them: the menus leave them out instead of sending a request it
cannot read.

## Regenerate title

**Regenerate title** is in the thread's menu (the sidebar row, its right-click menu and the thread
header) and in the command palette. It asks the title model in **Settings → Threads → Title model**
for a new title, with exactly what a first title sends: the thread's first prompt and its folder
name ([text-generation.md](text-generation.md)).

- While the model works, the title in the sidebar shimmers on every device; with reduced motion it
  is dimmed instead. Nothing animates once the answer arrives.
- A rename you make while it works wins: the generated title is dropped.
- With the title model **Off**, or a harness the title model does not write for, nothing is asked
  and the menu says why. A model that fails or times out leaves the title as it was and says so.
- One regeneration at a time per thread.

## Move to project

**Move to project…** (thread menu or palette) moves the conversation to another project on the same
computer. The next turn runs in that project's folder.

- **Files stay where they are.** A worktree or chat folder the thread made is left on disk and is no
  longer the thread's; worktrees are only ever removed when you name them
  ([worktrees.md](worktrees.md)).
- The agent's session ends. The next turn starts a fresh one in the new folder, with a bounded
  handoff of the conversation so far, exactly as after a provider switch
  ([provider-switch.md](provider-switch.md)).
- The transcript shows a quiet divider: **Moved from api to web**, with both folders in its tooltip.
- A move is refused while a turn runs, a message waits in the queue, a prompt is parked, the thread
  is set to resume after a usage limit, the agent waits for an answer, or its session is still
  starting. Each refusal says which.
- Subagents and side chats move with their thread, in the same operation, each with its own
  divider. While any of them is busy (for the same reasons), the move is refused and says so. A side
  chat asked while the move starts is either moved with it or, still answering, refuses it. Moving
  them is best effort in one case only: if the computer cannot record a child's move after the
  thread itself moved, that child stays in the old folder (and its next turn runs there); the
  daemon logs it. A side chat or subagent cannot be moved on its own.
- Only a project registered on the thread's own computer can be the destination.
- An imported or forked thread that was grouped under the project it came from is grouped under
  the new one afterwards.
- When the thread left a project folder on its own computer, the confirmation has **Undo**, which
  moves it back. The same path on another computer is a different project.

## Turn a chat into a project

A chat runs in its own folder under the chats folder. **Turn into project** registers that folder
as a project and the thread becomes one of its threads; the project shows in the sidebar at once.
Nothing moves and the session keeps running, so this works while a turn runs.

- Only a chat of its own can: a side chat or subagent of a chat shares its folder and follows its
  thread, so the menus leave the action out and the computer refuses it.
- Only a chat on the computer it is asked of: a chat running on another host is refused.
- If the thread cannot be updated, a project the request had just registered is removed again; a
  project you already had stays.

## Side chats

A side chat is a quick question about a thread that does not add to it. It starts from the thread's
latest finished turn, sees the conversation up to there, and runs on the same harness, model,
folder and permissions. The thread keeps working meanwhile.

With `side_chat_start_ids` in the hello, give each `StartSideChat` a fresh `start_id` and reuse it
if the answer is lost. Retrying returns the side chat that took that question. A second question,
even with the same words, needs a new id. The app does so until the computer answers: **Ask** pressed
again after a lost answer is the same question, from the turn it was first asked at. It forgets
the id with a reload.

- **Start one:** send `/btw <question>` or `/side <question>` from the thread's composer, choose
  **Ask a side question…** in the `/` menu, the thread menu or the palette. Asked from another
  thread's menu or the palette, it opens that thread first, so the new side chat is on screen.
- **When it cannot start:** `/btw` typed inside a side chat (its own screen or the panel's reply
  field), or on a computer whose rein predates side chats, stays in the box with a short notice; the
  command is never sent to the agent as words.
- **Find it:** on desktop it opens in the right panel's **Side chat** tab, which lists the thread's
  side chats newest first and, until you pick one, shows one waiting for you before the newest. On a phone it opens as its own screen. Side chats never appear as rows in
  the sidebar or the phone inbox, but the app keeps them beside the thread list, so the tab and a
  link to a side chat still work after a reload or a reconnect.
- **Before the transcript loads:** you can ask straight away. When this device has the thread's
  transcript, the side chat starts from the newest finished turn it shows; otherwise the computer
  running the thread picks its newest finished turn. If nothing has finished yet, it says so.
- **Bring the answer back:** **Add to chat** under a reply quotes it into the thread's composer,
  below anything you had typed.
- The panel shows the side chat's own turns (not the history it copied) as your **Tool calls in
  chat** choice below shows them: the device setting, or the side chat's own choice when you set one
  after **Open as a thread**. A field under them replies in the side chat; what you type there stays with
  that side chat, and a question you have not asked yet stays with its thread. **Open as a thread** shows
  the whole side chat in the main view.
- In a desktop window too narrow for the panel beside a readable thread, a side chat opens as its
  own screen instead, as on a phone.
- A side chat cannot have side chats of its own, and it is not a subagent: stopping or settling the
  thread leaves it alone.
- **Approvals and questions:** a side chat runs with its thread's permissions, so it can stop for
  an approval or a question. The card (and a usage-limit notice) shows in the Side chat tab, with
  Approve and Deny buttons; the approve chords stay with the open thread's own card.
- **Notifications:** a side chat never notifies about its progress: no finished, failed or working
  alert on this device or the phone, and it never counts as unread (the tab title and badges skip
  it); while its panel shows it, it is marked seen. An approval or a question does notify, on this
  device and on the phone, because only you can answer it. Opening that notification shows the
  side chat where it lives: its thread with the Side chat tab open on it (on a phone, its own
  screen). Nothing notifies while the panel already shows it.
- **Needs you:** side chats have no row, so they are not counted in the sidebar's or the phone
  inbox's **Needs you**; their approvals reach you through the notification and the Side chat tab.
  (Counting them would point at a row that does not exist.)
- **If the question does not reach it:** when the computer makes the side chat but cannot send the
  question to it, asking the same question again sends it to that side chat instead of making a
  second one. rein cannot delete threads, so an empty side chat you never ask again stays listed
  under its question.
- It is never listed among the palette's recent threads.
- After a move or a provider switch, a side chat (and **Fork**) starts from the newest real turn,
  never from the divider.

## Tool calls in chat

**Settings → Chat → Tool calls in chat** chooses how much of the agent's work a turn shows on this
device. The thread header's menu (**Tool calls in this thread**) overrides it for one thread on this
device; **Use the device setting** goes back.

| Mode | What a turn shows |
| --- | --- |
| **Show all** (default) | Every tool call, folded under one line per run. |
| **Hide successful** | A call while it runs, and afterwards only if it failed or was denied. |
| **Hide all** | No tool calls. The live line still names the tool that is running. |
| **Zen** | Your prompt and, once the turn ends, the agent's final reply, plus any reply it finished before you steered it. |

Open a call to see its input and output. A command's output reads as it would in a terminal: in its
own colours, with a progress bar at its last state. Copy and find use the same text without the codes.

Approvals, questions, usage limits and errors always show. The old **Show tool calls** switch
carries over: Off becomes **Hide all**, On becomes **Show all**.

## Thread rows

Line two of a sidebar row can show:

- the **project** (in the one-list sidebar),
- the **branch**,
- the **linked pull request**: its state icon and number, with a dot for its checks (green passing,
  amber running, red failing). The state is what the daemon's latest read of that pull request said:
  linking it, opening its details, a watch or the auto-settle check. It is never shown as live, and
  after a daemon restart the chip appears with the next read,
- the **harness** logo, with the providers the thread used before a switch tucked behind it (at
  most two).

The status always shows. **Settings → Threads → Thread rows** turns each of the others off on this
device.
