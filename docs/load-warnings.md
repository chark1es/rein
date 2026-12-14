# When a computer runs short

Agents use a lot of a computer: a test run, a build or a language server can take most of its
memory, fill its disk or keep every CPU busy. When that happens, turns slow down or fail, and on
Linux the kernel may kill a process to free memory. rein watches each of your computers for this
and says so before it gets that far (ADR-140).

## What you see

While a computer is short of something, a quiet notice sits at the bottom of the sidebar, above
the hosts button. On the phone it is a pill at the bottom of the inbox. It says what is short:

| Notice | What it means |
| --- | --- |
| **Low on memory** / **Almost out of memory** | Little memory is left. Agents may slow down, fail, or be killed. |
| **Low on disk space** / **Almost out of disk space** | Little room is left where rein keeps its data or where your projects are. Writes, clones and worktrees may fail. |
| **Overloaded** / **Badly overloaded** | More work is waiting for a CPU than the computer has cores, and the CPUs are nearly all busy. |

A computer that is merely busy shows nothing. The line under the title says how much memory or
disk space is left. While more than one computer is connected, it also names the computer; with
several computers in trouble, one notice covers them all and lists each.

**The agents using the most.** While memory is short or the computer is overloaded, the notice
lists the three agents using the most of it, with the thread each one works in, and how much it
uses: memory, or CPU cores when the CPU is the worse shortage (the first few seconds after a
problem starts list memory, until there is a CPU rate to compare). The thread rows' marks show
the same figure as the list. An agent's use counts everything it
started, such as the shell, the test run and the language server. Open the list with the arrow
on the notice, or by tapping the pill on the phone. Choosing a thread opens it.

**Stop** ends that agent to free the computer for the rest. Its running turn stops, as Stop does,
and its harness and every process it started are closed. If the turn does not end within 3
seconds, its processes are killed, but only after rein confirms the process is still that agent
(a process the system cannot confirm is left alone, and Stop says it could not end it). A
message you queued behind the stopped turn is not lost: it waits until the old agent is gone and
then runs once, on a fresh agent. The thread stays, and your next message there starts the
agent again where the conversation left off. A harness that cannot pick a conversation up again
(an ACP agent without session load or resume) gets the thread's earlier messages with that next
message instead, as after switching harness.

Each Stop is for the one agent you chose. If a queued message has already started a new agent on
that thread by the time you confirm (or another device stopped the old one first), nothing is
stopped and rein says that agent already ended; the new agent's own Stop works as usual. The thread's row in the list carries a small memory
(or CPU) mark while its agent is one of those named, even while the notice is hidden.

## Hiding it

The notice's menu (`…`) hides it **until it clears**, **for 1 hour**, or **until tomorrow** (9:00
the next morning). On the phone, swipe the pill aside to hide it until it clears, or tap it for
the same three choices.

A hide is kept on this device only, for that computer and that problem. It shows again when:

- the problem gets worse (from Low on memory to Almost out of memory, say);
- a different problem starts (disk space while memory was hidden);
- the hour or the night is over (for **for 1 hour** and **until tomorrow**);
- the problem clears and comes back later (for **until it clears** only: each time the computer
  dates the problem anew. A timed hide keeps hiding a problem that came back before its time is
  up).

## How it is measured

Each computer's daemon reads its own machine every 5 seconds. A calm machine costs a few small
file reads; the list of processes is read only while memory is short or the CPU is overloaded.

| | Low | Almost out / badly | Clears above |
| --- | --- | --- | --- |
| Memory available | under 10 % of memory, at most 3 GB | under 5 %, at most 1 GB | 1.25 × the threshold |
| Disk free, on the volume rein uses that is shortest of space | under 10 % of the volume, at most 10 GB | under 3 %, at most 2 GB | 1.25 × the threshold |
| One-minute load per core, while under 10 % of CPU time is idle | 1.5 or more | 3 or more | below 0.75 × the threshold, or 25 % idle |

A level is reported only after two samples in a row cross its threshold, and it clears only
after three, so a reading that hovers at a threshold never makes the notice come and go. Each
threshold counts on its own: readings that swing between Low and Almost out still raise Low. The
free space shown is that of the volume the warning is about. The volumes checked are
the daemon's data folder, the folder new projects are cloned into, and every registered project
(up to 32), each volume once.

A change of level reaches every connected device at once, on the `hosts` topic each device
already follows. A change only in the figures or in which agents are named waits at least 30
seconds after the last update, so a loaded computer does not keep sending.

Every computer reports its own state, so the notice works the same for this computer and for
every other computer on your account. While a computer's connection is down or retrying, its
notice, its row marks and its Stop buttons are hidden, because what it last said may no longer be
true and a Stop could not reach it; they come back when it reconnects.

## Platforms

- **Linux:** everything above. Memory is the kernel's `MemAvailable`.
- **macOS:** memory follows the system's own memory-pressure level (normal, warning, critical)
  instead of a figure, so the notice says no amount. Disk space, load and the agents named work
  as on Linux; the process list comes from `ps`.
- **Windows:** memory and disk space only. Windows has no load average, so it never reports
  overload, and the notice names no agents.

A computer running an older rein reports nothing, and has no Stop.

## Agents go before the daemon (Linux)

When Linux runs out of memory, the kernel kills the process with the highest OOM score. The
daemon should be the last to go: it holds every thread, and an agent it loses comes back on the
next message.

- Every agent's harness starts with an `oom_score_adj` of 300, set before the harness runs, so
  everything it starts (its tools, MCP servers, builds) carries it from the first moment.
  Raising a score needs no privilege, so this works for every rein.
- The daemon does not change its own score, and neither do the other processes it starts:
  terminals, git, dev servers and previews keep the ordinary score. (Lowering the daemon would
  pass the lower score to all of those, so a runaway build in a rein terminal would outlast the
  rest of the machine.) Agents still score well above the daemon, so the kernel picks one of
  them first.
- If you set `OOMScoreAdjust=` on the service yourself, the daemon and its other processes take
  that score, and agents still start at 300 or more.
