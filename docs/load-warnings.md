# When a computer runs short

Agents use a lot of a computer: a test run, a build or a language server can take most of its
memory, fill its disk or keep every CPU busy. When that happens, turns slow down or fail, and on
Linux the kernel may kill a process to free memory. rein watches each of your computers for this
and says so before it gets that far (ADR-140).

## Workload budgets

The daemon sets two budgets on each computer. They apply even when you hide the load notice.

| Scope | CPU time | Memory |
| --- | ---: | ---: |
| All managed work on this daemon | 80% | 80% |
| One thread, including its subagents and terminals | 50% | 40% |

For example, on an eight-core computer with 16 GiB of RAM, one thread gets up to four
cores' worth of CPU time and 6.4 GiB. All running threads together get up to 6.4 cores'
worth of CPU time and 12.8 GiB. The remaining 20% leaves room for the OS, the desktop,
the daemon and other apps.
These are ceilings. Other programs can still use that room and more. CPU limits apply
over scheduling intervals, so brief spikes are possible.

When a computer or container gains or loses memory or CPUs, rein updates its budgets at the
next launch or within a minute. It ignores memory changes smaller than 1/64. On Windows and
on Linux with cgroup delegation, rein updates the limits for running workloads too. On Linux
without delegation, the sampler uses the new budget, but running builds keep the CPU affinity
they received at launch. The new affinity and default worker counts apply to new launches.

The same budget follows a harness's commands, builds, test runners, browser workers such
as Playwright, and their descendants. A delegated agent running as a separate session on
the same host shares its top-level thread's budget. Local CLI title generation
also uses that budget. Other local text generation shares one auxiliary budget. Each launch has its own lifetime.
Closing a terminal or retiring a session ends its managed tree without closing sibling
terminals. A normal turn interrupt still asks the agent to cancel and can keep its
session alive. Work that stays alive stays charged. Terminals without a thread share
one budget. Project actions use the same terminal path. Shell steps in a standalone
workflow share a budget per run and count toward the same daemon ceiling.

Under pressure a new session waits up to 15 seconds. Stop still works. If memory is
still low, the turn ends with a retry message. CPU pressure alone lets the session
start after the wait and never prevents opening a terminal. A
launch that cannot get its limits can fail with a retry message. CPU throttling
usually just makes work slower. At the memory ceiling an allocation may fail or the
system may end a worker. Rein records detected memory failures on the owning thread,
including when the harness survived. Review the command output and changed files before
retrying. Rein keeps the conversation and workspace and does not automatically rerun
a failed command. An interrupted program can leave partial output or lose unsaved state.

### Enforcement and coverage

- **Windows** starts the agent suspended and joins [nested Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs)
  before resuming it. A waiting helper does the same for terminal commands. Jobs cap
  committed memory and [CPU time](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_cpu_rate_control_information).
  Commit differs from a process's resident working set. A restrictive outer job or an
  unsupported CPU controller can prevent assignment. The affected launch fails closed.
  Closing the last job handle, including on daemon exit, ends remaining job members.
- **Linux** uses [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) in a private
  delegated unit with CPU, memory and `cgroup.kill`. The packaged systemd user unit
  requests `Delegate=cpu memory`. Existing installations need the updated unit and
  a service restart. It also sets `OOMPolicy=continue`: when the kernel kills an agent at its
  memory budget, only that process goes. With `OOMPolicy=stop`, systemd stops the whole unit,
  which ends every session and terminal on that computer. Recent systemd already defaults a
  delegated unit like rein's to `continue`, so most older installs need nothing. When the new
  daemon starts under a unit whose effective policy is something else (an older systemd, or a
  `DefaultOOMPolicy=` set that way), it adds a drop-in
  (`reind.service.d/50-rein-oom-policy.conf`), unless the unit's `[Service]` section sets an
  `OOMPolicy` itself. A drop-in overrides the unit file, so if you later want another policy,
  delete that drop-in when you set it (or set it in a drop-in that sorts after `50-`).
  `reind service uninstall` removes the drop-in. The daemon stays in a separate control
  group. Rein respects inherited quotas, sets `cpu.max` and `memory.max`, starts reclaim
  at 90% of each memory budget and disables workload swap where supported. File cache can count.
  A session restart kills its old workload group. The service manager cleans up the
  unit after a crash, and the next daemon ends and removes a workload group an earlier
  run left behind (when no earlier daemon still runs in the unit) instead of falling back
  to sampling.
- **macOS and Linux without delegation** use a best-effort fallback. Rein lowers
  scheduling priority, samples process ancestry, CPU and resident bytes once a second,
  delays new sessions under pressure and stops the largest contributing launch on a
  memory overrun. Linux also restricts inherited CPU affinity to overlapping subsets
  of a shared pool. macOS has no hard CPU cap here. Sampling can miss bursts. A process
  that detaches before the first sample is still found when the launch ends, by a
  marker in its environment (`REIN_AGENT_LAUNCH`), including one that serves on a port
  (ADR-203: what keeps a dev server you are previewing is the idle reaper keeping its
  session, not the launch's end sparing it).
  Shared pages can count more than once. The fallback cannot provide the same
  guarantees as a kernel group. See [Agents stop when the daemon dies](#agents-stop-when-the-daemon-dies)
  for crashes.
- Harnesses get default Cargo, Rayon and Rust test worker counts based on available
  CPU and RAM when these settings are unset. Desktop-hosted browser tabs, separate browsers opened by the desktop,
  processes inside a WSL guest,
  shared services such as external build daemons, processes launched on another
  computer, and unrelated applications are outside the tree. The shared ceiling is
  per daemon. Independent daemon instances do not coordinate.

### Checking memory growth

At info level, `rein_daemon::resources` logs the backend and budgets at startup,
then daemon and live workload samples every 30 seconds and detected limit events.
CPU budgets are thousandths of a logical CPU and memory is in bytes. Compare like
workloads and repeat the measurement after closing terminals and retiring idle agents.
Windows samples include system commit and its limit, available physical memory,
daemon and worker private bytes and handle counts, job peak commit and CPU time.
Linux cgroup samples include current and peak usage, throttling and memory events.
A peak is a high-water mark and does not decrease when a worker exits.

The saved [Memory](memory.md) feature retrieves context from stored data. A retrieval
warning alone says nothing about process RAM or commit pressure. To investigate a leak,
look for a rising idle baseline over repeated cycles and separate daemon growth from
worker growth. The daemon reads diagnostic output in bounded chunks and rejects
oversized protocol frames before decoding them.

### Bounded verification

Run `cargo test --locked -p rein-resources --lib` for the current host. On Windows
this includes concurrent sleeping process trees, cancellation and a 32 MiB allocation
request inside a 24 MiB job. A spinning Windows worker measures a 0.25-core job
inside a 1-core parent over two seconds, starting one second in, because Windows lets
a new job run above its cap at first. Windows CI also checks a local Playwright page
inside a thread's jobs (after one launch with no limits, so a cold Chrome start on a
fresh runner doesn't count against the job) and Ctrl+C in a terminal.
On Linux with a systemd user
manager, this also exercises kernel enforcement in a disposable scope. Only the test
binary runs in the scope. The CPU worker spins for 300 ms under a 5% single-core
quota. The memory worker attempts 16 MiB under an 8 MiB limit.

```sh
REIN_TEST_REQUIRE_CGROUP=1 cargo test --locked -p rein-resources --lib \
  --config 'target."cfg(target_os = \"linux\")".runner = ["systemd-run","--user","--scope","--quiet","-p","Delegate=yes","-p","CPUQuota=100%","-p","MemoryMax=512M","--"]' \
  -- --test-threads=1 --nocapture
```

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

Each computer's daemon reads its own machine every 5 seconds. The load notice reads the process list only while memory is short or the CPU is overloaded.
The fallback workload sampler above runs separately while processes are active.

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

- **Linux:** everything above. Memory is the kernel's `MemAvailable`. In a container or a service
  with limits (`docker --memory --cpus`, `MemoryMax=`, `CPUQuota=`), memory and CPU are rein's
  own. The total is the smaller of the computer's memory and the limit. Memory warnings and
  the decision to start new work use the same available memory reading with different thresholds.
  CPU capacity is the smaller of the number of CPUs rein can run on and its quota, including
  fractions of a CPU. With a cgroup v2 quota, rein checks both the group's CPU usage and the
  host's idle time. With a v1 CPU controller, the idle check uses the host's idle time alone.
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

## Agents stop when the daemon dies

If the daemon crashes, is killed or is force-quit with the desktop app, the agents it started
normally stop within seconds. When rein restarts, it also checks for leftover agents before
resuming their conversations.

- **Watcher (macOS and Linux).** Each agent's process group gets a tiny watcher that waits on a
  pipe only the daemon holds. When the daemon dies, the pipe closes, and the watcher sends `TERM`
  to the agent's group, then `KILL` 5 s later. When an agent ends normally, the daemon tells the
  watcher first, and it exits without touching anything. The watcher only uses `/usr/bin` and
  `/bin`, so a hung folder on your `PATH` cannot stall it.
- **Ledger (macOS and Linux).** The daemon writes down each agent it starts in
  `<data folder>/agent-processes/` (pid, start time, process group and its launch marker; one
  owner-only file per daemon run) and takes it off once the agent has ended. When rein starts,
  before it restores any thread or continues a turn a crash cut short, it ends the agents an
  earlier run left running, and any process of yours that started after one of them and carries
  its marker. It goes by the recorded start time, so a process that only reuses an old pid is
  never touched, and it leaves a still-running daemon's agents alone. If rein cannot read the
  record, confirm ownership, list processes or end a process, it keeps the record for the next
  start. A process whose environment cannot be read is never ended. Some never become readable
  while they run (browser and Electron renderers, `ssh-agent`), so once the agent is gone and
  only such processes are left, the record is dropped after three starts.
- **Windows** needs neither: an agent's Job Object is closed with the daemon, which ends every
  process in it.
- When a session ends, normally or after a crash, the marker search ends verified jobs that
  serve on a port too, as a cgroup or a Windows job would (ADR-203). A dev server you may
  still be previewing stays up because the idle reaper keeps a session whose agent has one
  listening (for up to a day), not because the launch's end spares it.

## Free memory and CPU for choosing a computer

The same sampler keeps its last reading for two readers, and asking starts no new one:

- **Your apps** send `get_machine_capacity` (scope `view`) to choose where a new thread starts
  ([computers.md](computers.md#choosing-the-computer-by-free-memory-and-cpu)). A daemon that answers
  it says so in its load state (`answers_capacity`); an app never sends it to an older one.
- **Agents on another of your computers** use the peer request `machine_load`, only while
  **Settings → Sharing & access** lets agents manage computers on both
  ([mcp.md](mcp.md)).

Both get whole-machine figures and the age of the reading, never the agents a warning names. Past
one minute the reading counts as unknown. macOS gives no amount of available memory and Windows no
CPU load; that figure is then absent and counts as middling.
